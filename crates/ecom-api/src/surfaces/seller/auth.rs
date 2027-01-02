use axum::Json;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::ApiError;
use crate::middleware::RequestAuth;
use crate::state::AppState;

const REFRESH_COOKIE: &str = "ecom_seller_refresh";
const REFRESH_MAX_AGE: u64 = 14 * 24 * 60 * 60;
const ACCESS_TTL: u64 = 300;

#[derive(Deserialize, ToSchema)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
}

#[derive(Serialize, ToSchema)]
pub struct User {
    pub id: String,
    pub email: String,
    pub first_name: String,
    pub last_name: String,
}

#[derive(Clone, Serialize, ToSchema)]
pub struct SellerRef {
    pub id: String,
    pub store_id: String,
    pub name: String,
}

#[derive(Serialize, ToSchema)]
pub struct AuthResponse {
    pub access_token: String,
    pub expires_in: u64,
    pub user: User,
    pub sellers: Vec<SellerRef>,
}

#[derive(Deserialize, ToSchema)]
pub struct InvitationToken {
    pub token: String,
}

#[derive(Deserialize, ToSchema)]
pub struct InvitationAccept {
    pub token: String,
    pub password: String,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct InvitationPreview {
    pub id: String,
    pub email: String,
    pub seller_id: String,
    pub store_id: String,
}

async fn profile(state: &AppState, user_id: Uuid) -> Result<(User, Vec<SellerRef>), ApiError> {
    let account = ecom_identity::sessions::account(&state.db, user_id)
        .await
        .map_err(ApiError::from_identity)?;
    let memberships = ecom_identity::sellers::seller_memberships(&state.db, user_id)
        .await
        .map_err(ApiError::from_identity)?;
    let user = User {
        id: account.id.to_string(),
        email: account.email,
        first_name: account.first_name,
        last_name: account.last_name,
    };
    let sellers = memberships
        .into_iter()
        .map(|member| SellerRef {
            id: member.seller_id.to_string(),
            store_id: member.store_id.to_string(),
            name: member.name,
        })
        .collect();
    Ok((user, sellers))
}

fn refresh_cookie(state: &AppState, token: &str, max_age: u64) -> HeaderValue {
    let settings = &state.settings;
    let insecure_dev = settings.development && settings.public_url.starts_with("http://");
    let secure = if insecure_dev { "" } else { "; Secure" };
    HeaderValue::from_str(&format!(
        "{REFRESH_COOKIE}={token}; HttpOnly; Path=/api/v1/seller/auth; SameSite=Strict; Max-Age={max_age}{secure}"
    ))
    .expect("refresh tokens are header-safe")
}

async fn signed_in(
    state: &AppState,
    login: ecom_identity::LoginResult,
) -> Result<Response, ApiError> {
    let (user, sellers) = profile(state, login.user_id).await?;
    let cookie = refresh_cookie(state, &login.refresh_token, REFRESH_MAX_AGE);
    let body = AuthResponse {
        access_token: login.access_token,
        expires_in: ACCESS_TTL,
        user,
        sellers,
    };
    Ok(([(header::SET_COOKIE, cookie)], Json(body)).into_response())
}

fn cookie_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .flat_map(|value| value.as_bytes().split(|byte| *byte == b';'))
        .filter_map(|pair| std::str::from_utf8(pair).ok())
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, value)| *name == REFRESH_COOKIE && !value.is_empty())
        .map(|(_, value)| value)
}

type JsonBody<T> = Result<Json<T>, axum::extract::rejection::JsonRejection>;

#[utoipa::path(
    post,
    path = "/api/v1/seller/auth/login",
    request_body = LoginRequest,
    responses((status = 200, description = "Seller login", body = AuthResponse)),
    tag = "seller"
)]
pub async fn login(
    State(state): State<AppState>,
    Extension(limit): Extension<crate::middleware::EmailLimit>,
    body: JsonBody<LoginRequest>,
) -> Result<Response, ApiError> {
    let Json(body) = body.map_err(|_| ApiError::validation())?;
    limit.charge(&body.email)?;
    let (result, _) =
        ecom_identity::sellers::login_seller(&state.db, &state.keys, &body.email, &body.password)
            .await
            .map_err(ApiError::from_identity)?;
    signed_in(&state, result).await
}

#[utoipa::path(
    post,
    path = "/api/v1/seller/auth/refresh",
    responses((status = 200, description = "Session refreshed", body = AuthResponse)),
    tag = "seller"
)]
pub async fn refresh(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let token = cookie_token(&headers).ok_or_else(ApiError::invalid_refresh_token)?;
    let login = ecom_identity::sessions::refresh_seller(&state.db, &state.keys, token)
        .await
        .map_err(ApiError::from_identity)?;
    signed_in(&state, login).await
}

#[utoipa::path(
    post,
    path = "/api/v1/seller/auth/logout",
    responses((status = 204, description = "Signed out")),
    tag = "seller"
)]
pub async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let bearer = crate::middleware::bearer(&headers);
    ecom_identity::sessions::logout_seller(
        &state.db,
        &state.keys,
        cookie_token(&headers),
        bearer.as_deref(),
    )
    .await
    .map_err(ApiError::from_identity)?;
    let cleared = refresh_cookie(&state, "", 0);
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cleared)]).into_response())
}

#[utoipa::path(
    post,
    path = "/api/v1/seller/auth/invitations/lookup",
    request_body = InvitationToken,
    responses((status = 200, description = "Invitation preview", body = InvitationPreview)),
    tag = "seller"
)]
pub async fn invitation_lookup(
    State(state): State<AppState>,
    body: JsonBody<InvitationToken>,
) -> Result<Json<InvitationPreview>, ApiError> {
    let Json(body) = body.map_err(|_| ApiError::validation())?;
    let invitation = ecom_identity::sellers::lookup_seller_invitation(&state.db, &body.token)
        .await
        .map_err(ApiError::from_identity)?;
    Ok(Json(InvitationPreview {
        id: invitation.id.to_string(),
        email: invitation.email,
        seller_id: invitation.seller_id.to_string(),
        store_id: invitation.store_id.to_string(),
    }))
}

#[utoipa::path(
    post,
    path = "/api/v1/seller/auth/invitations/accept",
    request_body = InvitationAccept,
    responses((status = 200, description = "Invitation accepted", body = AuthResponse)),
    tag = "seller"
)]
pub async fn invitation_accept(
    State(state): State<AppState>,
    body: JsonBody<InvitationAccept>,
) -> Result<Response, ApiError> {
    let Json(body) = body.map_err(|_| ApiError::validation())?;
    let seller = state.kernel.ports.seller.as_deref();
    let login = ecom_identity::sellers::accept_seller_invitation(
        &state.db,
        &state.keys,
        &body.token,
        &body.password,
        body.first_name.as_deref(),
        body.last_name.as_deref(),
        seller,
    )
    .await
    .map_err(ApiError::from_identity)?;
    signed_in(&state, login).await
}

#[utoipa::path(
    get,
    path = "/api/v1/seller/me",
    params(("X-Ecom-Seller-Id" = Option<String>, Header, description = "Selected seller")),
    responses((status = 200, description = "Signed-in seller account")),
    tag = "seller"
)]
pub async fn me(
    State(state): State<AppState>,
    Extension(auth): Extension<RequestAuth>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user_id = auth.user_id.ok_or_else(ApiError::authentication_required)?;
    let (user, sellers) = profile(&state, user_id).await?;
    let current = auth.seller_id.and_then(|id| {
        sellers
            .iter()
            .find(|seller| seller.id == id.to_string())
            .cloned()
    });
    Ok(Json(serde_json::json!({
        "user": user,
        "sellers": sellers,
        "current": current,
        "permissions": auth.permissions.keys().collect::<Vec<_>>(),
    })))
}
