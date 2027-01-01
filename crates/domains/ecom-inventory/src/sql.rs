macro_rules! args {
    ($($arg:expr),* $(,)?) => { vec![$($crate::sql::Arg::from($arg)),*] };
}
pub(crate) use args;

use crate::WorkflowError;
use ecom_kernel::Tx;
use sea_orm::{ConnectionTrait, QueryResult, Statement};
use ecom_db::Dialect;
use sea_orm::Value;
use uuid::Uuid;

pub fn backend(dialect: Dialect) -> sea_orm::DatabaseBackend {
    match dialect {
        Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
        Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
    }
}

pub fn uuid_val(dialect: Dialect, id: Uuid) -> Value {
    match dialect {
        Dialect::Postgres => id.to_string().into(),
        Dialect::Sqlite => id.as_bytes().to_vec().into(),
    }
}

pub fn opt_uuid(
    dialect: Dialect,
    row: &sea_orm::QueryResult,
    col: &str,
) -> Result<Option<Uuid>, String> {
    if let Ok(raw) = row.try_get::<Option<Uuid>>("", col) {
        return Ok(raw);
    }
    if let Ok(raw) = row.try_get::<Option<String>>("", col) {
        return match raw {
            Some(raw) => Uuid::parse_str(&raw).map(Some).map_err(|e| e.to_string()),
            None => Ok(None),
        };
    }
    if let Ok(raw) = row.try_get::<Option<Vec<u8>>>("", col) {
        return match raw {
            Some(raw) => Uuid::from_slice(&raw).map(Some).map_err(|e| e.to_string()),
            None => Ok(None),
        };
    }
    parse_uuid(dialect, row, col).map(Some)
}

pub fn parse_uuid(dialect: Dialect, row: &sea_orm::QueryResult, col: &str) -> Result<Uuid, String> {
    match dialect {
        Dialect::Postgres => {
            if let Ok(id) = row.try_get::<Uuid>("", col) {
                return Ok(id);
            }
            let raw: String = row.try_get("", col).map_err(|e| e.to_string())?;
            Uuid::parse_str(&raw).map_err(|e| e.to_string())
        }
        Dialect::Sqlite => {
            let raw: Vec<u8> = row.try_get("", col).map_err(|e| e.to_string())?;
            Uuid::from_slice(&raw).map_err(|e| e.to_string())
        }
    }
}

/// One argument for [`stmt`]. Optional values keep their type when `None`.
pub enum Arg {
    Id(Option<Uuid>),
    Text(Option<String>),
    Int(Option<i32>),
    Bool(bool),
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
    Option<String> => v => Arg::Text(v),
    &Option<String> => v => Arg::Text(v.clone()),
    i32 => v => Arg::Int(Some(v)),
    Option<i32> => v => Arg::Int(v),
    bool => v => Arg::Bool(v),
}

/// Build a statement from PostgreSQL-style SQL. `$1` is always the store id, and `args` follow.
fn stmt(tx: &Tx, sql: &str, args: Vec<Arg>) -> Statement {
    let dialect = tx.dialect();
    let source = match dialect {
        Dialect::Postgres => sql.to_string(),
        Dialect::Sqlite => sql.replace("now()", "datetime('now')").replace("::bigint", ""),
    };
    let params: Vec<Arg> = std::iter::once(Arg::Id(Some(tx.store_id()))).chain(args).collect();
    let mut parts = source.split('$');
    let mut text = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let digits = part.chars().take_while(char::is_ascii_digit).count();
        let n: usize = part[..digits].parse().expect("numbered placeholder");
        match (dialect, &params[n - 1]) {
            (Dialect::Sqlite, _) => text.push_str(&format!("?{n}")),
            (Dialect::Postgres, Arg::Id(_)) => text.push_str(&format!("${n}::uuid")),
            (Dialect::Postgres, _) => text.push_str(&format!("${n}")),
        }
        text.push_str(&part[digits..]);
    }
    let values: Vec<Value> = params
        .into_iter()
        .map(|arg| match arg {
            Arg::Id(Some(id)) => uuid_val(dialect, id),
            Arg::Id(None) => match dialect {
                Dialect::Postgres => Value::String(None),
                Dialect::Sqlite => Value::Bytes(None),
            },
            Arg::Text(text) => text.into(),
            Arg::Int(n) => n.into(),
            Arg::Bool(b) => match dialect {
                Dialect::Postgres => b.into(),
                Dialect::Sqlite => i32::from(b).into(),
            },
        })
        .collect();
    Statement::from_sql_and_values(backend(dialect), text, values)
}

pub async fn exec(tx: &Tx, sql: &str, args: Vec<Arg>) -> Result<u64, WorkflowError> {
    tx.conn()
        .execute_raw(stmt(tx, sql, args))
        .await
        .map(|done| done.rows_affected())
        .map_err(crate::db_err)
}

pub async fn one(tx: &Tx, sql: &str, args: Vec<Arg>) -> Result<Option<QueryResult>, WorkflowError> {
    tx.conn().query_one_raw(stmt(tx, sql, args)).await.map_err(crate::db_err)
}

pub async fn all(tx: &Tx, sql: &str, args: Vec<Arg>) -> Result<Vec<QueryResult>, WorkflowError> {
    tx.conn().query_all_raw(stmt(tx, sql, args)).await.map_err(crate::db_err)
}

pub fn uid(tx: &Tx, row: &QueryResult, col: &str) -> Result<Uuid, WorkflowError> {
    parse_uuid(tx.dialect(), row, col).map_err(|e| WorkflowError::new("internal_error", e))
}

pub fn opt_uid(tx: &Tx, row: &QueryResult, col: &str) -> Result<Option<Uuid>, WorkflowError> {
    opt_uuid(tx.dialect(), row, col).map_err(|e| WorkflowError::new("internal_error", e))
}

pub fn get<T: sea_orm::TryGetable>(row: &QueryResult, col: &str) -> Result<T, WorkflowError> {
    row.try_get("", col).map_err(crate::db_err)
}

pub fn flag(row: &QueryResult, col: &str) -> Result<bool, WorkflowError> {
    row.try_get::<bool>("", col)
        .or_else(|_| row.try_get::<i32>("", col).map(|v| v != 0))
        .map_err(crate::db_err)
}

/// A `LIKE` pattern matching `search` anywhere, escaped with `!`.
pub fn contains(search: &str) -> Result<Option<String>, WorkflowError> {
    let search = search.trim();
    if search.chars().count() > 256 || search.contains('\0') {
        return Err(WorkflowError::invalid("search", "is longer than 256 characters"));
    }
    if search.is_empty() {
        return Ok(None);
    }
    let escaped = search.replace('!', "!!").replace('%', "!%").replace('_', "!_");
    Ok(Some(format!("%{escaped}%")))
}

/// SQLite cannot upgrade a transaction that already read, so writers take the lock first.
pub async fn begin_write(tx: &Tx) -> Result<(), WorkflowError> {
    if tx.dialect() == Dialect::Sqlite {
        exec(tx, "UPDATE stock_levels SET updated_at = updated_at WHERE store_id = $1 AND 0", vec![]).await?;
    }
    Ok(())
}

pub fn for_update(tx: &Tx) -> &'static str {
    match tx.dialect() {
        Dialect::Postgres => " FOR UPDATE",
        Dialect::Sqlite => "",
    }
}

/// A statement under construction whose next placeholder is `$n`.
pub struct Query {
    pub sql: String,
    pub args: Vec<Arg>,
}

impl Query {
    pub fn new(sql: impl Into<String>) -> Self {
        Self { sql: sql.into(), args: Vec::new() }
    }

    pub fn bind(&mut self, arg: impl Into<Arg>) -> String {
        self.args.push(arg.into());
        format!("${}", self.args.len() + 1)
    }

    pub fn ids(&mut self, ids: &[Uuid]) -> String {
        ids.iter().map(|id| self.bind(*id)).collect::<Vec<_>>().join(", ")
    }
}
