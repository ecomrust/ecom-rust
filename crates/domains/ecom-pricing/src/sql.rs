macro_rules! args {
    ($($arg:expr),* $(,)?) => { vec![$($crate::sql::Arg::from($arg)),*] };
}
pub(crate) use args;

use ecom_db::dialect::{bound_money_amount, rfc3339_expr};
use ecom_db::{DbDecimal, Dialect};
use ecom_kernel::Tx;
use ecom_kernel::ports::dto::WorkflowError;
use ecom_types::{CurrencyCode, Money};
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
    Money(Option<Money>),
    Json(String),
    Flag(bool),
    /// A tax rate fraction at five decimals.
    Rate(Decimal),
    /// RFC 3339 UTC timestamp.
    Time(Option<String>),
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
    Money => v => Arg::Money(Some(v)),
    Option<Money> => v => Arg::Money(v),
    &Json => v => Arg::Json(v.to_string()),
    bool => v => Arg::Flag(v),
}

/// PostgreSQL-style SQL where `$1` is the store id and `$2..` are `args`.
fn statement(tx: &Tx, sql: &str, args: Vec<Arg>) -> Result<Statement> {
    let dialect = tx.dialect();
    let source = match dialect {
        Dialect::Postgres => sql.to_string(),
        Dialect::Sqlite => sql
            .replace("now()", "strftime('%Y-%m-%d %H:%M:%f', 'now')")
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
            (Dialect::Postgres, Arg::Money(_) | Arg::Rate(_)) => {
                text.push_str(&format!("CAST(${n} AS numeric)"))
            }
            (Dialect::Postgres, Arg::Json(_)) => text.push_str(&format!("${n}::jsonb")),
            (Dialect::Postgres, Arg::Time(_)) => text.push_str(&format!("${n}::timestamptz")),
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
            (_, Arg::Json(v)) => v.into(),
            (_, Arg::Flag(v)) => v.into(),
            (Dialect::Postgres, Arg::Rate(v)) => {
                DbDecimal::<5>::new(v).map_err(db_err)?.0.to_string().into()
            }
            (Dialect::Sqlite, Arg::Rate(v)) => DbDecimal::<5>::new(v)
                .and_then(|d| d.sqlite_integer())
                .map_err(db_err)?
                .into(),
            (Dialect::Postgres, Arg::Time(v)) => v.into(),
            (Dialect::Sqlite, Arg::Time(v)) => v
                .map(|v| v.trim_end_matches('Z').replacen('T', " ", 1))
                .into(),
            (_, Arg::Money(money)) => {
                let amount = money
                    .map(|m| bound_money_amount(m.amount, m.currency.as_str()))
                    .transpose()
                    .map_err(|e| WorkflowError::new("invalid_price", e))?
                    .map(|m| m.amount);
                match dialect {
                    Dialect::Postgres => Value::from(amount.map(|a| a.to_string())),
                    Dialect::Sqlite => Value::from(
                        amount
                            .map(|a| DbDecimal::<4>::new(a).and_then(|d| d.sqlite_integer()))
                            .transpose()
                            .map_err(|e| WorkflowError::new("invalid_price", e))?,
                    ),
                }
            }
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

pub fn id(row: &QueryResult, col: &str) -> Result<Uuid> {
    if let Ok(id) = row.try_get::<Uuid>("", col) {
        return Ok(id);
    }
    if let Ok(raw) = row.try_get::<Vec<u8>>("", col) {
        return Uuid::from_slice(&raw).map_err(db_err);
    }
    Uuid::parse_str(&get::<String>(row, col)?).map_err(db_err)
}

pub fn get<T: sea_orm::TryGetable>(row: &QueryResult, col: &str) -> Result<T> {
    row.try_get("", col).map_err(db_err)
}

pub fn count(row: &QueryResult, col: &str) -> Result<i64> {
    row.try_get::<i64>("", col)
        .or_else(|_| row.try_get::<i32>("", col).map(i64::from))
        .map_err(db_err)
}

pub fn money(
    tx: &Tx,
    row: &QueryResult,
    col: &str,
    currency: CurrencyCode,
) -> Result<Option<Money>> {
    let amount = match tx.dialect() {
        Dialect::Postgres => get::<Option<Decimal>>(row, col)?,
        Dialect::Sqlite => {
            get::<Option<i64>>(row, col)?.map(|v| DbDecimal::<4>::from_sqlite_integer(v).0)
        }
    };
    amount
        .map(|a| Money::new(a.normalize(), currency).map_err(db_err))
        .transpose()
}

/// Reads a JSON column selected as `col::text AS col`.
pub fn json(row: &QueryResult, col: &str) -> Result<Json> {
    serde_json::from_str(&get::<String>(row, col)?).map_err(db_err)
}

/// A money amount at its currency's number of decimals.
pub fn amount(money: Money) -> String {
    let mut value = money.amount.normalize();
    if value.scale() < money.currency.exponent() {
        value.rescale(money.currency.exponent());
    }
    value.to_string()
}

pub fn ts(tx: &Tx, column: &str) -> String {
    format!("{} AS {column}", rfc3339_expr(tx.dialect(), column))
}

/// A `LIKE` pattern matching `search` anywhere, escaped with `!`.
pub fn contains(search: &str) -> Result<Option<String>> {
    let search = search.trim();
    if search.chars().count() > 256 || search.contains('\0') {
        return Err(WorkflowError::invalid(
            "search",
            "is longer than 256 characters",
        ));
    }
    if search.is_empty() {
        return Ok(None);
    }
    let escaped = search
        .replace('!', "!!")
        .replace('%', "!%")
        .replace('_', "!_");
    Ok(Some(format!("%{escaped}%")))
}

/// SQLite cannot upgrade a transaction that already read, so writers take the lock first.
pub async fn begin_write(tx: &Tx) -> Result<()> {
    if tx.dialect() == Dialect::Sqlite {
        exec(
            tx,
            "UPDATE prices SET updated_at = updated_at WHERE store_id = $1 AND 0",
            vec![],
        )
        .await?;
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
        Self {
            sql: sql.into(),
            args: Vec::new(),
        }
    }

    pub fn bind(&mut self, arg: impl Into<Arg>) -> String {
        self.args.push(arg.into());
        format!("${}", self.args.len() + 1)
    }

    pub fn ids(&mut self, ids: &[Uuid]) -> String {
        ids.iter()
            .map(|id| self.bind(*id))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Paging {
    pub cursor: Option<Uuid>,
    pub limit: i32,
}

pub struct Page<T> {
    pub data: Vec<T>,
    pub next_cursor: Option<Uuid>,
}

/// Finish a filtered query with keyset paging on `id`, newest first.
pub async fn page<T>(
    tx: &Tx,
    mut q: Query,
    paging: Paging,
    read: impl Fn(&QueryResult) -> Result<(Uuid, T)>,
) -> Result<Page<T>> {
    if let Some(cursor) = paging.cursor {
        let n = q.bind(cursor);
        q.sql.push_str(&format!(" AND id < {n}"));
    }
    let n = q.bind(paging.limit + 1);
    q.sql.push_str(&format!(" ORDER BY id DESC LIMIT {n}"));
    let rows = all(tx, &q.sql, q.args).await?;
    let mut items = rows.iter().map(read).collect::<Result<Vec<_>>>()?;
    let limit = paging.limit as usize;
    let next_cursor = (items.len() > limit).then(|| items[limit - 1].0);
    items.truncate(limit);
    Ok(Page {
        data: items.into_iter().map(|(_, item)| item).collect(),
        next_cursor,
    })
}

pub fn flag(row: &QueryResult, col: &str) -> Result<bool> {
    row.try_get::<bool>("", col)
        .or_else(|_| row.try_get::<i32>("", col).map(|v| v != 0))
        .map_err(db_err)
}

pub fn rate(tx: &Tx, row: &QueryResult, col: &str) -> Result<Decimal> {
    match tx.dialect() {
        Dialect::Postgres => get(row, col),
        Dialect::Sqlite => Ok(DbDecimal::<5>::from_sqlite_integer(get(row, col)?).0),
    }
}

pub fn rate_text(rate: Decimal) -> String {
    rate.normalize().to_string()
}

pub fn for_share(tx: &Tx) -> &'static str {
    match tx.dialect() {
        Dialect::Postgres => " FOR SHARE",
        Dialect::Sqlite => "",
    }
}

/// Insert many rows of `table` in batches. `store_id`, `created_at`, and `updated_at` are added.
pub async fn insert_all(tx: &Tx, table: &str, columns: &str, rows: Vec<Vec<Arg>>) -> Result<()> {
    let mut rows = rows.into_iter().peekable();
    while rows.peek().is_some() {
        let mut q = Query::new(format!(
            "INSERT INTO {table} (store_id, created_at, updated_at, {columns}) VALUES "
        ));
        let values: Vec<String> = rows
            .by_ref()
            .take(100)
            .map(|row| {
                let binds: Vec<String> = row.into_iter().map(|arg| q.bind(arg)).collect();
                format!("($1, now(), now(), {})", binds.join(", "))
            })
            .collect();
        q.sql.push_str(&values.join(", "));
        exec(tx, &q.sql, q.args).await?;
    }
    Ok(())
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
    get::<Option<String>>(row, col)?
        .map(|raw| Uuid::parse_str(&raw).map_err(db_err))
        .transpose()
}
