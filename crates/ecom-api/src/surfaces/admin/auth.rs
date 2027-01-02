use axum::Json;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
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
        .map_err(ApiError::from_identity)?;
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

#[derive(Serialize, ToSchema)]
pub struct SetupStatus {
    pub setup_required: bool,
}

#[derive(Serialize, ToSchema)]
pub struct Country {
    pub code: &'static str,
    pub name: &'static str,
    pub currency: &'static str,
    pub locale: &'static str,
}

#[derive(Serialize, ToSchema)]
pub struct CountryList {
    pub data: Vec<Country>,
}

#[derive(Deserialize, ToSchema)]
pub struct SetupRequest {
    pub setup_token: String,
    pub email: String,
    pub password: String,
    pub first_name: String,
    pub last_name: String,
    pub store_name: String,
    pub country_code: String,
}

#[derive(Serialize, ToSchema)]
pub struct DashboardContext {
    pub store_id: String,
    pub name: String,
    pub timezone: String,
    pub default_currency: String,
    pub currencies: Vec<String>,
    pub content_locale: String,
    pub locales: Vec<String>,
    pub default_country: String,
}

type JsonBody<T> = Result<Json<T>, axum::extract::rejection::JsonRejection>;

#[utoipa::path(
    get,
    path = "/api/v1/admin/auth/setup",
    responses((status = 200, description = "Whether setup is pending", body = SetupStatus)),
    tag = "admin"
)]
pub async fn setup_status(State(state): State<AppState>) -> Result<Json<SetupStatus>, ApiError> {
    let setup_required = ecom_identity::setup_required(&state.db)
        .await
        .map_err(ApiError::from_identity)?;
    Ok(Json(SetupStatus { setup_required }))
}

#[utoipa::path(
    get,
    path = "/api/v1/admin/auth/setup/countries",
    responses((status = 200, description = "Countries offered at setup", body = CountryList)),
    tag = "admin"
)]
pub async fn setup_countries() -> Json<CountryList> {
    let data = ecom_types::geo::COUNTRIES
        .iter()
        .map(|country| Country {
            code: country.code,
            name: country.name,
            currency: country.currency,
            locale: country.locale,
        })
        .collect();
    Json(CountryList { data })
}

#[utoipa::path(
    post,
    path = "/api/v1/admin/auth/setup",
    request_body = SetupRequest,
    responses(
        (status = 200, description = "First staff member signed in", body = AuthResponse),
        (status = 404, description = "Setup is unavailable"),
        (status = 422, description = "Invalid input"),
    ),
    tag = "admin"
)]
pub async fn setup(
    State(state): State<AppState>,
    body: JsonBody<SetupRequest>,
) -> Result<Response, ApiError> {
    let Json(body) = body.map_err(|_| ApiError::validation())?;
    let input = ecom_identity::SetupInput {
        setup_token: body.setup_token,
        email: body.email,
        password: body.password,
        first_name: body.first_name,
        last_name: body.last_name,
        store_name: body.store_name,
        country_code: body.country_code,
    };
    let result = ecom_identity::consume_setup(&state.db, &state.keys, input)
        .await
        .map_err(ApiError::from_identity)?;
    if state.settings.marketplace {
        let ctx = TenantContext::new(result.store_id, format!("user:{}", result.user_id));
        let mut tx = state
            .db
            .begin(&ctx)
            .await
            .map_err(|_| ApiError::internal())?;
        ecom_marketplace::ensure_defaults(&mut tx)
            .await
            .map_err(ApiError::from_workflow)?;
        tx.commit().await.map_err(|_| ApiError::internal())?;
    }
    let login = LoginResult {
        access_token: result.access_token,
        refresh_token: result.refresh_token,
        user_id: result.user_id,
        session_id: result.session_id,
    };
    signed_in(&state, login).await
}

#[utoipa::path(
    post,
    path = "/api/v1/admin/auth/refresh",
    responses(
        (status = 200, description = "Session refreshed", body = AuthResponse),
        (status = 401, description = "Refresh token is invalid"),
        (status = 409, description = "Refresh is already in progress"),
    ),
    tag = "admin"
)]
pub async fn refresh(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let token = cookie_token(&headers).ok_or_else(ApiError::invalid_refresh_token)?;
    let login = ecom_identity::sessions::refresh(&state.db, &state.keys, token)
        .await
        .map_err(ApiError::from_identity)?;
    signed_in(&state, login).await
}

#[utoipa::path(
    post,
    path = "/api/v1/admin/auth/logout",
    responses((status = 204, description = "Signed out")),
    tag = "admin"
)]
pub async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let bearer = crate::middleware::bearer(&headers);
    ecom_identity::sessions::logout(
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
    get,
    path = "/api/v1/admin/dashboard_context",
    params(("X-Ecom-Store-Id" = String, Header, description = "Selected store")),
    responses((status = 200, description = "Store context for any member", body = DashboardContext)),
    tag = "admin"
)]
pub async fn dashboard_context(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<Json<DashboardContext>, ApiError> {
    let ctx = super::admin_tenant(&req)?;
    let tx = state.db.begin_read(&ctx).await.map_err(internal)?;
    let store = ecom_stores::store_context(&tx).await.map_err(internal)?;
    let store = store.ok_or_else(ApiError::not_found)?;
    let settings = ecom_stores::load_admin_store(&tx)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.rollback().await.map_err(internal)?;
    Ok(Json(DashboardContext {
        store_id: ctx.store_id().to_string(),
        name: store.name,
        timezone: settings.timezone,
        default_currency: store.default_currency,
        currencies: store.currencies,
        content_locale: store.content_locale,
        locales: store.locales,
        default_country: store.default_country,
    }))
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
    Extension(limit): Extension<crate::middleware::EmailLimit>,
    body: JsonBody<LoginRequest>,
) -> Result<Response, ApiError> {
    let Json(body) = body.map_err(|_| ApiError::validation())?;
    limit.charge(&body.email)?;
    let result = ecom_identity::login(&state.db, &state.keys, &body.email, &body.password)
        .await
        .map_err(ApiError::from_identity)?;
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
