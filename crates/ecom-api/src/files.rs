use crate::error::ApiError;
use crate::state::AppState;
use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/files/public/{*key}", axum::routing::get(public_file))
        .with_state(state)
}

/// Root-relative URL of a public file.
pub fn public_path(storage_key: &str) -> String {
    format!("/files/public/{storage_key}")
}

/// Absolute URL of a public file on the server's `public_url`.
pub fn public_url(state: &AppState, storage_key: &str) -> String {
    format!("{}{}", state.settings.public_url.trim_end_matches('/'), public_path(storage_key))
}

async fn public_file(
    State(state): State<AppState>,
    key: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let Path(key) = key.map_err(|_| ApiError::not_found())?;
    let (info, bytes) = state.kernel.ports.file.open_public(&key).await.map_err(ApiError::from_workflow)?;
    let content_type = match info.content_type.as_str() {
        "image/png" => "image/png",
        "image/jpeg" => "image/jpeg",
        "image/gif" => "image/gif",
        "image/webp" => "image/webp",
        _ => return Err(ApiError::not_found()),
    };
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
            (header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=31536000, immutable")),
            (
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("default-src 'none'; sandbox"),
            ),
        ],
        bytes,
    )
        .into_response())
}
