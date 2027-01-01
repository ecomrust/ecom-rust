//! Inbound provider webhooks. The provider verifies the raw body, so no API key is required.

use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use ecom_payments::webhooks;
use uuid::Uuid;

use crate::error::ApiError;
use crate::middleware::{limit_unknown_webhook, limit_webhook};
use crate::state::AppState;

const MAX_BODY: usize = 1024 * 1024;

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/v1/webhooks/{endpoint}", axum::routing::post(receive))
        .with_state(state)
}

async fn receive(
    State(state): State<AppState>,
    endpoint: Result<Path<String>, PathRejection>,
    req: Request,
) -> Response {
    let id = endpoint.ok().and_then(|Path(raw)| Uuid::parse_str(&raw).ok());
    let found = match id {
        Some(id) => match webhooks::endpoint(&state.db, id).await {
            Ok(found) => found,
            Err(e) => return ApiError::from_workflow(e).into_response(),
        },
        None => None,
    };
    let Some(endpoint) = found else {
        return match limit_unknown_webhook(&state, &req) {
            Ok(()) => ApiError::not_found().into_response(),
            Err(refused) => refused,
        };
    };
    if let Err(refused) = limit_webhook(&state, endpoint.ctx.store_id(), endpoint.id) {
        return refused;
    }
    let (parts, body) = req.into_parts();
    let Ok(body) = axum::body::to_bytes(body, MAX_BODY).await else {
        return ApiError::request_too_large().into_response();
    };
    let headers = parts
        .headers
        .iter()
        .filter_map(|(name, value)| Some((name.as_str().to_string(), value.to_str().ok()?.to_string())))
        .collect();
    let payments = ecom_payments::Payments::new(state.db.clone(), state.kernel.plugins.clone());
    match payments.receive_webhook(&state.kernel.ports, &endpoint, headers, &body).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => ApiError::from_workflow(e).into_response(),
    }
}
