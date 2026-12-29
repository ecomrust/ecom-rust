//! Payment method and payment reads on the caller's transaction. Provider data stays private.

use ecom_db::Dialect;
use ecom_kernel::Tx;
use ecom_kernel::ports::dto::WorkflowError;
use sea_orm::{ConnectionTrait, Statement};
use uuid::Uuid;

use crate::sql::{backend, parse_uuid, uuid_val};
use crate::{db_err, money_text, parse_err, provider_key};

#[derive(Clone, Debug)]
pub struct PaymentMethodBody {
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub provider: String,
    pub storefront_adapter: Option<&'static str>,
}

#[derive(Clone, Debug)]
pub struct PaymentBody {
    pub id: Uuid,
    pub payment_method_id: Uuid,
    pub method_name: String,
    pub status: String,
    pub amount: String,
    pub currency: String,
    pub outcome_unknown: bool,
    pub store_credit_id: Option<Uuid>,
}

/// `$1` is the store and `$2` the owner.
fn statement(tx: &Tx, sql: &str, owner: Option<Uuid>) -> Statement {
    let dialect = tx.dialect();
    let text = match dialect {
        Dialect::Postgres => sql.replace("$1", "$1::uuid").replace("$2", "$2::uuid"),
        Dialect::Sqlite => sql.replace('$', "?"),
    };
    let values: Vec<sea_orm::Value> = std::iter::once(tx.store_id())
        .chain(owner)
        .map(|id| uuid_val(dialect, id))
        .collect();
    Statement::from_sql_and_values(backend(dialect), text, values)
}

pub async fn storefront_methods(tx: &Tx) -> Result<Vec<PaymentMethodBody>, WorkflowError> {
    let sql = "SELECT id, name, description, provider FROM payment_methods \
               WHERE store_id = $1 AND active AND storefront_visible AND deleted_at IS NULL AND provider <> 'store_credit' \
               ORDER BY position, id";
    let rows = tx.conn().query_all_raw(statement(tx, sql, None)).await.map_err(db_err)?;
    rows.iter()
        .map(|row| {
            let provider: String = row.try_get("", "provider").map_err(db_err)?;
            Ok(PaymentMethodBody {
                id: parse_uuid(tx.dialect(), row, "id").map_err(parse_err)?,
                name: row.try_get("", "name").map_err(db_err)?,
                description: row.try_get("", "description").map_err(db_err)?,
                storefront_adapter: (provider_key(&provider) == "offline").then_some("offline"),
                provider,
            })
        })
        .collect()
}

/// Live payments of a cart, including those moved onto its order.
pub async fn for_cart(tx: &Tx, cart_id: Uuid) -> Result<Vec<PaymentBody>, WorkflowError> {
    payments(
        tx,
        cart_id,
        "p.status <> 'void' AND (p.cart_id = $2 OR p.order_id IN ( \
         SELECT o.id FROM orders o WHERE o.store_id = $1 AND o.cart_id = $2))",
    )
    .await
}

/// Every payment of an order, including one voided by its cancellation.
pub async fn for_order(tx: &Tx, order_id: Uuid) -> Result<Vec<PaymentBody>, WorkflowError> {
    payments(tx, order_id, "p.order_id = $2").await
}

pub(crate) async fn processing_owners(tx: &Tx) -> Result<std::collections::HashSet<Uuid>, WorkflowError> {
    let sql = "SELECT order_id FROM payments WHERE store_id = $1 AND status = 'processing' AND order_id IS NOT NULL";
    let rows = tx.conn().query_all_raw(statement(tx, sql, None)).await.map_err(db_err)?;
    rows.iter()
        .map(|row| parse_uuid(tx.dialect(), row, "order_id").map_err(parse_err))
        .collect()
}

async fn payments(tx: &Tx, owner: Uuid, filter: &str) -> Result<Vec<PaymentBody>, WorkflowError> {
    let dialect = tx.dialect();
    let sql = format!(
        "SELECT p.id, p.payment_method_id, m.name AS method_name, p.status, p.amount, p.currency, p.outcome_unknown, p.store_credit_id \
         FROM payments p JOIN payment_methods m ON m.store_id = p.store_id AND m.id = p.payment_method_id \
         WHERE p.store_id = $1 AND {filter} ORDER BY p.created_at, p.id"
    );
    let rows = tx
        .conn()
        .query_all_raw(statement(tx, &sql, Some(owner)))
        .await
        .map_err(db_err)?;
    rows.iter()
        .map(|row| {
            let currency: String = row.try_get("", "currency").map_err(db_err)?;
            Ok(PaymentBody {
                id: parse_uuid(dialect, row, "id").map_err(parse_err)?,
                payment_method_id: parse_uuid(dialect, row, "payment_method_id").map_err(parse_err)?,
                method_name: row.try_get("", "method_name").map_err(db_err)?,
                status: row.try_get("", "status").map_err(db_err)?,
                amount: crate::wire_amount(&money_text(dialect, row, "amount")?, &currency),
                currency,
                outcome_unknown: row
                    .try_get::<bool>("", "outcome_unknown")
                    .or_else(|_| row.try_get::<i32>("", "outcome_unknown").map(|v| v != 0))
                    .map_err(db_err)?,
                store_credit_id: crate::sql::opt_id(tx, row, "store_credit_id")?,
            })
        })
        .collect()
}
