//! Checkout payments drawn from store credit. The ledger moves through `PricingPort`.

use ecom_db::Dialect;
use ecom_kernel::Tx;
use ecom_kernel::ports::dto::{PurchaseRef, StoreCreditDraw, WorkflowError};
use ecom_kernel::ports::{Ports, PricingPort};
use ecom_types::{CurrencyCode, Money};
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::sql::{self, Res, args};

pub const PROVIDER: &str = "store_credit";

fn owner_col(owner: PurchaseRef) -> (&'static str, Uuid) {
    match owner {
        PurchaseRef::Cart(id) => ("cart_id", id),
        PurchaseRef::Order(id) => ("order_id", id),
    }
}

fn money_of(d: &StoreCreditDraw) -> Res<Money> {
    let currency = CurrencyCode::parse(d.currency.trim()).map_err(|e| crate::parse_err(e.to_string()))?;
    let value = ecom_types::parse_canonical_amount(&d.amount).map_err(|e| crate::parse_err(e.to_string()))?;
    let money = Money::new(value.normalize(), currency).map_err(|e| crate::parse_err(e.to_string()))?;
    if money.amount <= Decimal::ZERO {
        return Err(WorkflowError::invalid("amount", "store credit draw must be positive"));
    }
    Ok(money)
}

pub(crate) fn draw_of(credit: Uuid, money: Money) -> StoreCreditDraw {
    StoreCreditDraw { store_credit: credit, amount: sql::amount(money), currency: money.currency.as_str().into() }
}

/// The store's hidden store credit method, created on first use.
async fn method(tx: &Tx) -> Res<Uuid> {
    let find = "SELECT id FROM payment_methods WHERE store_id = $1 AND provider = 'store_credit' AND deleted_at IS NULL";
    if let Some(row) = sql::one(tx, find, vec![]).await? {
        return sql::id(tx, &row, "id");
    }
    sql::exec(
        tx,
        "INSERT INTO payment_methods (id, store_id, name, provider, active, storefront_visible, capture_method, created_at, updated_at) \
         VALUES ($2, $1, 'Store credit', 'store_credit', TRUE, FALSE, 'checkout', now(), now()) \
         ON CONFLICT (store_id) WHERE provider = 'store_credit' AND deleted_at IS NULL DO NOTHING",
        args![Uuid::now_v7()],
    )
    .await?;
    let row = sql::one(tx, find, vec![]).await?.ok_or_else(|| crate::parse_err("store credit method is missing".into()))?;
    sql::id(tx, &row, "id")
}

struct Row {
    id: Uuid,
    credit: Uuid,
    amount: Money,
    status: String,
}

async fn rows(tx: &Tx, col: &str, owner: Uuid) -> Res<Vec<Row>> {
    sql::all(
        tx,
        &format!(
            "SELECT id, store_credit_id, amount, currency, status FROM payments WHERE store_id = $1 AND {col} = $2 \
             AND store_credit_id IS NOT NULL AND status <> 'void' ORDER BY store_credit_id, id"
        ),
        args![owner],
    )
    .await?
    .iter()
    .map(|r| {
        Ok(Row {
            id: sql::id(tx, r, "id")?,
            credit: sql::id(tx, r, "store_credit_id")?,
            amount: sql::money(tx, r, "amount", sql::currency(r)?)?,
            status: sql::get(r, "status")?,
        })
    })
    .collect()
}

async fn insert(tx: &Tx, col: &str, owner: Uuid, method: Uuid, credit: Uuid, amount: Money) -> Res<Uuid> {
    let id = Uuid::now_v7();
    sql::exec(
        tx,
        &format!(
            "INSERT INTO payments (id, store_id, {col}, payment_method_id, store_credit_id, amount, currency, status, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, $5, $6, $7, 'checkout', now(), now())"
        ),
        args![id, owner, method, credit, amount, amount.currency.as_str()],
    )
    .await?;
    Ok(id)
}

async fn void_row(tx: &Tx, id: Uuid) -> Res<()> {
    sql::exec(
        tx,
        "UPDATE payments SET previous_status = status, status = 'void', voided_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id],
    )
    .await?;
    Ok(())
}

pub(crate) async fn set(tx: &mut Tx, owner: PurchaseRef, draws: &[StoreCreditDraw]) -> Res<Vec<Uuid>> {
    let (col, owner) = owner_col(owner);
    sql::all(tx, &format!("SELECT id FROM payments WHERE store_id = $1 AND {col} = $2 ORDER BY id FOR UPDATE"), args![owner]).await?;
    let mut current = rows(tx, col, owner).await?;
    if current.iter().any(|r| !matches!(r.status.as_str(), "checkout" | "failed")) {
        return Err(WorkflowError::new("cart_locked_by_payment", "store credit was already spent"));
    }
    let mut changed = false;
    let mut out = Vec::with_capacity(draws.len());
    let method = if draws.is_empty() { Uuid::nil() } else { method(tx).await? };
    for d in draws {
        let amount = money_of(d)?;
        match current.iter().position(|r| r.credit == d.store_credit && r.status == "checkout") {
            Some(i) => {
                let r = current.remove(i);
                if r.amount != amount {
                    changed = true;
                    sql::exec(
                        tx,
                        "UPDATE payments SET amount = $3, currency = $4, updated_at = now() WHERE store_id = $1 AND id = $2",
                        args![r.id, amount, amount.currency.as_str()],
                    )
                    .await?;
                }
                out.push(r.id);
            }
            None => {
                changed = true;
                out.push(insert(tx, col, owner, method, d.store_credit, amount).await?);
            }
        }
    }
    changed |= !current.is_empty();
    for r in current {
        void_row(tx, r.id).await?;
    }
    // A session opened before this change was opened for another amount due.
    if changed && col == "cart_id" {
        crate::sessions::close_cart(tx, owner).await?;
    }
    Ok(out)
}

pub(crate) async fn draws(tx: &Tx, owner: PurchaseRef) -> Res<Vec<StoreCreditDraw>> {
    let (col, owner) = owner_col(owner);
    Ok(rows(tx, col, owner).await?.into_iter().map(|r| draw_of(r.credit, r.amount)).collect())
}

/// What the cart still owes after its store credit.
pub(crate) async fn due(tx: &Tx, cart: Uuid, total: Money) -> Res<Money> {
    let credit: Decimal = rows(tx, "cart_id", cart)
        .await?
        .iter()
        .filter(|r| r.amount.currency == total.currency)
        .map(|r| r.amount.amount)
        .sum();
    Ok(Money { amount: (total.amount - credit).max(Decimal::ZERO), currency: total.currency })
}

pub(crate) async fn invalidate(tx: &mut Tx, ports: &Ports, credit: Uuid) -> Res<()> {
    let found = sql::all(
        tx,
        "SELECT COALESCE(p.cart_id, o.cart_id) AS cart_id FROM payments p LEFT JOIN orders o ON o.store_id = p.store_id AND o.id = p.order_id \
         WHERE p.store_id = $1 AND p.store_credit_id = $2 AND p.status IN ('checkout', 'failed') ORDER BY 1",
        args![credit],
    )
    .await?;
    let mut carts = found.iter().filter_map(|r| sql::opt_id(tx, r, "cart_id").transpose()).collect::<Res<Vec<_>>>()?;
    carts.sort();
    carts.dedup();
    for cart in carts {
        ports.cart.lock_for_edit(tx, cart).await?;
        let voided = sql::exec(
            tx,
            "UPDATE payments SET previous_status = status, status = 'void', voided_at = now(), updated_at = now() \
             WHERE store_id = $1 AND cart_id = $2 AND store_credit_id = $3 AND status IN ('checkout', 'failed')",
            args![cart, credit],
        )
        .await?;
        if voided > 0 {
            crate::sessions::close_cart(tx, cart).await?;
            ports.cart.lose_stored_value(tx, cart).await?;
        }
    }
    Ok(())
}

/// Lock a draft order and its payments. Returns false when the draft is gone.
pub(crate) async fn lock_draft(tx: &Tx, order: Uuid) -> Res<bool> {
    if tx.dialect() == Dialect::Sqlite {
        sql::exec(tx, "UPDATE orders SET updated_at = updated_at WHERE store_id = $1 AND id = $2", args![order]).await?;
    }
    let found = sql::one(tx, "SELECT id FROM orders WHERE store_id = $1 AND id = $2 AND status = 'draft' FOR UPDATE", args![order]).await?;
    if found.is_none() {
        return Ok(false);
    }
    sql::all(tx, "SELECT id FROM payments WHERE store_id = $1 AND order_id = $2 ORDER BY id FOR UPDATE", args![order]).await?;
    Ok(true)
}

/// Spend every checkout store credit payment of a draft. The caller holds the draft lock.
pub(crate) async fn capture_all(tx: &mut Tx, pricing: &dyn PricingPort, order: Uuid) -> Res<Option<WorkflowError>> {
    let rows = rows(tx, "order_id", order).await?;
    if rows.iter().any(|r| r.status == "failed") {
        return Ok(Some(WorkflowError::new("payment_failed", "payment failed")));
    }
    for r in rows.iter().filter(|r| r.status == "checkout") {
        match pricing.store_credit_capture(tx, &draw_of(r.credit, r.amount), r.id).await {
            Ok(code) => {
                sql::exec(
                    tx,
                    "UPDATE payments SET previous_status = status, status = 'completed', operation = 'charge', operation_id = $3, \
                     operation_started_at = now(), operation_sent_at = now(), attempt = attempt + 1, provider_reference = $4, \
                     captured_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2",
                    args![r.id, Uuid::now_v7(), code.clone()],
                )
                .await?;
                crate::lifecycle::record_charge(tx, r.id, Uuid::now_v7(), &Some(code)).await?;
            }
            Err(e) if e.code == "insufficient_store_credit" => {
                sql::exec(
                    tx,
                    "UPDATE payments SET previous_status = status, status = 'failed', attempt = attempt + 1, failure_kind = 'declined', \
                     failure_code = 'insufficient_store_credit', updated_at = now() WHERE store_id = $1 AND id = $2",
                    args![r.id],
                )
                .await?;
                reopen(tx, pricing, order).await?;
                crate::sessions::unapply_draft(tx, order).await?;
                return Ok(Some(e));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

/// Void the store credit a draft spent and leave the same draws ready for another attempt.
/// The caller holds the draft lock.
pub(crate) async fn reopen(tx: &mut Tx, pricing: &dyn PricingPort, order: Uuid) -> Res<()> {
    let spent: Vec<Row> = rows(tx, "order_id", order).await?.into_iter().filter(|r| r.status == "completed").collect();
    if spent.is_empty() {
        return Ok(());
    }
    let method = method(tx).await?;
    for r in spent {
        pricing.store_credit_void(tx, r.credit, r.id).await?;
        void_row(tx, r.id).await?;
        insert(tx, "order_id", order, method, r.credit, r.amount).await?;
    }
    Ok(())
}
