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
}

/// PostgreSQL-style SQL where `$1` is the store id and `$2..` are `args`.
fn statement(tx: &Tx, sql: &str, args: Vec<Arg>) -> Result<Statement> {
    let dialect = tx.dialect();
    let source = match dialect {
        Dialect::Postgres => sql.to_string(),
        Dialect::Sqlite => sql
            .replace("now()", "strftime('%Y-%m-%d %H:%M:%f', 'now')")
            .replace("::text", ""),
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
