use ecom_db::{DbDecimal, Dialect};
use ecom_kernel::Tx;
use ecom_kernel::ports::dto::WorkflowError;
use rust_decimal::Decimal;
use sea_orm::{ConnectionTrait, DatabaseBackend, QueryResult, Statement, Value};
use serde_json::Value as Json;
use uuid::Uuid;

pub type Result<T> = std::result::Result<T, WorkflowError>;

pub fn db_err(err: impl std::fmt::Display) -> WorkflowError {
    WorkflowError::new("internal_error", err.to_string())
}

/// A bind whose type is the same whether or not a value is present.
pub enum Arg {
    Id(Option<Uuid>),
    Text(Option<String>),
    Int(Option<i32>),
    Flag(bool),
    Money(Decimal),
    Json(String),
}

impl From<Uuid> for Arg {
    fn from(v: Uuid) -> Self {
        Arg::Id(Some(v))
    }
}
impl From<Option<Uuid>> for Arg {
    fn from(v: Option<Uuid>) -> Self {
        Arg::Id(v)
    }
}
impl From<&str> for Arg {
    fn from(v: &str) -> Self {
        Arg::Text(Some(v.into()))
    }
}
impl From<String> for Arg {
    fn from(v: String) -> Self {
        Arg::Text(Some(v))
    }
}
impl From<Option<String>> for Arg {
    fn from(v: Option<String>) -> Self {
        Arg::Text(v)
    }
}
impl From<i32> for Arg {
    fn from(v: i32) -> Self {
        Arg::Int(Some(v))
    }
}
impl From<Option<i32>> for Arg {
    fn from(v: Option<i32>) -> Self {
        Arg::Int(v)
    }
}
impl From<bool> for Arg {
    fn from(v: bool) -> Self {
        Arg::Flag(v)
    }
}
impl From<Decimal> for Arg {
    fn from(v: Decimal) -> Self {
        Arg::Money(v)
    }
}
impl From<&Json> for Arg {
    fn from(v: &Json) -> Self {
        Arg::Json(v.to_string())
    }
}

/// PostgreSQL-style SQL where `$1` is the store id and `$2..` are `args`.
fn statement(tx: &Tx, sql: &str, args: Vec<Arg>) -> Result<Statement> {
    let dialect = tx.dialect();
    let source = match dialect {
        Dialect::Postgres => sql.to_string(),
        Dialect::Sqlite => sql
            .replace("now()", "datetime('now')")
            .replace("::text", "")
            .replace("CAST($5 AS numeric)", "$5")
            .replace("CAST($6 AS numeric)", "$6"),
    };
    let params: Vec<Arg> = std::iter::once(tx.store_id().into()).chain(args).collect();
    let mut parts = source.split('$');
    let mut text = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let digits = part.chars().take_while(char::is_ascii_digit).count();
        let n: usize = part[..digits].parse().expect("numbered placeholder");
        match (dialect, &params[n - 1]) {
            (Dialect::Sqlite, _) => text.push_str(&format!("?{n}")),
            (Dialect::Postgres, Arg::Id(_)) => text.push_str(&format!("${n}::uuid")),
            (Dialect::Postgres, Arg::Money(_)) => text.push_str(&format!("CAST(${n} AS numeric)")),
            (Dialect::Postgres, Arg::Json(_)) => text.push_str(&format!("${n}::jsonb")),
            (Dialect::Postgres, _) => text.push_str(&format!("${n}")),
        }
        text.push_str(&part[digits..]);
    }
    let mut values = Vec::with_capacity(params.len());
    for arg in params {
        values.push(match (dialect, arg) {
            (Dialect::Postgres, Arg::Id(id)) => Value::from(id.map(|id| id.to_string())),
            (Dialect::Sqlite, Arg::Id(id)) => Value::from(id.map(|id| id.as_bytes().to_vec())),
            (_, Arg::Text(v)) => v.into(),
            (_, Arg::Int(v)) => v.into(),
            (_, Arg::Flag(v)) => v.into(),
            (Dialect::Postgres, Arg::Money(v)) => v.to_string().into(),
            (Dialect::Sqlite, Arg::Money(v)) => DbDecimal::<4>::new(v)
                .and_then(|d| d.sqlite_integer())
                .map_err(|e| WorkflowError::new("validation_error", e))?
                .into(),
            (_, Arg::Json(v)) => v.into(),
        });
    }
    let backend = match dialect {
        Dialect::Postgres => DatabaseBackend::Postgres,
        Dialect::Sqlite => DatabaseBackend::Sqlite,
    };
    Ok(Statement::from_sql_and_values(backend, text, values))
}

pub async fn all(tx: &Tx, sql: &str, args: Vec<Arg>) -> Result<Vec<QueryResult>> {
    tx.conn()
        .query_all_raw(statement(tx, sql, args)?)
        .await
        .map_err(db_err)
}

pub async fn one(tx: &Tx, sql: &str, args: Vec<Arg>) -> Result<Option<QueryResult>> {
    tx.conn()
        .query_one_raw(statement(tx, sql, args)?)
        .await
        .map_err(db_err)
}

pub async fn exec(tx: &Tx, sql: &str, args: Vec<Arg>) -> Result<u64> {
    Ok(tx
        .conn()
        .execute_raw(statement(tx, sql, args)?)
        .await
        .map_err(db_err)?
        .rows_affected())
}

pub fn opt_id(row: &QueryResult, col: &str) -> Result<Option<Uuid>> {
    if let Ok(id) = row.try_get::<Option<Uuid>>("", col) {
        return Ok(id);
    }
    if let Ok(raw) = row.try_get::<Option<Vec<u8>>>("", col) {
        return raw
            .map(|raw| Uuid::from_slice(&raw).map_err(db_err))
            .transpose();
    }
    let raw: Option<String> = row.try_get("", col).map_err(db_err)?;
    raw.map(|raw| Uuid::parse_str(&raw).map_err(db_err))
        .transpose()
}

pub fn id(row: &QueryResult, col: &str) -> Result<Uuid> {
    opt_id(row, col)?.ok_or_else(|| db_err(format!("{col} is null")))
}

pub fn text(row: &QueryResult, col: &str) -> Result<String> {
    row.try_get("", col).map_err(db_err)
}

pub fn opt_text(row: &QueryResult, col: &str) -> Result<Option<String>> {
    row.try_get("", col).map_err(db_err)
}

pub fn int(row: &QueryResult, col: &str) -> Result<i32> {
    if let Ok(value) = row.try_get::<i32>("", col) {
        return Ok(value);
    }
    let value: i64 = row.try_get("", col).map_err(db_err)?;
    i32::try_from(value).map_err(db_err)
}

pub fn opt_int(row: &QueryResult, col: &str) -> Result<Option<i32>> {
    row.try_get("", col).map_err(db_err)
}

pub fn flag(row: &QueryResult, col: &str) -> Result<bool> {
    row.try_get::<bool>("", col)
        .or_else(|_| row.try_get::<i32>("", col).map(|v| v != 0))
        .map_err(db_err)
}

pub fn money(tx: &Tx, row: &QueryResult, col: &str) -> Result<Decimal> {
    match tx.dialect() {
        Dialect::Postgres => row.try_get("", col).map_err(db_err),
        Dialect::Sqlite => {
            let stored: i64 = row.try_get("", col).map_err(db_err)?;
            Ok(DbDecimal::<4>::from_sqlite_integer(stored).0)
        }
    }
}

/// Reads a JSON column selected as `col::text AS col`.
pub fn json(row: &QueryResult, col: &str) -> Result<Json> {
    serde_json::from_str(&text(row, col)?).map_err(db_err)
}

/// A money amount at its currency's number of decimals.
pub fn money_amount(money: ecom_types::Money) -> String {
    let mut value = money.amount;
    value.rescale(money.currency.exponent());
    value.to_string()
}

/// The decimal string format carts already use.
pub fn amount(value: Decimal) -> String {
    let mut text = value.normalize().to_string();
    if !text.contains('.') {
        text.push_str(".00");
    }
    text
}
