use crate::error::ApiError;
use crate::middleware::RequestAuth;
use crate::routing::Surface;
use crate::state::AppState;
use axum::extract::{Path, State};
use axum::http::Method;
use axum::response::{IntoResponse, Response};
use axum::Json;
use ecom_kernel::TenantContext;
use ecom_kernel::permissions::PermissionKey;

pub async fn dispatch(
    State(state): State<AppState>,
    Path((plugin, rest)): Path<(String, String)>,
    req: axum::extract::Request,
) -> Result<Response, ApiError> {
    let spec = req
        .extensions()
        .get::<crate::routing::RouteSpec>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let auth = req
        .extensions()
        .get::<RequestAuth>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let store_id = auth.store_id.ok_or_else(ApiError::store_required)?;
    let tenant = TenantContext::new(store_id, "plugin");
    let surface = match spec.surface {
        Surface::Admin => "admin",
        Surface::Store => "store",
    };
    let method = req.method().as_str().to_string();
    if spec.surface == Surface::Admin {
        if let Some(permission) = state
            .kernel
            .plugins
            .plugin_route_permission(&plugin, surface, &method, &rest)
        {
            let key = PermissionKey::from_owned(permission);
            auth.permissions
                .require(&key)
                .map_err(|_| ApiError::access_denied())?;
        } else {
            return Err(ApiError::not_found());
        }
    }
    let body = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| ApiError::request_too_large())?;
    let parsed = if body.is_empty() {
        None
    } else {
        serde_json::from_slice(&body).ok()
    };
    let result = state
        .kernel
        .plugins
        .handle_route(&tenant, &plugin, surface, &method, &rest, parsed)
        .await
        .map_err(|err| match err.code {
            "record_not_found" | "route_not_found" => ApiError::not_found(),
            "access_denied" => ApiError::access_denied(),
            _ => ApiError::new(
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "plugin_unavailable",
                "Plugin is unavailable",
            ),
        })?;
    let status = result
        .get("status")
        .and_then(|v| v.as_u64())
        .unwrap_or(200) as u16;
    let payload = match result.get("body") {
        Some(serde_json::Value::String(text)) => {
            serde_json::from_str(text).unwrap_or(serde_json::Value::String(text.clone()))
        }
        Some(other) => other.clone(),
        None => serde_json::Value::Null,
    };
    let mut response = Json(payload).into_response();
    *response.status_mut() =
        axum::http::StatusCode::from_u16(status).unwrap_or(axum::http::StatusCode::OK);
    let _ = Method::GET;
    Ok(response)
}
