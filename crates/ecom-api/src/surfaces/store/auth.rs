use axum::Json;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use ecom_identity::customer::{self, CustomerLogin};
use ecom_kernel::ports::CustomerPort;
use ecom_kernel::ports::dto::NewCustomer;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use utoipa::ToSchema;
use uuid::Uuid;

use super::cart_context;
use crate::error::ApiError;
use crate::middleware::EmailLimit;
use crate::state::AppState;

#[derive(Deserialize, ToSchema)]
pub struct CustomerRegisterBody {
    pub email: String,
    pub password: String,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub phone: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct CustomerLoginBody {
    pub email: String,
    pub password: String,
}

#[derive(Deserialize, ToSchema)]
pub struct CustomerRefreshBody {
    pub refresh_token: String,
}

#[derive(Default, Deserialize, ToSchema)]
pub struct CustomerLogoutBody {
    pub refresh_token: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct PasswordResetBody {
    pub email: String,
}

#[derive(Deserialize, ToSchema)]
pub struct PasswordResetCompleteBody {
    pub token: String,
    pub password: String,
}

fn store_of(req: &Request) -> Result<Uuid, ApiError> {
    cart_context(req)?.0.store_id.ok_or_else(ApiError::authentication_required)
}

fn limit_of(req: &Request) -> Result<EmailLimit, ApiError> {
    req.extensions().get::<EmailLimit>().cloned().ok_or_else(ApiError::internal)
}

async fn body<T: DeserializeOwned>(req: Request) -> Result<T, ApiError> {
    let bytes = axum::body::to_bytes(req.into_body(), 64 * 1024).await.map_err(|_| ApiError::validation())?;
    parse(&bytes)
}

/// Reads through a JSON value so a repeated key keeps its last value, as other store routes do.
fn parse<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, ApiError> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| ApiError::validation())?;
    if !value.is_object() {
        return Err(ApiError::validation());
    }
    serde_json::from_value(value).map_err(|_| ApiError::validation())
}

fn customers(state: &AppState) -> &dyn CustomerPort {
    &*state.kernel.ports.customer
}

fn session(login: CustomerLogin) -> Json<Value> {
    Json(json!({
        "access_token": login.access_token,
        "customer_id": login.customer_id,
        "expires_in": login.expires_in,
        "refresh_token": login.refresh_token,
    }))
}

#[utoipa::path(post, path = "/api/v1/store/auth/register", request_body = CustomerRegisterBody, responses((status = 201, description = "Customer registered")), tag = "store")]
pub async fn auth_register(State(state): State<AppState>, req: Request) -> Result<(StatusCode, Json<Value>), ApiError> {
    let store = store_of(&req)?;
    let input: CustomerRegisterBody = body(req).await?;
    let profile = NewCustomer {
        email: input.email,
        first_name: input.first_name,
        last_name: input.last_name,
        phone: input.phone,
    };
    let login = customer::register(&state.db, &state.keys, customers(&state), store, profile, &input.password)
        .await
        .map_err(ApiError::from_identity)?;
    Ok((StatusCode::CREATED, session(login)))
}

#[utoipa::path(post, path = "/api/v1/store/auth/login", request_body = CustomerLoginBody, responses((status = 200, description = "Customer signed in")), tag = "store")]
pub async fn auth_login(State(state): State<AppState>, req: Request) -> Result<Json<Value>, ApiError> {
    let store = store_of(&req)?;
    let limit = limit_of(&req)?;
    let input: CustomerLoginBody = body(req).await?;
    limit.charge(&input.email)?;
    let login = customer::login(&state.db, &state.keys, customers(&state), store, &input.email, &input.password)
        .await
        .map_err(ApiError::from_identity)?;
    Ok(session(login))
}

#[utoipa::path(post, path = "/api/v1/store/auth/refresh", request_body = CustomerRefreshBody, responses((status = 200, description = "Customer session refreshed")), tag = "store")]
pub async fn auth_refresh(State(state): State<AppState>, req: Request) -> Result<Json<Value>, ApiError> {
    let store = store_of(&req)?;
    let input: CustomerRefreshBody = body(req).await?;
    let login = customer::refresh(&state.db, &state.keys, customers(&state), store, &input.refresh_token)
        .await
        .map_err(ApiError::from_identity)?;
    Ok(session(login))
}

#[utoipa::path(post, path = "/api/v1/store/auth/logout", request_body = CustomerLogoutBody, responses((status = 204, description = "Customer signed out")), tag = "store")]
pub async fn auth_logout(State(state): State<AppState>, req: Request) -> Result<StatusCode, ApiError> {
    let store = store_of(&req)?;
    let bearer = crate::middleware::bearer(req.headers());
    let bytes = axum::body::to_bytes(req.into_body(), 64 * 1024).await.map_err(|_| ApiError::validation())?;
    let input: CustomerLogoutBody = if bytes.iter().all(u8::is_ascii_whitespace) {
        CustomerLogoutBody::default()
    } else {
        parse(&bytes)?
    };
    customer::logout(&state.db, &state.keys, customers(&state), store, input.refresh_token.as_deref(), bearer.as_deref())
        .await
        .map_err(ApiError::from_identity)?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(post, path = "/api/v1/store/auth/password_resets", request_body = PasswordResetBody, responses((status = 202, description = "Reset requested")), tag = "store")]
pub async fn auth_password_reset(State(state): State<AppState>, req: Request) -> Result<(StatusCode, Json<Value>), ApiError> {
    let store = store_of(&req)?;
    let limit = limit_of(&req)?;
    let input: PasswordResetBody = body(req).await?;
    limit.charge(&input.email)?;
    customer::request_reset(&state.db, store, &input.email).await.map_err(ApiError::from_identity)?;
    Ok((StatusCode::ACCEPTED, Json(json!({"message": "If the account exists, a reset email was sent"}))))
}

#[utoipa::path(post, path = "/api/v1/store/auth/password_resets/complete", request_body = PasswordResetCompleteBody, responses((status = 200, description = "Password reset and customer signed in")), tag = "store")]
pub async fn auth_password_reset_complete(State(state): State<AppState>, req: Request) -> Result<Json<Value>, ApiError> {
    let store = store_of(&req)?;
    let input: PasswordResetCompleteBody = body(req).await?;
    let login = customer::complete_reset(&state.db, &state.keys, customers(&state), store, &input.token, &input.password)
        .await
        .map_err(ApiError::from_identity)?;
    Ok(session(login))
}
