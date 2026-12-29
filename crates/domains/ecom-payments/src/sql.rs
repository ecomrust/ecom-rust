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

macro_rules! args {
    ($($arg:expr),* $(,)?) => { vec![$($crate::sql::Arg::from($arg)),*] };
}
pub(crate) use args;

use ecom_kernel::Tx;
use ecom_kernel::ports::dto::WorkflowError;
use ecom_types::{CurrencyCode, Money};
use rust_decimal::Decimal;
use sea_orm::{ConnectionTrait, QueryResult, Statement};

pub type Res<T> = std::result::Result<T, WorkflowError>;

/// A bind whose type is the same whether or not a value is present.
pub enum Arg {
    Id(Option<Uuid>),
    Text(Option<String>),
    Int(Option<i32>),
    Flag(bool),
    Money(Money),
    Json(String),
    Bytes(Vec<u8>),
    /// Unix milliseconds.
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
    Option<String> => v => Arg::Text(v),
    &Option<String> => v => Arg::Text(v.clone()),
    Option<i32> => v => Arg::Int(v),
    bool => v => Arg::Flag(v),
    Money => v => Arg::Money(v),
    &serde_json::Value => v => Arg::Json(v.to_string()),
    Vec<u8> => v => Arg::Bytes(v),
    Option<i64> => v => Arg::Time(v),
}

/// PostgreSQL-style SQL where `$1` is the store id and `$2..` are `args`.
fn statement(tx: &Tx, sql: &str, args: Vec<Arg>) -> Res<Statement> {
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
            (Dialect::Sqlite, Arg::Time(_)) => text.push_str(&format!("datetime(?{n} / 1000, 'unixepoch')")),
            (Dialect::Sqlite, _) => text.push_str(&format!("?{n}")),
            (Dialect::Postgres, Arg::Time(_)) => text.push_str(&format!("to_timestamp(${n}::bigint / 1000.0)")),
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
            (Dialect::Postgres, Arg::Flag(v)) => v.into(),
            (Dialect::Sqlite, Arg::Flag(v)) => i32::from(v).into(),
            (_, Arg::Json(v)) => v.into(),
            (_, Arg::Bytes(v)) => v.into(),
            (_, Arg::Time(v)) => v.into(),
            (_, Arg::Money(m)) => crate::money_bind(dialect, m.amount.normalize())?,
        });
    }
    Ok(Statement::from_sql_and_values(backend(dialect), text, values))
}

pub async fn all(tx: &Tx, sql: &str, args: Vec<Arg>) -> Res<Vec<QueryResult>> {
    tx.conn().query_all_raw(statement(tx, sql, args)?).await.map_err(crate::db_err)
}

pub async fn one(tx: &Tx, sql: &str, args: Vec<Arg>) -> Res<Option<QueryResult>> {
    tx.conn().query_one_raw(statement(tx, sql, args)?).await.map_err(crate::db_err)
}

pub async fn exec(tx: &Tx, sql: &str, args: Vec<Arg>) -> Res<u64> {
    Ok(tx
        .conn()
        .execute_raw(statement(tx, sql, args)?)
        .await
        .map_err(crate::db_err)?
        .rows_affected())
}

pub fn get<T: sea_orm::TryGetable>(row: &QueryResult, col: &str) -> Res<T> {
    row.try_get("", col).map_err(crate::db_err)
}

pub fn id(tx: &Tx, row: &QueryResult, col: &str) -> Res<Uuid> {
    parse_uuid(tx.dialect(), row, col).map_err(crate::parse_err)
}

pub fn opt_id(tx: &Tx, row: &QueryResult, col: &str) -> Res<Option<Uuid>> {
    match tx.dialect() {
        Dialect::Postgres => get(row, col),
        Dialect::Sqlite => get::<Option<Vec<u8>>>(row, col)?
            .map(|raw| Uuid::from_slice(&raw).map_err(|e| crate::parse_err(e.to_string())))
            .transpose(),
    }
}

pub fn flag(row: &QueryResult, col: &str) -> Res<bool> {
    row.try_get::<bool>("", col)
        .or_else(|_| row.try_get::<i32>("", col).map(|v| v != 0))
        .map_err(crate::db_err)
}

pub fn currency(row: &QueryResult) -> Res<CurrencyCode> {
    CurrencyCode::parse(get::<String>(row, "currency")?.trim()).map_err(|e| crate::parse_err(e.to_string()))
}

pub fn money(tx: &Tx, row: &QueryResult, col: &str, currency: CurrencyCode) -> Res<Money> {
    let amount = match tx.dialect() {
        Dialect::Postgres => get::<Decimal>(row, col)?,
        Dialect::Sqlite => ecom_db::DbDecimal::<4>::from_sqlite_integer(get::<i64>(row, col)?).0,
    };
    Money::new(amount.normalize(), currency).map_err(|e| crate::parse_err(e.to_string()))
}

/// A money amount at its currency's number of decimals.
pub fn amount(money: Money) -> String {
    let mut value = money.amount.normalize();
    if value.scale() < money.currency.exponent() {
        value.rescale(money.currency.exponent());
    }
    value.to_string()
}

/// Reads a JSON column selected as `col::text AS col`.
pub fn json(row: &QueryResult, col: &str) -> Res<serde_json::Value> {
    serde_json::from_str(&get::<String>(row, col)?).map_err(|e| crate::parse_err(e.to_string()))
}
