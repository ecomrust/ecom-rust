//! Customer profiles and addresses.

mod sql;

use std::sync::Arc;

use ecom_kernel::ports::dto::{CustomerInfo, NewCustomer, WorkflowError};
use ecom_kernel::ports::{CustomerPort, StorePort};
use ecom_kernel::Tx;
use serde_json::json;
use uuid::Uuid;

use sql::{Res, args, exec, get, one};

pub fn name() -> &'static str {
    "ecom-customers"
}

const TABLE: &str = "customers";

#[derive(Clone)]
pub struct Customers {
    pub stores: Arc<dyn StorePort>,
}

fn missing() -> WorkflowError {
    WorkflowError::new("not_found", "customer was not found")
}

fn email_taken() -> WorkflowError {
    WorkflowError::invalid("email", "is already used")
}

fn normalize_email(email: &str) -> Res<String> {
    let email = email.trim().to_ascii_lowercase();
    let shaped = email.split_once('@').is_some_and(|(user, host)| !user.is_empty() && !host.is_empty());
    if !shaped || email.len() > 254 || email.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(WorkflowError::invalid("email", "is invalid"));
    }
    Ok(email)
}

/// A trimmed optional text, with blanks stored as null.
fn text(field: &'static str, raw: Option<String>) -> Res<Option<String>> {
    let Some(raw) = raw else { return Ok(None) };
    let value = raw.trim();
    if value.chars().count() > 255 || value.chars().any(char::is_control) {
        return Err(WorkflowError::invalid(field, "must be at most 255 characters"));
    }
    Ok((!value.is_empty()).then(|| value.to_string()))
}

async fn emit(tx: &mut Tx, action: &str, id: Uuid) -> Res<()> {
    tx.emit(&format!("customer.{action}"), &json!({"customer_id": id}).to_string())
        .await
        .map_err(sql::internal)?;
    Ok(())
}

async fn info(tx: &Tx, id: Uuid) -> Res<CustomerInfo> {
    let row = one(tx, "SELECT email FROM customers WHERE store_id = $1 AND id = $2 AND status = 'active'", args![id])
        .await?
        .ok_or_else(missing)?;
    Ok(CustomerInfo { id, email: get(&row, "email")? })
}

async fn lock_row(tx: &Tx, id: Uuid) -> Res<()> {
    sql::begin_write(tx, TABLE).await?;
    one(tx, "SELECT id FROM customers WHERE store_id = $1 AND id = $2 AND status = 'active' FOR UPDATE", args![id])
        .await?
        .ok_or_else(missing)?;
    Ok(())
}

async fn create(tx: &mut Tx, stores: &dyn StorePort, input: NewCustomer) -> Res<Uuid> {
    let email = normalize_email(&input.email)?;
    let first = text("first_name", input.first_name)?;
    let last = text("last_name", input.last_name)?;
    let phone = text("phone", input.phone)?;
    sql::begin_write(tx, TABLE).await?;
    let markets = stores.markets(tx).await?;
    let currency = markets
        .iter()
        .find(|m| m.is_default)
        .or(markets.first())
        .map(|m| m.currency.clone())
        .ok_or_else(|| sql::internal("store has no market"))?;
    let id = Uuid::now_v7();
    let inserted = exec(
        tx,
        "INSERT INTO customers (id, store_id, email, first_name, last_name, phone, status, total_spent_currency, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, 'active', $7, now(), now()) ON CONFLICT (store_id, email) DO NOTHING",
        args![id, email, first, last, phone, currency],
    )
    .await?;
    if inserted == 0 {
        return Err(email_taken());
    }
    emit(tx, "created", id).await?;
    Ok(id)
}

#[async_trait::async_trait]
impl CustomerPort for Customers {
    async fn customer(&self, tx: &Tx, id: Uuid) -> Res<CustomerInfo> {
        info(tx, id).await
    }

    async fn find_by_email(&self, tx: &Tx, email: &str) -> Res<Option<CustomerInfo>> {
        let Ok(email) = normalize_email(email) else { return Ok(None) };
        let row = one(tx, "SELECT id FROM customers WHERE store_id = $1 AND email = $2 AND status = 'active'", args![&email]).await?;
        row.map(|r| Ok(CustomerInfo { id: sql::id(tx, &r, "id")?, email })).transpose()
    }

    async fn register(&self, tx: &mut Tx, input: NewCustomer) -> Res<Uuid> {
        create(tx, &*self.stores, input).await
    }

    async fn lock(&self, tx: &mut Tx, id: Uuid) -> Res<CustomerInfo> {
        lock_row(tx, id).await?;
        info(tx, id).await
    }
}
