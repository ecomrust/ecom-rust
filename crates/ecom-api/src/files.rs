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
        .route("/files/private/{token}", axum::routing::get(private_file))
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

/// A short-lived signed link to a private file, as `{url, expires_at}`.
pub fn private_download(state: &AppState, store: uuid::Uuid, file: uuid::Uuid) -> serde_json::Value {
    use ecom_kernel::files::{PRIVATE_URL_TTL, private_token, rfc3339, unix_now};
    let expires = unix_now() + PRIVATE_URL_TTL;
    let token = private_token(&state.settings.signing_key, store, file, expires);
    serde_json::json!({ "url": format!("/files/private/{token}"), "expires_at": rfc3339(expires) })
}

async fn private_file(
    State(state): State<AppState>,
    token: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    use ecom_kernel::files::{open_token, unix_now};
    let refused = || {
        ApiError::new(
            axum::http::StatusCode::FORBIDDEN,
            "invalid_file_token",
            "This download link is invalid or has expired",
        )
    };
    let Path(token) = token.map_err(|_| refused())?;
    let (store, file) = open_token(&state.settings.signing_key, &token, unix_now()).ok_or_else(refused)?;
    let ctx = ecom_kernel::TenantContext::new(store, "private:files");
    let (info, bytes) = state.kernel.ports.file.open_private(&ctx, file).await.map_err(ApiError::from_workflow)?;
    let content_type = HeaderValue::from_str(&info.content_type)
        .unwrap_or(HeaderValue::from_static("application/octet-stream"));
    // Stored filenames hold only letters, digits, dots, dashes, and underscores.
    let disposition = HeaderValue::from_str(&format!("attachment; filename=\"{}\"", info.filename))
        .unwrap_or(HeaderValue::from_static("attachment"));
    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_DISPOSITION, disposition),
            (header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
            (header::CACHE_CONTROL, HeaderValue::from_static("private, no-store")),
            (header::REFERRER_POLICY, HeaderValue::from_static("no-referrer")),
            (header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; sandbox")),
        ],
        bytes,
    )
        .into_response())
}
