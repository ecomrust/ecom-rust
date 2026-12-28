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
