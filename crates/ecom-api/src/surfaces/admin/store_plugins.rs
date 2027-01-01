use crate::error::ApiError;
use crate::middleware::RequestAuth;
use crate::state::AppState;
use axum::Json;
use axum::extract::{Path, State};
use axum::response::IntoResponse;
use sea_orm::ConnectionTrait;
use serde_json::Value;

fn tenant(req: &axum::extract::Request) -> Result<ecom_kernel::TenantContext, ApiError> {
    super::admin_tenant(req)
}

fn map_plugin(err: ecom_kernel::PluginInvokeError) -> ApiError {
    match err.code {
        "plugin_not_installed" => ApiError::new(
            axum::http::StatusCode::NOT_FOUND,
            "plugin_not_installed",
            "This plugin is not installed",
        ),
        "plugin_not_active" => ApiError::new(
            axum::http::StatusCode::CONFLICT,
            "plugin_not_active",
            "This plugin version is not active yet",
        ),
        "invalid_package" => ApiError::new(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_config",
            "These plugin settings are not valid",
        ),
        "access_denied" | "capability_denied" => ApiError::access_denied(),
        "conflict" => ApiError::new(
            axum::http::StatusCode::CONFLICT,
            "conflict",
            "Someone else changed these settings",
        ),
        "plugin_unavailable" => ApiError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "plugin_unavailable",
            "Plugin is unavailable",
        ),
        _ => ApiError::new(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_config",
            "These plugin settings are not valid",
        ),
    }
}

fn claim_id(req: &axum::extract::Request) -> Option<uuid::Uuid> {
    req.extensions()
        .get::<crate::idempotency::IdempotencyClaim>()
        .map(|claim| claim.id)
}

async fn mark_claim(
    state: &AppState,
    ctx: &ecom_kernel::TenantContext,
    claim: Option<uuid::Uuid>,
) -> Result<(), ApiError> {
    let tx = state
        .db
        .begin(ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    if let Some(id) = claim {
        crate::idempotency::mark_committed(&tx, id).await?;
    }
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(())
}

#[utoipa::path(get, path = "/api/v1/admin/store_plugins", responses((status = 200, description = "Installed store plugins")), tag = "admin")]
pub async fn store_plugins_index(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<Json<Value>, ApiError> {
    let ctx = tenant(&req)?;
    state
        .kernel
        .plugins
        .list_store_plugins(&ctx)
        .await
        .map(Json)
        .map_err(map_plugin)
}

#[utoipa::path(get, path = "/api/v1/admin/store_plugins/{plugin}", responses((status = 200, description = "Store plugin")), tag = "admin")]
pub async fn store_plugins_show(
    State(state): State<AppState>,
    Path(plugin): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<Value>, ApiError> {
    let ctx = tenant(&req)?;
    state
        .kernel
        .plugins
        .store_plugin_detail(&ctx, &plugin)
        .await
        .map(Json)
        .map_err(map_plugin)
}

#[utoipa::path(post, path = "/api/v1/admin/store_plugins/{plugin}/capabilities", responses((status = 200, description = "Capability decisions recorded")), tag = "admin")]
pub async fn store_plugins_capabilities(
    State(state): State<AppState>,
    Path(plugin): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<Value>, ApiError> {
    let ctx = tenant(&req)?;
    let claim = claim_id(&req);
    let body = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| ApiError::request_too_large())?;
    let parsed: Value = serde_json::from_slice(&body).map_err(|_| ApiError::validation())?;
    let decisions = parsed
        .get("decisions")
        .cloned()
        .ok_or_else(ApiError::validation)?;
    state
        .kernel
        .plugins
        .decide_plugin_capabilities(&plugin, decisions, "admin")
        .await
        .map_err(map_plugin)?;
    mark_claim(&state, &ctx, claim).await?;
    state
        .kernel
        .plugins
        .store_plugin_detail(&ctx, &plugin)
        .await
        .map(Json)
        .map_err(map_plugin)
}

#[utoipa::path(post, path = "/api/v1/admin/store_plugins/{plugin}/enable", responses((status = 200, description = "Store plugin enabled")), tag = "admin")]
pub async fn store_plugins_enable(
    State(state): State<AppState>,
    Path(plugin): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<Value>, ApiError> {
    let ctx = tenant(&req)?;
    let claim = claim_id(&req);
    let body = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| ApiError::request_too_large())?;
    let parsed: Value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap_or(Value::Null)
    };
    let config = parsed.get("config").cloned();
    let secrets = parsed.get("secrets").cloned();
    state
        .kernel
        .plugins
        .enable_store_plugin(&ctx, &plugin, config)
        .await
        .map_err(map_plugin)?;
    if let Some(secrets) = secrets {
        store_secrets(&state, &ctx, &plugin, &secrets).await?;
    }
    mark_claim(&state, &ctx, claim).await?;
    state
        .kernel
        .plugins
        .store_plugin_detail(&ctx, &plugin)
        .await
        .map(Json)
        .map_err(map_plugin)
}

#[utoipa::path(post, path = "/api/v1/admin/store_plugins/{plugin}/disable", responses((status = 200, description = "Store plugin disabled")), tag = "admin")]
pub async fn store_plugins_disable(
    State(state): State<AppState>,
    Path(plugin): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<Value>, ApiError> {
    let ctx = tenant(&req)?;
    let claim = claim_id(&req);
    let detail = state
        .kernel
        .plugins
        .disable_store_plugin(&ctx, &plugin)
        .await
        .map_err(map_plugin)?;
    mark_claim(&state, &ctx, claim).await?;
    Ok(Json(detail))
}

#[utoipa::path(patch, path = "/api/v1/admin/store_plugins/{plugin}/config", responses((status = 200, description = "Store plugin settings")), tag = "admin")]
pub async fn store_plugins_config(
    State(state): State<AppState>,
    Path(plugin): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<Value>, ApiError> {
    let ctx = tenant(&req)?;
    let claim = claim_id(&req);
    let body = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| ApiError::request_too_large())?;
    let parsed: Value = serde_json::from_slice(&body).map_err(|_| ApiError::validation())?;
    let config = parsed.get("config").cloned().unwrap_or(json_object());
    let revision = parsed.get("revision").and_then(Value::as_i64);
    let secrets = parsed.get("secrets").cloned();
    state
        .kernel
        .plugins
        .configure_store_plugin(&ctx, &plugin, config, revision)
        .await
        .map_err(map_plugin)?;
    if let Some(secrets) = secrets {
        store_secrets(&state, &ctx, &plugin, &secrets).await?;
    }
    mark_claim(&state, &ctx, claim).await?;
    state
        .kernel
        .plugins
        .store_plugin_detail(&ctx, &plugin)
        .await
        .map(Json)
        .map_err(map_plugin)
}

#[utoipa::path(get, path = "/api/v1/admin/plugin_ui", responses((status = 200, description = "Plugin UI for the caller")), tag = "admin")]
pub async fn plugin_ui(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<axum::response::Response, ApiError> {
    let ctx = tenant(&req)?;
    let auth = req
        .extensions()
        .get::<RequestAuth>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let locale = crate::query::query_value(&crate::query::query_pairs(&req), "locale")
        .unwrap_or("en")
        .to_string();
    let permissions: Vec<String> = auth.permissions.keys().map(str::to_string).collect();
    let body = state
        .kernel
        .plugins
        .plugin_ui(
            &ctx,
            &permissions,
            state.settings.sandbox_origin.as_deref(),
            &locale,
        )
        .await
        .map_err(map_plugin)?;
    let etag = plugin_ui_etag(
        body.get("generation").and_then(Value::as_u64).unwrap_or(0),
        &locale,
        &permissions,
    );
    let mut response = Json(body).into_response();
    response.headers_mut().insert(
        axum::http::header::ETAG,
        axum::http::HeaderValue::from_str(&etag).map_err(|_| ApiError::internal())?,
    );
    Ok(response)
}

fn plugin_ui_etag(generation: u64, locale: &str, permissions: &[String]) -> String {
    use sha2::{Digest, Sha256};
    let mut keys = permissions.to_vec();
    keys.sort();
    let mut hasher = Sha256::new();
    hasher.update(generation.to_string().as_bytes());
    hasher.update(b"\n");
    hasher.update(locale.as_bytes());
    hasher.update(b"\n");
    hasher.update(keys.join(",").as_bytes());
    format!("\"{}\"", hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[utoipa::path(post, path = "/api/v1/admin/plugin_ui/{plugin}/data", responses((status = 200, description = "Plugin data call")), tag = "admin")]
pub async fn plugin_ui_data(
    State(state): State<AppState>,
    Path(plugin): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<Value>, ApiError> {
    let ctx = tenant(&req)?;
    let auth = req
        .extensions()
        .get::<RequestAuth>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let claim = claim_id(&req);
    let body = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| ApiError::request_too_large())?;
    let parsed: Value = serde_json::from_slice(&body).map_err(|_| ApiError::validation())?;
    let permissions: Vec<String> = auth.permissions.keys().map(str::to_string).collect();
    state
        .kernel
        .plugins
        .plugin_ui_data(&ctx, &plugin, &permissions, parsed.clone())
        .await
        .map_err(map_plugin)?;
    let result = crate::plugin_data::run(&state, &ctx, claim, &parsed).await?;
    Ok(Json(result))
}

fn json_object() -> Value {
    Value::Object(Default::default())
}

async fn store_secrets(
    state: &AppState,
    ctx: &ecom_kernel::TenantContext,
    plugin: &str,
    secrets: &Value,
) -> Result<(), ApiError> {
    let Some(entries) = secrets.as_object() else {
        return Err(ApiError::validation());
    };
    let detail = state
        .kernel
        .plugins
        .store_plugin_detail(ctx, plugin)
        .await
        .map_err(map_plugin)?;
    let declared = detail["secret_keys"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let store_plugin = store_plugin_row(state, ctx, plugin).await?;
    for (key, value) in entries {
        if !declared.iter().any(|name| name.as_str() == Some(key)) {
            return Err(ApiError::validation());
        }
        let Some(plain) = value.as_str() else {
            return Err(ApiError::validation());
        };
        if plain.is_empty() || plain == "********" {
            continue;
        }
        let id = uuid::Uuid::now_v7();
        let hint = plain
            .chars()
            .rev()
            .take(4)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>();
        let ciphertext = state
            .settings
            .secrets
            .seal(
                ctx.store_id(),
                "store_plugin_secrets",
                "ciphertext",
                id,
                plain.as_bytes(),
            )
            .map_err(|_| ApiError::internal())?;
        let tx = state
            .db
            .begin(ctx)
            .await
            .map_err(|_| ApiError::internal())?;
        let backend = backend(tx.dialect());
        let delete = match tx.dialect() {
            ecom_db::Dialect::Postgres => {
                "DELETE FROM store_plugin_secrets WHERE store_id = $1::uuid AND store_plugin_id = $2::uuid AND binding_ref = '' AND key = $3"
            }
            ecom_db::Dialect::Sqlite => {
                "DELETE FROM store_plugin_secrets WHERE store_id = ? AND store_plugin_id = ? AND binding_ref = '' AND key = ?"
            }
        };
        tx.conn()
            .execute_raw(sea_orm::Statement::from_sql_and_values(
                backend,
                delete,
                [
                    uuid_val(tx.dialect(), ctx.store_id()),
                    uuid_val(tx.dialect(), store_plugin),
                    key.as_str().into(),
                ],
            ))
            .await
            .map_err(|_| ApiError::internal())?;
        let insert = match tx.dialect() {
            ecom_db::Dialect::Postgres => {
                "INSERT INTO store_plugin_secrets (id, store_id, store_plugin_id, binding_ref, key, ciphertext, hint, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, $3::uuid, '', $4, $5, $6, now(), now())"
            }
            ecom_db::Dialect::Sqlite => {
                "INSERT INTO store_plugin_secrets (id, store_id, store_plugin_id, binding_ref, key, ciphertext, hint, created_at, updated_at) \
                 VALUES (?, ?, ?, '', ?, ?, ?, datetime('now'), datetime('now'))"
            }
        };
        tx.conn()
            .execute_raw(sea_orm::Statement::from_sql_and_values(
                backend,
                insert,
                [
                    uuid_val(tx.dialect(), id),
                    uuid_val(tx.dialect(), ctx.store_id()),
                    uuid_val(tx.dialect(), store_plugin),
                    key.as_str().into(),
                    ciphertext.into(),
                    hint.into(),
                ],
            ))
            .await
            .map_err(|_| ApiError::internal())?;
        tx.commit().await.map_err(|_| ApiError::internal())?;
    }
    Ok(())
}

async fn store_plugin_row(
    state: &AppState,
    ctx: &ecom_kernel::TenantContext,
    plugin: &str,
) -> Result<uuid::Uuid, ApiError> {
    let tx = state
        .db
        .begin_read(ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT sp.id::text AS id FROM store_plugins sp \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE sp.store_id = $1::uuid AND i.key = $2"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT sp.id AS id FROM store_plugins sp \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE sp.store_id = ? AND i.key = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [uuid_val(tx.dialect(), ctx.store_id()), plugin.into()],
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    let row = row.ok_or_else(ApiError::not_found)?;
    if tx_is_text(&row) {
        let id: String = row.try_get("", "id").map_err(|_| ApiError::internal())?;
        uuid::Uuid::parse_str(&id).map_err(|_| ApiError::internal())
    } else {
        let bytes: Vec<u8> = row.try_get("", "id").map_err(|_| ApiError::internal())?;
        uuid::Uuid::from_slice(&bytes).map_err(|_| ApiError::internal())
    }
}

fn tx_is_text(row: &sea_orm::QueryResult) -> bool {
    row.try_get::<String>("", "id").is_ok()
}

fn backend(dialect: ecom_db::Dialect) -> sea_orm::DatabaseBackend {
    match dialect {
        ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
    }
}

fn uuid_val(dialect: ecom_db::Dialect, id: uuid::Uuid) -> sea_orm::Value {
    match dialect {
        ecom_db::Dialect::Postgres => id.to_string().into(),
        ecom_db::Dialect::Sqlite => id.as_bytes().to_vec().into(),
    }
}
