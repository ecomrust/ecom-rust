macro_rules! args {
    ($($arg:expr),* $(,)?) => { vec![$($crate::sql::Arg::from($arg)),*] };
}
pub(crate) use args;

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

pub fn opt_uuid(dialect: Dialect, row: &sea_orm::QueryResult, col: &str) -> Result<Option<Uuid>, String> {
    match dialect {
        Dialect::Postgres => {
            if let Ok(id) = row.try_get::<Option<Uuid>>("", col) {
                return Ok(id);
            }
            let raw: Option<String> = row.try_get("", col).map_err(|e| e.to_string())?;
            match raw {
                Some(raw) => Uuid::parse_str(&raw).map(Some).map_err(|e| e.to_string()),
                None => Ok(None),
            }
        }
        Dialect::Sqlite => {
            let raw: Option<Vec<u8>> = row.try_get("", col).map_err(|e| e.to_string())?;
            match raw {
                Some(raw) => Uuid::from_slice(&raw).map(Some).map_err(|e| e.to_string()),
                None => Ok(None),
            }
        }
    }
}

/// One argument for [`stmt`]. Optional values keep their type when `None`.
pub enum Arg {
    Id(Uuid),
    Text(Option<String>),
    Int(i32),
}

impl From<Uuid> for Arg {
    fn from(v: Uuid) -> Self {
        Arg::Id(v)
    }
}
impl From<&str> for Arg {
    fn from(v: &str) -> Self {
        Arg::Text(Some(v.to_string()))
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
        Arg::Int(v)
    }
}

/// Build a statement from PostgreSQL-style SQL. `$1` is always the store id, and `args` follow.
fn stmt(tx: &ecom_kernel::Tx, sql: &str, args: Vec<Arg>) -> sea_orm::Statement {
    let dialect = tx.dialect();
    let source = match dialect {
        Dialect::Postgres => sql.to_string(),
        Dialect::Sqlite => sql.replace("now()", "datetime('now')").replace("::bigint", ""),
    };
    let params: Vec<Arg> = std::iter::once(Arg::Id(tx.store_id())).chain(args).collect();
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
            Arg::Id(id) => uuid_val(dialect, id),
            Arg::Text(text) => text.into(),
            Arg::Int(n) => n.into(),
        })
        .collect();
    sea_orm::Statement::from_sql_and_values(backend(dialect), text, values)
}

/// `IN` placeholders and binds for `ids`, numbering from `$first`.
pub fn in_list(first: usize, ids: &[Uuid]) -> (String, Vec<Arg>) {
    let list = (first..first + ids.len())
        .map(|n| format!("${n}"))
        .collect::<Vec<_>>()
        .join(", ");
    (list, ids.iter().map(|id| Arg::Id(*id)).collect())
}

pub async fn exec(tx: &ecom_kernel::Tx, sql: &str, args: Vec<Arg>) -> Result<u64, crate::WorkflowError> {
    use sea_orm::ConnectionTrait;
    tx.conn()
        .execute_raw(stmt(tx, sql, args))
        .await
        .map(|done| done.rows_affected())
        .map_err(crate::db_err)
}

pub async fn one(
    tx: &ecom_kernel::Tx,
    sql: &str,
    args: Vec<Arg>,
) -> Result<Option<sea_orm::QueryResult>, crate::WorkflowError> {
    use sea_orm::ConnectionTrait;
    tx.conn()
        .query_one_raw(stmt(tx, sql, args))
        .await
        .map_err(crate::db_err)
}

pub async fn all(
    tx: &ecom_kernel::Tx,
    sql: &str,
    args: Vec<Arg>,
) -> Result<Vec<sea_orm::QueryResult>, crate::WorkflowError> {
    use sea_orm::ConnectionTrait;
    tx.conn()
        .query_all_raw(stmt(tx, sql, args))
        .await
        .map_err(crate::db_err)
}

pub fn uid(tx: &ecom_kernel::Tx, row: &sea_orm::QueryResult, col: &str) -> Result<Uuid, crate::WorkflowError> {
    parse_uuid(tx.dialect(), row, col).map_err(|e| crate::WorkflowError::new("internal_error", e))
}
