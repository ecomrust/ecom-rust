use crate::error::ApiError;
use crate::middleware::RequestAuth;
use crate::state::AppState;
use axum::Json;
use axum::extract::{Path, State};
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
    let detail = state
        .kernel
        .plugins
        .enable_store_plugin(&ctx, &plugin, config)
        .await
        .map_err(map_plugin)?;
    mark_claim(&state, &ctx, claim).await?;
    Ok(Json(detail))
}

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
    let detail = state
        .kernel
        .plugins
        .configure_store_plugin(&ctx, &plugin, config, revision)
        .await
        .map_err(map_plugin)?;
    mark_claim(&state, &ctx, claim).await?;
    Ok(Json(detail))
}

pub async fn plugin_ui(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<Json<Value>, ApiError> {
    let ctx = tenant(&req)?;
    let auth = req
        .extensions()
        .get::<RequestAuth>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let permissions: Vec<String> = auth.permissions.keys().map(str::to_string).collect();
    state
        .kernel
        .plugins
        .plugin_ui(
            &ctx,
            &permissions,
            state.settings.sandbox_origin.as_deref(),
        )
        .await
        .map(Json)
        .map_err(map_plugin)
}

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
    let result = state
        .kernel
        .plugins
        .plugin_ui_data(&ctx, &plugin, &permissions, parsed)
        .await
        .map_err(map_plugin)?;
    mark_claim(&state, &ctx, claim).await?;
    Ok(Json(result))
}

fn json_object() -> Value {
    Value::Object(Default::default())
}
