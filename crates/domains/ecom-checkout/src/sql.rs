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
    if let Ok(id) = row.try_get::<Option<Uuid>>("", col) {
        return Ok(id);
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
    if row.try_get::<Uuid>("", col).is_ok() || row.try_get::<String>("", col).is_ok() {
        return parse_uuid(dialect, row, col).map(Some);
    }
    Ok(None)
}

pub fn bytes(row: &sea_orm::QueryResult, col: &str) -> Result<Vec<u8>, String> {
    row.try_get("", col).map_err(|e| e.to_string())
}

/// Bind an argument in dialect order. `Id` becomes `$n::uuid` on PostgreSQL.
pub enum Arg {
    Id(Uuid),
    Int(i32),
    OptId(Option<Uuid>),
    OptText(Option<String>),
    Money(rust_decimal::Decimal),
}

impl From<Option<Uuid>> for Arg {
    fn from(v: Option<Uuid>) -> Self {
        Arg::OptId(v)
    }
}
impl From<ecom_types::Money> for Arg {
    fn from(v: ecom_types::Money) -> Self {
        Arg::Money(v.amount.normalize())
    }
}

impl From<Uuid> for Arg {
    fn from(v: Uuid) -> Self {
        Arg::Id(v)
    }
}
impl From<i32> for Arg {
    fn from(v: i32) -> Self {
        Arg::Int(v)
    }
}
impl From<Option<String>> for Arg {
    fn from(v: Option<String>) -> Self {
        Arg::OptText(v)
    }
}

/// Build a statement from PostgreSQL-style SQL where `$1` is the store id.
pub fn query(tx: &ecom_kernel::Tx, sql: &str, args: Vec<Arg>) -> sea_orm::Statement {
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
            (Dialect::Postgres, Arg::Id(_) | Arg::OptId(_)) => text.push_str(&format!("${n}::uuid")),
            (Dialect::Postgres, Arg::Money(_)) => text.push_str(&format!("CAST(${n} AS numeric)")),
            (Dialect::Postgres, _) => text.push_str(&format!("${n}")),
        }
        text.push_str(&part[digits..]);
    }
    let values: Vec<Value> = params
        .into_iter()
        .map(|arg| match arg {
            Arg::Id(id) => uuid_val(dialect, id),
            Arg::Int(n) => n.into(),
            Arg::OptId(id) => match dialect {
                Dialect::Postgres => id.map(|id| id.to_string()).into(),
                Dialect::Sqlite => id.map(|id| id.as_bytes().to_vec()).into(),
            },
            Arg::Money(v) => crate::money_bind(dialect, v).expect("bounded money"),
            Arg::OptText(v) => v.into(),
        })
        .collect();
    sea_orm::Statement::from_sql_and_values(backend(dialect), text, values)
}

pub fn flag(row: &sea_orm::QueryResult, col: &str) -> Result<bool, String> {
    row.try_get::<bool>("", col)
        .or_else(|_| row.try_get::<i32>("", col).map(|v| v != 0))
        .map_err(|e| e.to_string())
}
