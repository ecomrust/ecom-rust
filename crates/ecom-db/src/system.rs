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

/// Up to `limit` live store IDs after `after`, in ID order.
pub async fn list_store_ids<C: ConnectionTrait>(
    conn: &C,
    dialect: Dialect,
    after: Option<Uuid>,
    limit: i32,
) -> Result<Vec<Uuid>, DbError> {
    let statement = match dialect {
        Dialect::Postgres => Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT store_id FROM list_store_ids($1::uuid, $2::integer)",
            [after.map(|id| id.to_string()).into(), limit.into()],
        ),
        Dialect::Sqlite => Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "SELECT id AS store_id FROM stores \
             WHERE deleted_at IS NULL AND (?1 IS NULL OR id > ?1) ORDER BY id LIMIT ?2",
            [after.map(|id| id.as_bytes().to_vec()).into(), limit.into()],
        ),
    };
    conn.query_all_raw(statement)
        .await?
        .iter()
        .map(|row| Ok(row.try_get::<Uuid>("", "store_id")?))
        .collect()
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

/// The live store that owns an inbound webhook endpoint, found before a tenant is set.
pub async fn resolve_webhook_target<C: ConnectionTrait>(
    conn: &C,
    dialect: Dialect,
    endpoint: Uuid,
) -> Result<Option<Uuid>, DbError> {
    let statement = match dialect {
        Dialect::Postgres => Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT store_id FROM resolve_webhook_target($1::uuid)",
            [endpoint.to_string().into()],
        ),
        Dialect::Sqlite => Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "SELECT e.store_id FROM plugin_webhook_endpoints e JOIN stores s ON s.id = e.store_id \
             WHERE e.id = ? AND s.deleted_at IS NULL LIMIT 1",
            [endpoint.as_bytes().to_vec().into()],
        ),
    };
    match conn.query_one_raw(statement).await? {
        Some(row) => Ok(Some(row.try_get::<Uuid>("", "store_id")?)),
        None => Ok(None),
    }
}
