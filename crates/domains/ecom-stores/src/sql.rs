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

pub enum Arg {
    Id(Option<Uuid>),
    Text(Option<String>),
    Int(Option<i32>),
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
    i32 => v => Arg::Int(Some(v)),
    Option<i32> => v => Arg::Int(v),
}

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
            (Dialect::Sqlite, _) => text.push_str(&format!("?{n}")),
            (Dialect::Postgres, Arg::Id(_)) => text.push_str(&format!("${n}::uuid")),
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

pub fn int(row: &QueryResult, col: &str) -> Res<i32> {
    row.try_get::<i32>("", col)
        .or_else(|_| row.try_get::<i64>("", col).map(|n| n as i32))
        .map_err(internal)
}

pub fn opt_int(row: &QueryResult, col: &str) -> Res<Option<i32>> {
    if let Ok(value) = row.try_get::<Option<i32>>("", col) {
        return Ok(value);
    }
    if let Ok(value) = row.try_get::<Option<i64>>("", col) {
        return Ok(value.map(|n| n as i32));
    }
    Ok(None)
}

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
