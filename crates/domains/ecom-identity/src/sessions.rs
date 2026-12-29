use ecom_db::Dialect;
use ecom_kernel::{Db, GlobalTx};
use sea_orm::{ConnectionTrait, QueryResult, Statement, Value};
use uuid::Uuid;

use crate::setup::IdentityError;
use crate::sql::{backend, uuid_val};

fn internal(err: impl std::fmt::Display) -> IdentityError {
    IdentityError::new("internal_error", err.to_string())
}

fn statement(tx: &GlobalTx, postgres: &str, sqlite: &str, values: Vec<Value>) -> Statement {
    let sql = match tx.dialect() {
        Dialect::Postgres => postgres,
        Dialect::Sqlite => sqlite,
    };
    Statement::from_sql_and_values(backend(tx.dialect()), sql, values)
}

async fn one(
    tx: &GlobalTx,
    postgres: &str,
    sqlite: &str,
    values: Vec<Value>,
) -> Result<Option<QueryResult>, IdentityError> {
    tx.conn()
        .query_one_raw(statement(tx, postgres, sqlite, values))
        .await
        .map_err(internal)
}

fn get<T: sea_orm::TryGetable>(row: &QueryResult, col: &str) -> Result<T, IdentityError> {
    row.try_get("", col).map_err(internal)
}

#[derive(Debug, Clone)]
pub struct Account {
    pub id: Uuid,
    pub email: String,
    pub first_name: String,
    pub last_name: String,
    pub stores: Vec<Uuid>,
}

/// The staff profile and the stores where the user holds a role.
pub async fn account(db: &Db, user_id: Uuid) -> Result<Account, IdentityError> {
    let tx = db.begin_global().await.map_err(internal)?;
    let row = one(
        &tx,
        "SELECT email, first_name, last_name FROM users WHERE id = $1::uuid AND deleted_at IS NULL",
        "SELECT email, first_name, last_name FROM users WHERE id = ? AND deleted_at IS NULL",
        vec![uuid_val(tx.dialect(), user_id)],
    )
    .await?
    .ok_or_else(|| IdentityError::new("invalid_token", "account was not found"))?;
    let mut stores = ecom_db::system::list_user_stores(tx.conn(), tx.dialect(), user_id)
        .await
        .map_err(internal)?;
    stores.sort();
    tx.rollback().await.map_err(internal)?;
    Ok(Account {
        id: user_id,
        email: get(&row, "email")?,
        first_name: get::<Option<String>>(&row, "first_name")?.unwrap_or_default(),
        last_name: get::<Option<String>>(&row, "last_name")?.unwrap_or_default(),
        stores,
    })
}
