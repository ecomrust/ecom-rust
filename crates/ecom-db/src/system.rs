use crate::dialect::Dialect;
use crate::pool::DbError;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use uuid::Uuid;

/// Store IDs where the user holds a store role. PostgreSQL uses the
/// `list_user_stores` SECURITY DEFINER function so login can run before a tenant GUC.
pub async fn list_user_stores<C: ConnectionTrait>(
    conn: &C,
    dialect: Dialect,
    user_id: Uuid,
) -> Result<Vec<Uuid>, DbError> {
    match dialect {
        Dialect::Postgres => {
            let rows = conn
                .query_all_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "SELECT store_id::text AS store_id FROM list_user_stores($1::uuid)",
                    [user_id.to_string().into()],
                ))
                .await
                .map_err(|e| DbError(e.to_string()))?;
            let mut ids = Vec::new();
            for row in rows {
                let raw: String = row
                    .try_get("", "store_id")
                    .map_err(|e| DbError(e.to_string()))?;
                ids.push(Uuid::parse_str(&raw).map_err(|e| DbError(e.to_string()))?);
            }
            Ok(ids)
        }
        Dialect::Sqlite => {
            let rows = conn
                .query_all_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Sqlite,
                    "SELECT DISTINCT store_id FROM role_assignments WHERE user_id = ?",
                    [user_id.as_bytes().to_vec().into()],
                ))
                .await
                .map_err(|e| DbError(e.to_string()))?;
            let mut ids = Vec::new();
            for row in rows {
                let raw: Vec<u8> = row
                    .try_get("", "store_id")
                    .map_err(|e| DbError(e.to_string()))?;
                ids.push(Uuid::from_slice(&raw).map_err(|e| DbError(e.to_string()))?);
            }
            Ok(ids)
        }
    }
}

pub async fn user_count<C: ConnectionTrait>(conn: &C, dialect: Dialect) -> Result<i64, DbError> {
    let backend = match dialect {
        Dialect::Postgres => DatabaseBackend::Postgres,
        Dialect::Sqlite => DatabaseBackend::Sqlite,
    };
    let sql = match dialect {
        Dialect::Postgres => "SELECT count(*)::bigint AS n FROM users WHERE deleted_at IS NULL",
        Dialect::Sqlite => "SELECT count(*) AS n FROM users WHERE deleted_at IS NULL",
    };
    let row = conn
        .query_one_raw(Statement::from_string(backend, sql.to_string()))
        .await
        .map_err(|e| DbError(e.to_string()))?
        .ok_or_else(|| DbError("user count returned no row".into()))?;
    row.try_get("", "n").map_err(|e| DbError(e.to_string()))
}
