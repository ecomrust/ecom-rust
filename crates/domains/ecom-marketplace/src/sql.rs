use ecom_db::Dialect;
use ecom_kernel::Tx;
use ecom_kernel::ports::dto::WorkflowError;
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
    Flag(bool),
    Json(String),
    Bytes(Vec<u8>),
    Money(rust_decimal::Decimal),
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
    bool => v => Arg::Flag(v),
    &serde_json::Value => v => Arg::Json(v.to_string()),
    serde_json::Value => v => Arg::Json(v.to_string()),
    Vec<u8> => v => Arg::Bytes(v),
    i64 => v => Arg::Time(Some(v)),
    rust_decimal::Decimal => v => Arg::Money(v),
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
            (Dialect::Sqlite, Arg::Time(_)) => {
                text.push_str(&format!("datetime(?{n}, 'unixepoch')"))
            }
            (Dialect::Sqlite, _) => text.push_str(&format!("?{n}")),
            (Dialect::Postgres, Arg::Time(_)) => {
                text.push_str(&format!("to_timestamp(${n}::bigint)"))
            }
            (Dialect::Postgres, Arg::Id(_)) => text.push_str(&format!("${n}::uuid")),
            (Dialect::Postgres, Arg::Money(_)) => text.push_str(&format!("CAST(${n} AS numeric)")),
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
            (Dialect::Postgres, Arg::Flag(v)) => v.into(),
            (Dialect::Sqlite, Arg::Flag(v)) => i32::from(v).into(),
            (_, Arg::Json(v)) => v.into(),
            (_, Arg::Bytes(v)) => v.into(),
            (_, Arg::Time(v)) => v.into(),
            (Dialect::Postgres, Arg::Money(v)) => v.to_string().into(),
            (Dialect::Sqlite, Arg::Money(v)) => ecom_db::DbDecimal::<4>::new(v)
                .and_then(|d| d.sqlite_integer())
                .expect("bounded money")
                .into(),
        })
        .collect();
    Statement::from_sql_and_values(backend(dialect), text, values)
}

pub async fn all(tx: &Tx, sql: &str, args: Vec<Arg>) -> Res<Vec<QueryResult>> {
    tx.conn()
        .query_all_raw(statement(tx, sql, args))
        .await
        .map_err(internal)
}

pub async fn one(tx: &Tx, sql: &str, args: Vec<Arg>) -> Res<Option<QueryResult>> {
    tx.conn()
        .query_one_raw(statement(tx, sql, args))
        .await
        .map_err(internal)
}

pub async fn exec(tx: &Tx, sql: &str, args: Vec<Arg>) -> Res<u64> {
    Ok(tx
        .conn()
        .execute_raw(statement(tx, sql, args))
        .await
        .map_err(internal)?
        .rows_affected())
}

pub fn get<T: sea_orm::TryGetable>(row: &QueryResult, col: &str) -> Res<T> {
    row.try_get("", col).map_err(internal)
}

/// Text or JSON columns that PostgreSQL stores as jsonb or timestamptz.
pub fn textish(row: &QueryResult, col: &str) -> Res<Option<String>> {
    if let Ok(value) = row.try_get::<Option<String>>("", col) {
        return Ok(value);
    }
    if let Ok(value) = row.try_get::<Option<serde_json::Value>>("", col) {
        return Ok(value.map(|v| v.to_string()));
    }
    Err(internal(format!("{col} could not be read")))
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

/// Take the SQLite write lock before any read, so a writer never has to upgrade.
pub async fn begin_write(tx: &Tx, table: &str) -> Res<()> {
    if tx.dialect() == Dialect::Sqlite {
        exec(
            tx,
            &format!("UPDATE {table} SET updated_at = updated_at WHERE store_id = $1 AND 0"),
            vec![],
        )
        .await?;
    }
    Ok(())
}

pub fn backend(dialect: Dialect) -> sea_orm::DatabaseBackend {
    match dialect {
        Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
        Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
    }
}

pub fn flag(row: &QueryResult, col: &str) -> Res<bool> {
    row.try_get::<bool>("", col)
        .or_else(|_| row.try_get::<i32>("", col).map(|v| v != 0))
        .map_err(internal)
}

pub fn money(tx: &Tx, row: &QueryResult, col: &str) -> Res<rust_decimal::Decimal> {
    match tx.dialect() {
        Dialect::Postgres => get(row, col),
        Dialect::Sqlite => Ok(ecom_db::DbDecimal::<4>::from_sqlite_integer(get(row, col)?).0),
    }
}
