use ecom_db::Dialect;
use ecom_kernel::ports::dto::WorkflowError;
use ecom_kernel::{Db, TenantContext, Tx};
use sea_orm::{ConnectionTrait, QueryResult, Statement, Value};
use uuid::Uuid;

pub type Res<T> = Result<T, WorkflowError>;

pub fn internal(err: impl std::fmt::Display) -> WorkflowError {
    WorkflowError::new("internal_error", err.to_string())
}

macro_rules! args {
    ($($arg:expr),* $(,)?) => { vec![$($crate::sql::Arg::from($arg)),*] };
}
pub(crate) use args;

/// A bind whose type is the same whether or not a value is present.
pub enum Arg {
    Id(Option<Uuid>),
    Text(Option<String>),
    Int(Option<i32>),
    Json(String),
    Bytes(Vec<u8>),
    /// Unix seconds.
    Time(Option<i64>),
}

macro_rules! from_arg {
    ($($ty:ty => $v:ident => $arg:expr),* $(,)?) => {
        $(impl From<$ty> for Arg {
            fn from($v: $ty) -> Self {
                $arg
            }
        })*
    };
}

from_arg! {
    Uuid => v => Arg::Id(Some(v)),
    Option<Uuid> => v => Arg::Id(v),
    &str => v => Arg::Text(Some(v.to_string())),
    String => v => Arg::Text(Some(v)),
    &String => v => Arg::Text(Some(v.clone())),
    Option<String> => v => Arg::Text(v),
    &Option<String> => v => Arg::Text(v.clone()),
    i32 => v => Arg::Int(Some(v)),
    Option<i32> => v => Arg::Int(v),
    &serde_json::Value => v => Arg::Json(v.to_string()),
    Vec<u8> => v => Arg::Bytes(v),
    i64 => v => Arg::Time(Some(v)),
}

/// PostgreSQL-style SQL where `$1` is the store id and `$2..` are `args`.
fn statement(tx: &Tx, sql: &str, args: Vec<Arg>) -> Statement {
    let dialect = tx.dialect();
    let source = match dialect {
        Dialect::Postgres => sql.to_string(),
        Dialect::Sqlite => sql
            .replace("now()", "datetime('now')")
            .replace("::text", "")
            .replace(" FOR UPDATE", ""),
    };
    let params: Vec<Arg> = std::iter::once(tx.store_id().into()).chain(args).collect();
    let mut parts = source.split('$');
    let mut text = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let digits = part.chars().take_while(char::is_ascii_digit).count();
        let n: usize = part[..digits].parse().expect("numbered placeholder");
        match (dialect, &params[n - 1]) {
            (Dialect::Sqlite, Arg::Time(_)) => text.push_str(&format!("datetime(?{n}, 'unixepoch')")),
            (Dialect::Sqlite, _) => text.push_str(&format!("?{n}")),
            (Dialect::Postgres, Arg::Time(_)) => text.push_str(&format!("to_timestamp(${n}::bigint)")),
            (Dialect::Postgres, Arg::Id(_)) => text.push_str(&format!("${n}::uuid")),
            (Dialect::Postgres, Arg::Json(_)) => text.push_str(&format!("${n}::jsonb")),
            (Dialect::Postgres, _) => text.push_str(&format!("${n}")),
        }
        text.push_str(&part[digits..]);
    }
    let values: Vec<Value> = params
        .into_iter()
        .map(|arg| match (dialect, arg) {
            (Dialect::Postgres, Arg::Id(id)) => id.map(|id| id.to_string()).into(),
            (Dialect::Sqlite, Arg::Id(id)) => id.map(|id| id.as_bytes().to_vec()).into(),
            (_, Arg::Text(v)) => v.into(),
            (_, Arg::Int(v)) => v.into(),
            (_, Arg::Json(v)) => v.into(),
            (_, Arg::Bytes(v)) => v.into(),
            (_, Arg::Time(v)) => v.into(),
        })
        .collect();
    Statement::from_sql_and_values(crate::backend(dialect), text, values)
}

pub async fn all(tx: &Tx, sql: &str, args: Vec<Arg>) -> Res<Vec<QueryResult>> {
    tx.conn().query_all_raw(statement(tx, sql, args)).await.map_err(internal)
}

pub async fn one(tx: &Tx, sql: &str, args: Vec<Arg>) -> Res<Option<QueryResult>> {
    tx.conn().query_one_raw(statement(tx, sql, args)).await.map_err(internal)
}

pub async fn exec(tx: &Tx, sql: &str, args: Vec<Arg>) -> Res<u64> {
    Ok(tx.conn().execute_raw(statement(tx, sql, args)).await.map_err(internal)?.rows_affected())
}

pub fn get<T: sea_orm::TryGetable>(row: &QueryResult, col: &str) -> Res<T> {
    row.try_get("", col).map_err(internal)
}

pub fn opt_id(tx: &Tx, row: &QueryResult, col: &str) -> Res<Option<Uuid>> {
    match tx.dialect() {
        Dialect::Postgres => get(row, col),
        Dialect::Sqlite => get::<Option<Vec<u8>>>(row, col)?
            .map(|raw| Uuid::from_slice(&raw).map_err(internal))
            .transpose(),
    }
}

pub fn id(tx: &Tx, row: &QueryResult, col: &str) -> Res<Uuid> {
    opt_id(tx, row, col)?.ok_or_else(|| internal(format!("{col} is null")))
}

/// Reads a JSON column selected as `col::text AS col`.
pub fn json(row: &QueryResult, col: &str) -> Res<serde_json::Value> {
    serde_json::from_str(&get::<String>(row, col)?).map_err(internal)
}

pub fn stamp(tx: &Tx, col: &str) -> String {
    format!("{} AS {col}", ecom_db::dialect::rfc3339_expr(tx.dialect(), col))
}

pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

/// Take the SQLite write lock before any read, so a writer never has to upgrade.
pub async fn begin_write(tx: &Tx, table: &str) -> Res<()> {
    if tx.dialect() == Dialect::Sqlite {
        exec(tx, &format!("UPDATE {table} SET updated_at = updated_at WHERE store_id = $1 AND 0"), vec![]).await?;
    }
    Ok(())
}

pub async fn write(db: &Db, tenant: &TenantContext, table: &str) -> Res<Tx> {
    let tx = db.begin(tenant).await.map_err(internal)?;
    begin_write(&tx, table).await?;
    Ok(tx)
}

pub async fn commit(tx: Tx) -> Res<()> {
    tx.commit().await.map_err(internal)
}

/// Error text safe to store: no NUL characters and bounded.
pub fn stored(text: &str, max: usize) -> String {
    text.chars().filter(|c| *c != '\0').take(max).collect()
}
