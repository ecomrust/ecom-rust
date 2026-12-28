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
