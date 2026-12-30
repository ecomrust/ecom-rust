use crate::error::ApiError;
use crate::middleware::RequestAuth;
use crate::routing::{RouteSpec, Surface};
use crate::state::AppState;
use aes_gcm_siv::aead::{Aead, KeyInit};
use aes_gcm_siv::{Aes256GcmSiv, Nonce};
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use ecom_kernel::TenantContext;
use rand::RngCore;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct IdempotencyClaim {
    pub id: Uuid,
    pub store_id: Uuid,
}

pub enum ClaimOutcome {
    Proceed(IdempotencyClaim),
    Replay(Response),
}

pub fn key_is_valid(key: &str) -> bool {
    let bytes = key.as_bytes();
    !bytes.is_empty() && bytes.len() <= 255 && bytes.iter().all(|b| (0x21..=0x7e).contains(b))
}

pub fn fingerprint(method: &Method, path: &str, query: &str, body: &[u8]) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(method.as_str().as_bytes());
    hasher.update(b"\n");
    hasher.update(path.as_bytes());
    hasher.update(b"\n");
    hasher.update(query.as_bytes());
    hasher.update(b"\n");
    hasher.update(body);
    hasher.finalize().to_vec()
}

pub fn caller_identity(
    spec: &RouteSpec,
    auth: &RequestAuth,
    headers: &HeaderMap,
) -> Result<String, ApiError> {
    if spec.surface == Surface::Store {
        if let Some(customer_id) = auth.customer_id {
            return Ok(format!("customer:{customer_id}"));
        }
        if let Some(token) = cart_token(headers) {
            return Ok(format!("guest:{}", hex_sha256(token.as_bytes())));
        }
        if spec.method == "POST" && spec.path == "/carts" {
            let key_id = auth.api_key_id.ok_or_else(ApiError::invalid_api_key)?;
            return Ok(format!("api_key:{key_id}"));
        }
        return Err(ApiError::idempotency_unsupported());
    }
    if let Some(user_id) = auth.user_id {
        return Ok(format!("user:{user_id}"));
    }
    let key_id = auth
        .api_key_id
        .ok_or_else(ApiError::authentication_required)?;
    Ok(format!("api_key:{key_id}"))
}

pub fn cart_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-ecom-cart-token")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(ToOwned::to_owned)
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn caller_hash(identity: &str) -> Vec<u8> {
    Sha256::digest(identity.as_bytes()).to_vec()
}

/// The stored response of a finished request under `key`, without checking its fingerprint.
pub async fn finished(
    state: &AppState,
    spec: &RouteSpec,
    auth: &RequestAuth,
    key: &str,
    identity: &str,
) -> Result<Option<Response>, ApiError> {
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, identity.to_string());
    let surface = match spec.surface {
        Surface::Store => "store",
        Surface::Admin => "admin",
    };
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    let row = load_row(&tx, surface, &caller_hash(identity), key).await?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    match row {
        Some(row) if row.status == "completed" && !row.expired => replay_response(&state.settings.secret_keys, &row).map(Some),
        _ => Ok(None),
    }
}

pub async fn claim(
    state: &AppState,
    spec: &RouteSpec,
    auth: &RequestAuth,
    key: &str,
    fingerprint: &[u8],
    identity: &str,
) -> Result<ClaimOutcome, ApiError> {
    let store_id = auth
        .store_id
        .ok_or_else(ApiError::authentication_required)?;
    let actor = identity.to_string();
    let ctx = TenantContext::new(store_id, actor);
    let surface = match spec.surface {
        Surface::Store => "store",
        Surface::Admin => "admin",
    };
    let hash = caller_hash(identity);
    for _ in 0..3 {
        let tx = state
            .db
            .begin(&ctx)
            .await
            .map_err(|_| ApiError::internal())?;
        if let Some(row) = load_row(&tx, surface, &hash, key).await? {
            let outcome = decide(&state.settings.secret_keys, &tx, &row, fingerprint).await?;
            match outcome {
                Decision::Retry => {
                    tx.commit().await.map_err(|_| ApiError::internal())?;
                    continue;
                }
                Decision::Replay(response) => {
                    tx.commit().await.map_err(|_| ApiError::internal())?;
                    return Ok(ClaimOutcome::Replay(response));
                }
                Decision::Taken(id) => {
                    tx.commit().await.map_err(|_| ApiError::internal())?;
                    return Ok(ClaimOutcome::Proceed(IdempotencyClaim { id, store_id }));
                }
                Decision::Error(err) => {
                    tx.rollback().await.map_err(|_| ApiError::internal())?;
                    return Err(err);
                }
            }
        }
        let id = Uuid::now_v7();
        let inserted = insert_claim(&tx, id, surface, &hash, key, fingerprint).await?;
        tx.commit().await.map_err(|_| ApiError::internal())?;
        if inserted {
            return Ok(ClaimOutcome::Proceed(IdempotencyClaim { id, store_id }));
        }
    }
    Err(ApiError::idempotency_in_progress())
}

enum Decision {
    Retry,
    Replay(Response),
    Taken(Uuid),
    Error(ApiError),
}

struct StoredRow {
    id: Uuid,
    fingerprint: Vec<u8>,
    status: String,
    lease_live: bool,
    expired: bool,
    response_status: Option<i16>,
    response_headers: Option<String>,
    response_body: Option<Vec<u8>>,
}

async fn decide(
    keys: &[[u8; 32]],
    tx: &ecom_kernel::Tx,
    row: &StoredRow,
    fingerprint: &[u8],
) -> Result<Decision, ApiError> {
    if row.expired {
        delete_row(tx, row.id).await?;
        return Ok(Decision::Retry);
    }
    if row.fingerprint != fingerprint {
        return Ok(Decision::Error(ApiError::idempotency_reused()));
    }
    if row.status == "completed" {
        return Ok(Decision::Replay(replay_response(keys, row)?));
    }
    if row.status == "in_progress" && row.lease_live {
        return Ok(Decision::Error(ApiError::idempotency_in_progress()));
    }
    if row.status == "in_progress" && !row.lease_live {
        if take_lease(tx, row.id).await? {
            return Ok(Decision::Taken(row.id));
        }
        return Ok(Decision::Error(ApiError::idempotency_in_progress()));
    }
    if row.status == "committed" && !row.lease_live {
        return Ok(Decision::Error(ApiError::idempotency_unknown()));
    }
    Ok(Decision::Error(ApiError::idempotency_in_progress()))
}

fn replay_response(keys: &[[u8; 32]], row: &StoredRow) -> Result<Response, ApiError> {
    let status = row
        .response_status
        .and_then(|code| StatusCode::from_u16(code as u16).ok())
        .unwrap_or(StatusCode::OK);
    let body = match &row.response_body {
        Some(cipher) => decrypt(keys, cipher)?,
        None => Vec::new(),
    };
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    if let Some(raw) = &row.response_headers {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) {
            if let Some(content_type) = value.get("content-type").and_then(|v| v.as_str()) {
                if let Ok(header) = HeaderValue::from_str(content_type) {
                    response
                        .headers_mut()
                        .insert(axum::http::header::CONTENT_TYPE, header);
                }
            }
        }
    }
    response
        .headers_mut()
        .insert("idempotent-replayed", HeaderValue::from_static("true"));
    Ok(response)
}

pub async fn finish(
    state: &AppState,
    claim: &IdempotencyClaim,
    status: StatusCode,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(), ApiError> {
    let ctx = TenantContext::new(claim.store_id, "idempotency");
    let tx = state
        .db
        .begin(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let retryable = status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS;
    if retryable {
        let row = load_by_id(&tx, claim.id).await?;
        if row.as_ref().is_some_and(|row| row.status == "in_progress") {
            delete_row(&tx, claim.id).await?;
            tx.commit().await.map_err(|_| ApiError::internal())?;
            return Ok(());
        }
    }
    if body.len() > 1024 * 1024 {
        tx.commit().await.map_err(|_| ApiError::internal())?;
        return Ok(());
    }
    let cipher = encrypt(&state.settings.secret_keys, body)?;
    let content_type = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/json");
    let header_json = serde_json::json!({ "content-type": content_type }).to_string();
    store_response(&tx, claim.id, status.as_u16(), &header_json, &cipher).await?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(())
}

pub async fn mark_committed(tx: &ecom_kernel::Tx, claim_id: Uuid) -> Result<(), ApiError> {
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "UPDATE idempotency_keys SET status = 'committed', updated_at = now() \
             WHERE store_id = $1::uuid AND id = $2::uuid AND status = 'in_progress'"
        }
        ecom_db::Dialect::Sqlite => {
            "UPDATE idempotency_keys SET status = 'committed', updated_at = datetime('now') \
             WHERE store_id = ? AND id = ? AND status = 'in_progress'"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), claim_id),
            ],
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    Ok(())
}

/// Hand a committed claim back so a retryable failure drops it and the same key can run again.
/// Only for work that is safe to repeat.
pub async fn release(state: &AppState, claim: &IdempotencyClaim) -> Result<(), ApiError> {
    let ctx = TenantContext::new(claim.store_id, "idempotency");
    let tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "UPDATE idempotency_keys SET status = 'in_progress', updated_at = now() \
             WHERE store_id = $1::uuid AND id = $2::uuid AND status = 'committed'"
        }
        ecom_db::Dialect::Sqlite => {
            "UPDATE idempotency_keys SET status = 'in_progress', updated_at = datetime('now') \
             WHERE store_id = ? AND id = ? AND status = 'committed'"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [uuid_val(tx.dialect(), tx.store_id()), uuid_val(tx.dialect(), claim.id)],
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    tx.commit().await.map_err(|_| ApiError::internal())
}

async fn load_row(
    tx: &ecom_kernel::Tx,
    surface: &str,
    hash: &[u8],
    key: &str,
) -> Result<Option<StoredRow>, ApiError> {
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT id, fingerprint, status, response_status, response_headers::text AS response_headers, response_body, \
                    (lease_expires_at > now()) AS lease_live, (expires_at <= now()) AS expired \
             FROM idempotency_keys \
             WHERE store_id = $1::uuid AND surface = $2 AND caller_hash = $3 AND key = $4"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT id, fingerprint, status, response_status, response_headers, response_body, \
                    CASE WHEN lease_expires_at > datetime('now') THEN 1 ELSE 0 END AS lease_live, \
                    CASE WHEN expires_at <= datetime('now') THEN 1 ELSE 0 END AS expired \
             FROM idempotency_keys \
             WHERE store_id = ? AND surface = ? AND caller_hash = ? AND key = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                surface.into(),
                hash.to_vec().into(),
                key.to_string().into(),
            ],
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    row.map(|row| stored_from_row(tx.dialect(), &row))
        .transpose()
}

async fn load_by_id(tx: &ecom_kernel::Tx, id: Uuid) -> Result<Option<StoredRow>, ApiError> {
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT id, fingerprint, status, response_status, response_headers::text AS response_headers, response_body, \
                    (lease_expires_at > now()) AS lease_live, (expires_at <= now()) AS expired \
             FROM idempotency_keys WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT id, fingerprint, status, response_status, response_headers, response_body, \
                    CASE WHEN lease_expires_at > datetime('now') THEN 1 ELSE 0 END AS lease_live, \
                    CASE WHEN expires_at <= datetime('now') THEN 1 ELSE 0 END AS expired \
             FROM idempotency_keys WHERE store_id = ? AND id = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), id),
            ],
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    row.map(|row| stored_from_row(tx.dialect(), &row))
        .transpose()
}

fn stored_from_row(
    dialect: ecom_db::Dialect,
    row: &sea_orm::QueryResult,
) -> Result<StoredRow, ApiError> {
    Ok(StoredRow {
        id: uuid_req(row, "id")?,
        fingerprint: row
            .try_get("", "fingerprint")
            .map_err(|_| ApiError::internal())?,
        status: row
            .try_get("", "status")
            .map_err(|_| ApiError::internal())?,
        lease_live: flag(row, "lease_live")?,
        expired: flag(row, "expired")?,
        response_status: row.try_get("", "response_status").ok(),
        response_headers: row.try_get("", "response_headers").ok(),
        response_body: row.try_get("", "response_body").ok(),
    })
    .map(|row| {
        let _ = dialect;
        row
    })
}

async fn insert_claim(
    tx: &ecom_kernel::Tx,
    id: Uuid,
    surface: &str,
    hash: &[u8],
    key: &str,
    fingerprint: &[u8],
) -> Result<bool, ApiError> {
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO idempotency_keys \
             (id, store_id, surface, caller_hash, key, fingerprint, status, lease_expires_at, expires_at, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3, $4, $5, $6, 'in_progress', now() + interval '60 seconds', now() + interval '24 hours', now(), now()) \
             ON CONFLICT (store_id, surface, caller_hash, key) DO NOTHING"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO idempotency_keys \
             (id, store_id, surface, caller_hash, key, fingerprint, status, lease_expires_at, expires_at, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, 'in_progress', datetime('now', '+60 seconds'), datetime('now', '+24 hours'), datetime('now'), datetime('now')) \
             ON CONFLICT (store_id, surface, caller_hash, key) DO NOTHING"
        }
    };
    let result = tx
        .conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), tx.store_id()),
                surface.into(),
                hash.to_vec().into(),
                key.to_string().into(),
                fingerprint.to_vec().into(),
            ],
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    Ok(result.rows_affected() == 1)
}

async fn delete_row(tx: &ecom_kernel::Tx, id: Uuid) -> Result<(), ApiError> {
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "DELETE FROM idempotency_keys WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        ecom_db::Dialect::Sqlite => "DELETE FROM idempotency_keys WHERE store_id = ? AND id = ?",
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), id),
            ],
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    Ok(())
}

async fn take_lease(tx: &ecom_kernel::Tx, id: Uuid) -> Result<bool, ApiError> {
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "UPDATE idempotency_keys SET lease_expires_at = now() + interval '60 seconds', updated_at = now() \
             WHERE store_id = $1::uuid AND id = $2::uuid AND status = 'in_progress' AND lease_expires_at <= now()"
        }
        ecom_db::Dialect::Sqlite => {
            "UPDATE idempotency_keys SET lease_expires_at = datetime('now', '+60 seconds'), updated_at = datetime('now') \
             WHERE store_id = ? AND id = ? AND status = 'in_progress' AND lease_expires_at <= datetime('now')"
        }
    };
    let result = tx
        .conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), id),
            ],
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    Ok(result.rows_affected() == 1)
}

async fn store_response(
    tx: &ecom_kernel::Tx,
    id: Uuid,
    status: u16,
    headers: &str,
    body: &[u8],
) -> Result<(), ApiError> {
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "UPDATE idempotency_keys SET status = 'completed', response_status = $3, response_headers = $4::jsonb, \
             response_body = $5, updated_at = now() \
             WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "UPDATE idempotency_keys SET status = 'completed', response_status = ?, response_headers = ?, \
             response_body = ?, updated_at = datetime('now') \
             WHERE store_id = ? AND id = ?"
        }
    };
    let values = match tx.dialect() {
        ecom_db::Dialect::Postgres => vec![
            uuid_val(tx.dialect(), tx.store_id()),
            uuid_val(tx.dialect(), id),
            (status as i16).into(),
            headers.to_string().into(),
            body.to_vec().into(),
        ],
        ecom_db::Dialect::Sqlite => vec![
            (status as i16).into(),
            headers.to_string().into(),
            body.to_vec().into(),
            uuid_val(tx.dialect(), tx.store_id()),
            uuid_val(tx.dialect(), id),
        ],
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            values,
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    Ok(())
}

fn encrypt(keys: &[[u8; 32]], plain: &[u8]) -> Result<Vec<u8>, ApiError> {
    let key = keys.first().ok_or_else(ApiError::internal)?;
    let cipher = Aes256GcmSiv::new_from_slice(key).map_err(|_| ApiError::internal())?;
    let mut nonce = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let mut out = nonce.to_vec();
    let sealed = cipher
        .encrypt(
            &Nonce::try_from(&nonce[..]).map_err(|_| ApiError::internal())?,
            plain,
        )
        .map_err(|_| ApiError::internal())?;
    out.extend(sealed);
    Ok(out)
}

fn decrypt(keys: &[[u8; 32]], blob: &[u8]) -> Result<Vec<u8>, ApiError> {
    if blob.len() < 12 {
        return Err(ApiError::internal());
    }
    let nonce = Nonce::try_from(&blob[..12]).map_err(|_| ApiError::internal())?;
    keys.iter()
        .find_map(|key| {
            Aes256GcmSiv::new_from_slice(key)
                .ok()?
                .decrypt(&nonce, &blob[12..])
                .ok()
        })
        .ok_or_else(ApiError::internal)
}

fn backend(dialect: ecom_db::Dialect) -> DatabaseBackend {
    match dialect {
        ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
    }
}

fn uuid_val(dialect: ecom_db::Dialect, id: Uuid) -> sea_orm::Value {
    match dialect {
        ecom_db::Dialect::Postgres => id.to_string().into(),
        ecom_db::Dialect::Sqlite => id.as_bytes().to_vec().into(),
    }
}

fn uuid_req(row: &sea_orm::QueryResult, col: &str) -> Result<Uuid, ApiError> {
    if let Ok(id) = row.try_get::<Uuid>("", col) {
        return Ok(id);
    }
    if let Ok(raw) = row.try_get::<String>("", col) {
        return Uuid::parse_str(&raw).map_err(|_| ApiError::internal());
    }
    if let Ok(bytes) = row.try_get::<Vec<u8>>("", col) {
        return Uuid::from_slice(&bytes).map_err(|_| ApiError::internal());
    }
    Err(ApiError::internal())
}

fn flag(row: &sea_orm::QueryResult, col: &str) -> Result<bool, ApiError> {
    if let Ok(value) = row.try_get::<bool>("", col) {
        return Ok(value);
    }
    if let Ok(value) = row.try_get::<i32>("", col) {
        return Ok(value != 0);
    }
    if let Ok(value) = row.try_get::<i64>("", col) {
        return Ok(value != 0);
    }
    Err(ApiError::internal())
}
