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

/// Resolve an API key digest before a tenant GUC is set.
/// PostgreSQL uses the `resolve_api_key` SECURITY DEFINER function so `ecom_app`
/// never reads `api_keys` under FORCE RLS without `app.store_id`.
pub async fn resolve_api_key<C: ConnectionTrait>(
    conn: &C,
    dialect: Dialect,
    digest: &[u8],
) -> Result<Option<(Uuid, Uuid)>, DbError> {
    match dialect {
        Dialect::Postgres => {
            let row = conn
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "SELECT store_id::text AS store_id, api_key_id::text AS api_key_id \
                     FROM resolve_api_key($1::bytea)",
                    [digest.to_vec().into()],
                ))
                .await
                .map_err(|e| DbError(e.to_string()))?;
            let Some(row) = row else {
                return Ok(None);
            };
            let store_raw: String = row
                .try_get("", "store_id")
                .map_err(|e| DbError(e.to_string()))?;
            let key_raw: String = row
                .try_get("", "api_key_id")
                .map_err(|e| DbError(e.to_string()))?;
            Ok(Some((
                Uuid::parse_str(&store_raw).map_err(|e| DbError(e.to_string()))?,
                Uuid::parse_str(&key_raw).map_err(|e| DbError(e.to_string()))?,
            )))
        }
        Dialect::Sqlite => {
            let row = conn
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Sqlite,
                    "SELECT store_id, id FROM api_keys WHERE token_digest = ? AND status = 'active'",
                    [digest.to_vec().into()],
                ))
                .await
                .map_err(|e| DbError(e.to_string()))?;
            let Some(row) = row else {
                return Ok(None);
            };
            let store_raw: Vec<u8> = row
                .try_get("", "store_id")
                .map_err(|e| DbError(e.to_string()))?;
            let key_raw: Vec<u8> = row.try_get("", "id").map_err(|e| DbError(e.to_string()))?;
            Ok(Some((
                Uuid::from_slice(&store_raw).map_err(|e| DbError(e.to_string()))?,
                Uuid::from_slice(&key_raw).map_err(|e| DbError(e.to_string()))?,
            )))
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
