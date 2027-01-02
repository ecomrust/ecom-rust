use crate::error::ApiError;
use crate::middleware::RequestAuth;
use crate::routing::Surface;
use crate::state::AppState;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::Method;
use axum::response::{IntoResponse, Response};
use ecom_kernel::permissions::PermissionKey;
use ecom_kernel::{PluginCall, TenantContext};
use sea_orm::{ConnectionTrait, Statement};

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
        Surface::Seller => "seller",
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
    } else {
        let access = state
            .kernel
            .plugins
            .plugin_route_access(&plugin, surface, &method, &rest)
            .unwrap_or_else(|| "customer".into());
        match access.as_str() {
            "public" => {}
            "customer" if auth.customer_id.is_some() => {}
            "cart" if auth.customer_id.is_some() || auth.cart_token.is_some() => {}
            "customer" | "cart" | "company" => return Err(ApiError::authentication_required()),
            _ => return Err(ApiError::authentication_required()),
        }
    }
    let currency = store_currency(&state, &tenant).await?;
    let (actor_kind, actor_id) = if spec.surface == Surface::Admin {
        if let Some(user_id) = auth.user_id {
            ("staff", Some(user_id.to_string()))
        } else if let Some(api_key_id) = auth.api_key_id {
            ("api-key", Some(api_key_id.to_string()))
        } else {
            ("staff", None)
        }
    } else if let Some(customer_id) = auth.customer_id {
        ("customer", Some(customer_id.to_string()))
    } else {
        ("guest", None)
    };
    let body = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| ApiError::request_too_large())?;
    let parsed = if body.is_empty() {
        None
    } else {
        serde_json::from_slice(&body).ok()
    };
    let call = PluginCall {
        surface: surface.into(),
        actor_kind: actor_kind.into(),
        actor_id,
        currency,
    };
    let result = ecom_kernel::with_plugin_call(
        call,
        state
            .kernel
            .plugins
            .handle_route(&tenant, &plugin, surface, &method, &rest, parsed),
    )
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
    let status = result.get("status").and_then(|v| v.as_u64()).unwrap_or(200) as u16;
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

async fn store_currency(state: &AppState, tenant: &TenantContext) -> Result<String, ApiError> {
    let tx = state
        .kernel
        .db
        .begin_read(tenant)
        .await
        .map_err(|_| ApiError::internal())?;
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT currency FROM markets WHERE store_id = $1::uuid AND is_default = TRUE"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT currency FROM markets WHERE store_id = ? AND is_default = 1"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            match tx.dialect() {
                ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
                ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
            },
            sql,
            [match tx.dialect() {
                ecom_db::Dialect::Postgres => tenant.store_id().to_string().into(),
                ecom_db::Dialect::Sqlite => tenant.store_id().as_bytes().to_vec().into(),
            }],
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    tx.rollback().await.map_err(|_| ApiError::internal())?;
    Ok(row
        .and_then(|row| row.try_get::<String>("", "currency").ok())
        .unwrap_or_else(|| "USD".into()))
}
