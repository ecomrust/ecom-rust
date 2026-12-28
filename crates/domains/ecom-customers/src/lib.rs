//! Customer profiles and ownerless checkout addresses.

mod sql;

use ecom_db::Dialect;
use ecom_kernel::ports::dto::{CustomerInfo, NewCustomer, WorkflowError};
use ecom_kernel::ports::CustomerPort;
use ecom_kernel::Tx;
use sea_orm::{ConnectionTrait, Statement};
use uuid::Uuid;

use sql::{backend, parse_uuid, uuid_val};

pub fn name() -> &'static str {
    "ecom-customers"
}

#[derive(Clone)]
pub struct Customers;

fn db_err(err: sea_orm::DbErr) -> WorkflowError {
    WorkflowError::new("internal_error", err.to_string())
}

pub async fn register_profile(tx: &mut Tx, email: &str) -> Result<Uuid, WorkflowError> {
    let email = normalize_email(email)?;
    if find_id(tx, &email).await?.is_some() {
        return Err(WorkflowError::new("validation_error", "email is already used"));
    }
    let id = Uuid::now_v7();
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO customers (id, store_id, email, status, total_spent_currency, metadata, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3, 'active', 'USD', '{}'::jsonb, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO customers (id, store_id, email, status, total_spent_currency, metadata, created_at, updated_at) \
             VALUES (?, ?, ?, 'active', 'USD', '{}', datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), tx.store_id()),
                email.into(),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(id)
}

pub async fn email_of(tx: &Tx, id: Uuid) -> Result<String, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT email FROM customers WHERE store_id = $1::uuid AND id = $2::uuid AND status = 'active'"
        }
        Dialect::Sqlite => {
            "SELECT email FROM customers WHERE store_id = ? AND id = ? AND status = 'active'"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), id),
            ],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("not_found", "customer was not found"))?;
    row.try_get("", "email").map_err(db_err)
}

fn normalize_email(email: &str) -> Result<String, WorkflowError> {
    let email = email.trim().to_ascii_lowercase();
    if email.is_empty() || email.len() > 254 || !email.contains('@') {
        return Err(WorkflowError::new("validation_error", "email is invalid"));
    }
    Ok(email)
}

async fn find_id(tx: &Tx, email: &str) -> Result<Option<Uuid>, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM customers WHERE store_id = $1::uuid AND email = $2 AND status = 'active'"
        }
        Dialect::Sqlite => {
            "SELECT id FROM customers WHERE store_id = ? AND email = ? AND status = 'active'"
        }
    };
    let Some(row) = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                email.to_string().into(),
            ],
        ))
        .await
        .map_err(db_err)?
    else {
        return Ok(None);
    };
    parse_uuid(tx.dialect(), &row, "id")
        .map(Some)
        .map_err(|e| WorkflowError::new("internal_error", e))
}

#[async_trait::async_trait]
impl CustomerPort for Customers {
    async fn customer(&self, tx: &Tx, id: Uuid) -> Result<CustomerInfo, WorkflowError> {
        Ok(CustomerInfo {
            id,
            email: email_of(tx, id).await?,
        })
    }

    async fn find_by_email(
        &self,
        tx: &Tx,
        email: &str,
    ) -> Result<Option<CustomerInfo>, WorkflowError> {
        let email = normalize_email(email)?;
        let Some(id) = find_id(tx, &email).await? else {
            return Ok(None);
        };
        Ok(Some(CustomerInfo { id, email }))
    }

    async fn register(&self, tx: &mut Tx, input: NewCustomer) -> Result<Uuid, WorkflowError> {
        register_profile(tx, &input.email).await
    }
}
