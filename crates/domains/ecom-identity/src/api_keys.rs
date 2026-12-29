use crate::setup::IdentityError;
use crate::sql::{backend, uuid_val};
use crate::tokens::AuthKeys;
use ecom_db::Dialect;
use ecom_kernel::permissions::catalog_contains;
use ecom_kernel::{Db, TenantContext};
use sea_orm::{ConnectionTrait, Statement};
use uuid::Uuid;

#[derive(Debug)]
pub struct CreatedApiKey {
    pub id: Uuid,
    pub plaintext_token: String,
}

/// Create a store secret key. The plaintext is returned once and is not stored.
pub async fn create(
    db: &Db,
    keys: &AuthKeys,
    store_id: Uuid,
    name: &str,
    scopes: &[String],
) -> Result<CreatedApiKey, IdentityError> {
    if name.trim().is_empty() {
        return Err(IdentityError::new("validation_error", "name is required"));
    }
    if scopes.is_empty() {
        return Err(IdentityError::new(
            "validation_error",
            "secret keys require at least one scope",
        ));
    }
    for scope in scopes {
        if !catalog_contains(scope) {
            return Err(IdentityError::new(
                "validation_error",
                format!("unknown scope {scope}"),
            ));
        }
    }

    let plaintext = AuthKeys::random_token("sk_");
    let digest = keys.digest(&plaintext);
    let prefix: String = plaintext.chars().take(12).collect();
    let scopes_json = serde_json::to_string(scopes)
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    let id = Uuid::now_v7();
    let ctx = TenantContext::new(store_id, "system:api_keys");
    let tx = db
        .begin(&ctx)
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO api_keys (id, store_id, name, kind, token_digest, token_prefix, public_token, scopes, channel_id, server_side, status, created_by_type, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3, 'secret', $4, $5, NULL, $6::jsonb, NULL, false, 'active', 'system', now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO api_keys (id, store_id, name, kind, token_digest, token_prefix, public_token, scopes, channel_id, server_side, status, created_by_type, created_at, updated_at) \
             VALUES (?, ?, ?, 'secret', ?, ?, NULL, ?, NULL, 0, 'active', 'system', datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), store_id),
                name.to_string().into(),
                digest.into(),
                prefix.into(),
                scopes_json.into(),
            ],
        ))
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    tx.commit()
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    Ok(CreatedApiKey {
        id,
        plaintext_token: plaintext,
    })
}

/// Whether the publishable key is held by a storefront server.
pub async fn is_server_side(tx: &ecom_kernel::Tx, id: Uuid) -> Result<bool, IdentityError> {
    let internal = |e: sea_orm::DbErr| IdentityError::new("internal_error", e.to_string());
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT CASE WHEN server_side THEN 1 ELSE 0 END AS server_side FROM api_keys \
             WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        Dialect::Sqlite => {
            "SELECT server_side FROM api_keys WHERE store_id = ? AND id = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [uuid_val(tx.dialect(), tx.store_id()), uuid_val(tx.dialect(), id)],
        ))
        .await
        .map_err(internal)?
        .ok_or_else(|| IdentityError::new("internal_error", "api key was not found"))?;
    let flag: i32 = row.try_get("", "server_side").map_err(internal)?;
    Ok(flag != 0)
}
