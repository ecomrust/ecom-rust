use axum::Json;
use axum::extract::{Extension, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use ecom_identity::LoginResult;
use ecom_kernel::TenantContext;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::ApiError;
use crate::middleware::RequestAuth;
use crate::state::AppState;

const REFRESH_COOKIE: &str = "ecom_admin_refresh";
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
pub struct Store {
    pub id: String,
    pub name: String,
}

#[derive(Serialize, ToSchema)]
pub struct AuthResponse {
    pub access_token: String,
    pub expires_in: u64,
    pub user: User,
    pub stores: Vec<Store>,
}

#[derive(Serialize, ToSchema)]
pub struct ApiKeyRef {
    pub id: String,
}

#[derive(Serialize, ToSchema)]
pub struct MeResponse {
    pub user: Option<User>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<ApiKeyRef>,
    pub stores: Vec<Store>,
    pub current: Option<Store>,
    pub permissions: Vec<String>,
}

fn internal<E>(_: E) -> ApiError {
    ApiError::internal()
}

fn identity_error(err: ecom_identity::IdentityError) -> ApiError {
    match err.code {
        "invalid_credentials" => ApiError::invalid_credentials(),
        "invalid_token" => ApiError::invalid_token(),
        _ => ApiError::internal(),
    }
}

async fn stores(state: &AppState, ids: &[Uuid], actor: &str) -> Result<Vec<Store>, ApiError> {
    let mut out = Vec::with_capacity(ids.len());
    // One at a time so SQLite never waits on a connection this request holds.
    for id in ids {
        let tx = state
            .db
            .begin_read(&TenantContext::new(*id, actor))
            .await
            .map_err(internal)?;
        let name = ecom_stores::store_name(&tx).await.map_err(internal)?;
        tx.rollback().await.map_err(internal)?;
        if let Some(name) = name {
            out.push(Store {
                id: id.to_string(),
                name,
            });
        }
    }
    Ok(out)
}

async fn profile(state: &AppState, user_id: Uuid) -> Result<(User, Vec<Store>), ApiError> {
    let account = ecom_identity::sessions::account(&state.db, user_id)
        .await
        .map_err(identity_error)?;
    let stores = stores(state, &account.stores, &format!("user:{user_id}")).await?;
    let user = User {
        id: account.id.to_string(),
        email: account.email,
        first_name: account.first_name,
        last_name: account.last_name,
    };
    Ok((user, stores))
}

fn refresh_cookie(state: &AppState, token: &str, max_age: u64) -> HeaderValue {
    let settings = &state.settings;
    let insecure_dev = settings.development && settings.public_url.starts_with("http://");
    let secure = if insecure_dev { "" } else { "; Secure" };
    HeaderValue::from_str(&format!(
        "{REFRESH_COOKIE}={token}; HttpOnly; Path=/api/v1/admin/auth; SameSite=Strict; Max-Age={max_age}{secure}"
    ))
    .expect("refresh tokens are header-safe")
}

async fn signed_in(state: &AppState, login: LoginResult) -> Result<Response, ApiError> {
    let (user, stores) = profile(state, login.user_id).await?;
    let cookie = refresh_cookie(state, &login.refresh_token, REFRESH_MAX_AGE);
    let body = AuthResponse {
        access_token: login.access_token,
        expires_in: ACCESS_TTL,
        user,
        stores,
    };
    Ok(([(header::SET_COOKIE, cookie)], Json(body)).into_response())
}

#[utoipa::path(
    post,
    path = "/api/v1/admin/auth/login",
    request_body = LoginRequest,
    responses((status = 200, description = "Staff login", body = AuthResponse)),
    tag = "admin"
)]
pub async fn login(
    State(state): State<AppState>,
    Json(body): Json<LoginRequest>,
) -> Result<Response, ApiError> {
    let result = ecom_identity::login(&state.db, &state.keys, &body.email, &body.password)
        .await
        .map_err(identity_error)?;
    signed_in(&state, result).await
}

#[utoipa::path(
    get,
    path = "/api/v1/admin/me",
    params(("X-Ecom-Store-Id" = Option<String>, Header, description = "Selected store")),
    responses((status = 200, description = "Signed-in account", body = MeResponse)),
    tag = "admin"
)]
pub async fn me(
    State(state): State<AppState>,
    Extension(auth): Extension<RequestAuth>,
) -> Result<Json<MeResponse>, ApiError> {
    let (user, api_key, stores) = match (auth.user_id, auth.api_key_id, auth.store_id) {
        (Some(user_id), _, _) => {
            let (user, stores) = profile(&state, user_id).await?;
            (Some(user), None, stores)
        }
        (None, Some(key_id), Some(store_id)) => {
            let stores = stores(&state, &[store_id], &format!("api_key:{key_id}")).await?;
            let key = ApiKeyRef {
                id: key_id.to_string(),
            };
            (None, Some(key), stores)
        }
        _ => return Err(ApiError::authentication_required()),
    };
    let current = auth.store_id.and_then(|id| {
        stores
            .iter()
            .find(|store| store.id == id.to_string())
            .cloned()
    });
    Ok(Json(MeResponse {
        user,
        api_key,
        stores,
        current,
        permissions: auth.permissions.keys().map(str::to_owned).collect(),
    }))
}
