mod catalog;

pub use catalog::*;

use crate::error::ApiError;
use crate::state::AppState;
use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct AdminSkeleton {
    pub ok: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
}

#[derive(Serialize, ToSchema)]
pub struct LoginResponse {
    pub access_token: String,
}

#[utoipa::path(
    get,
    path = "/api/v1/admin",
    responses((status = 200, description = "Admin skeleton", body = AdminSkeleton)),
    tag = "admin"
)]
pub async fn admin_get() -> Json<AdminSkeleton> {
    Json(AdminSkeleton { ok: true })
}

#[utoipa::path(
    post,
    path = "/api/v1/admin/auth/login",
    request_body = LoginRequest,
    responses((status = 200, description = "Staff login", body = LoginResponse)),
    tag = "admin"
)]
pub async fn login(
    State(state): State<AppState>,
    Json(body): Json<LoginRequest>,
) -> Result<Json<LoginResponse>, ApiError> {
    let result = ecom_identity::login(&state.db, &state.keys, &body.email, &body.password)
        .await
        .map_err(|err| {
            if err.code == "invalid_credentials" {
                ApiError::invalid_credentials()
            } else {
                ApiError::internal()
            }
        })?;
    Ok(Json(LoginResponse {
        access_token: result.access_token,
    }))
}
