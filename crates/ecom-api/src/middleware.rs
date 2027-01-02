use crate::error::ApiError;
use crate::routing::{Access, RouteSpec, Surface};
use crate::state::AppState;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use ecom_kernel::permissions::PermissionSet;
use ecom_kernel::{Db, PluginSnapshot, TenantContext, with_plugin_snapshot};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use std::net::IpAddr;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Public,
    /// Authenticated, with an optional tenant.
    Account,
    Tenant,
}

#[derive(Clone, Debug)]
pub struct RequestAuth {
    pub store_id: Option<Uuid>,
    pub seller_id: Option<Uuid>,
    pub user_id: Option<Uuid>,
    pub customer_id: Option<Uuid>,
    pub cart_token: Option<String>,
    #[allow(dead_code)]
    pub api_key_id: Option<Uuid>,
    pub server_side_key: bool,
    pub permissions: PermissionSet,
}

#[derive(Clone, Debug)]
pub struct LocaleContext {
    pub channel_id: Uuid,
    pub channel_code: String,
    pub market_id: Uuid,
    pub prices_hidden: bool,
    pub trade_access: bool,
    login_required: bool,
    trade_channel: bool,
}

pub async fn pipeline(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let auth_route = req
        .extensions()
        .get::<RouteSpec>()
        .is_some_and(|spec| spec.path.starts_with("/auth/"));
    let mut response = match run(state, req, next).await {
        Ok(response) => response,
        Err(err) => err.into_response(),
    };
    if auth_route {
        response.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
    }
    response
}

async fn run(state: AppState, mut req: Request, next: Next) -> Result<Response, ApiError> {
    let spec = req
        .extensions()
        .get::<RouteSpec>()
        .cloned()
        .ok_or_else(ApiError::internal)?;

    if matches!(spec.surface, Surface::Admin | Surface::Seller)
        && spec.method == "POST"
        && spec.path.starts_with("/auth/")
        && !trusted_origin(&state.settings, req.headers(), req.uri())
    {
        return Err(ApiError::origin_not_allowed());
    }

    // Authenticate → ResolveTenant → PluginSnapshot → RateLimit →
    // LoadPermissions → LocaleContext → Authorize → Idempotency.
    let mut auth = authenticate(&state, &spec, req.headers()).await?;
    resolve_tenant(&state, &spec, req.headers(), &mut auth).await?;
    let snapshot = state.kernel.plugins.snapshot();
    plugin_snapshot(&mut req, snapshot.clone());
    with_plugin_snapshot(snapshot, async move {
        let (req, ticket) = match rate_limit(&state, &spec, &auth, req)? {
            Ok(allowed) => allowed,
            Err(refused) => return Ok(refused),
        };
        let Some(ticket) = ticket else {
            return dispatch(state, spec, auth, req, next).await;
        };
        let limiter = state.limiter.clone();
        let response = dispatch(state, spec, auth, req, next)
            .await
            .unwrap_or_else(IntoResponse::into_response);
        Ok(ticket.settle(&limiter, response))
    })
    .await
}

async fn dispatch(
    state: AppState,
    spec: RouteSpec,
    mut auth: RequestAuth,
    mut req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    load_permissions(&state, &spec, &mut auth).await?;
    let locale = locale_context(&state, &spec, req.headers(), &auth).await?;
    if let Some(locale) = locale.clone() {
        req.extensions_mut().insert(locale);
    }
    authorize(&spec, &auth, locale.as_ref())?;

    let mutating = matches!(spec.method, "POST" | "PUT" | "PATCH" | "DELETE")
        && !((spec.surface == Surface::Store || spec.surface == Surface::Seller)
            && spec.path.starts_with("/auth/"));
    let idem_key = req
        .headers()
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned);
    let mut body_bytes = Vec::new();
    if spec.surface == Surface::Admin && spec.path == "/imports/upload" {
        // CSV uploads go straight to disk; idempotency fingerprints their digest.
        let store = auth.store_id.ok_or_else(ApiError::store_required)?;
        let (mut parts, body) = req.into_parts();
        let (staged, digest) = crate::surfaces::admin::imports::stage(
            &state,
            store,
            &parts.headers,
            body,
            spec.body_limit,
        )
        .await?;
        body_bytes = digest;
        parts.extensions.insert(staged);
        req = Request::from_parts(parts, axum::body::Body::empty());
    } else if !matches!(spec.method, "GET" | "HEAD") {
        let (parts, body) = req.into_parts();
        let private = spec.body_limit == crate::routing::UPLOAD_BODY_LIMIT
            && parts
                .uri
                .query()
                .is_some_and(|q| q.split('&').any(|pair| pair == "visibility=private"));
        let limit = if private {
            crate::routing::PRIVATE_UPLOAD_BODY_LIMIT
        } else {
            spec.body_limit
        };
        body_bytes = axum::body::to_bytes(body, limit)
            .await
            .map_err(|_| ApiError::request_too_large())?
            .to_vec();
        req = Request::from_parts(parts, axum::body::Body::from(body_bytes.clone()));
    }

    let mut idem = None;
    let upload = spec.surface == Surface::Admin && spec.path == "/files";
    if mutating && !upload && !spec.path.starts_with("/auth/") {
        if let Some(key) = idem_key {
            if !crate::idempotency::key_is_valid(&key) {
                return Err(ApiError::invalid_idempotency_key());
            }
            let identity = crate::idempotency::caller_identity(&spec, &auth, req.headers())?;
            let path = req.uri().path().to_string();
            let query = req.uri().query().unwrap_or("").to_string();
            let fingerprint =
                crate::idempotency::fingerprint(req.method(), &path, &query, &body_bytes);
            idem = Some((key, fingerprint, identity, auth.clone()));
        }
    }

    req.extensions_mut().insert(auth.clone());
    if !mutating {
        let response = next.run(req).await;
        return hide_store_prices(locale.as_ref(), &auth, response).await;
    }
    // Detached so a client disconnect cannot drop a claim, a write or its stored response.
    // Task-local storage does not follow the spawn, so the request snapshot is cloned in.
    let snapshot = req
        .extensions()
        .get::<PluginSnapshot>()
        .cloned()
        .unwrap_or_else(|| state.kernel.plugins.snapshot());
    tokio::spawn(with_plugin_snapshot(snapshot, async move {
        let mut claim = None;
        if let Some((key, fingerprint, identity, auth)) = idem {
            match crate::idempotency::claim(&state, &spec, &auth, &key, &fingerprint, &identity)
                .await?
            {
                crate::idempotency::ClaimOutcome::Replay(response) => {
                    return hide_store_prices(locale.as_ref(), &auth, response).await;
                }
                crate::idempotency::ClaimOutcome::Proceed(found) => {
                    req.extensions_mut().insert(found.clone());
                    claim = Some(found);
                }
            }
        }
        let response = hide_store_prices(locale.as_ref(), &auth, next.run(req).await).await?;
        let Some(claim) = claim else {
            return Ok(response);
        };
        let status = response.status();
        let headers = response.headers().clone();
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, 2 * 1024 * 1024)
            .await
            .map_err(|_| ApiError::internal())?;
        crate::idempotency::finish(&state, &claim, status, &headers, &bytes).await?;
        Ok(Response::from_parts(parts, axum::body::Body::from(bytes)))
    }))
    .await
    .map_err(|_| ApiError::internal())?
}

fn trusted_origin(
    settings: &crate::state::ServerSettings,
    headers: &HeaderMap,
    uri: &axum::http::Uri,
) -> bool {
    let Some(origin) = headers.get(axum::http::header::ORIGIN) else {
        return !headers.contains_key("sec-fetch-site");
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    if let Some((scheme, rest)) = settings.public_url.split_once("://") {
        let authority = rest.split('/').next().unwrap_or_default();
        if origin.eq_ignore_ascii_case(&format!("{scheme}://{authority}")) {
            return true;
        }
    }
    if !settings.development {
        return false;
    }
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|host| host.to_str().ok())
        .or_else(|| uri.authority().map(|authority| authority.as_str()));
    match (origin.split_once("://"), host) {
        (Some(("http" | "https", authority)), Some(host)) => {
            !authority.is_empty() && authority.eq_ignore_ascii_case(host)
        }
        _ => false,
    }
}

async fn authenticate(
    state: &AppState,
    spec: &RouteSpec,
    headers: &HeaderMap,
) -> Result<RequestAuth, ApiError> {
    if spec.group == Group::Public {
        return Ok(RequestAuth {
            store_id: None,
            seller_id: None,
            user_id: None,
            customer_id: None,
            cart_token: None,
            api_key_id: None,
            server_side_key: false,
            permissions: PermissionSet::new(),
        });
    }
    match spec.surface {
        // Refresh and logout are how a client replaces or ends an expired session.
        Surface::Store => {
            authenticate_store(
                state,
                headers,
                matches!(spec.path, "/auth/refresh" | "/auth/logout"),
            )
            .await
        }
        Surface::Admin => authenticate_admin(state, headers).await,
        Surface::Seller => authenticate_seller(state, headers).await,
    }
}

async fn authenticate_store(
    state: &AppState,
    headers: &HeaderMap,
    stale_ok: bool,
) -> Result<RequestAuth, ApiError> {
    let token = publishable_key(headers).ok_or_else(ApiError::authentication_required)?;
    let digest = state.keys.digest(&token);
    let resolved = ecom_db::system::resolve_api_key(
        state.db.pool().conn(),
        state.db.pool().dialect(),
        &digest,
    )
    .await
    .map_err(|_| ApiError::internal())?;
    let Some((store_id, api_key_id)) = resolved else {
        return Err(ApiError::invalid_api_key());
    };
    let ctx = TenantContext::new(store_id, format!("api_key:{api_key_id}"));
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let key = key_is_publishable(&tx, api_key_id).await?;
    tx.rollback().await.map_err(|_| ApiError::internal())?;
    let Some(server_side_key) = key else {
        return Err(ApiError::invalid_api_key());
    };
    let mut customer_id = None;
    if let Some(token) = bearer(headers).filter(|token| !token.starts_with("pk_") && !stale_ok) {
        let claims = state
            .keys
            .verify_access(&token, "store_api")
            .map_err(|_| ApiError::invalid_token())?;
        ecom_identity::session_live(&state.db, store_id, claims.sub, claims.sid, claims.cv)
            .await
            .map_err(|_| ApiError::invalid_token())?;
        customer_id = Some(claims.sub);
    }
    Ok(RequestAuth {
        store_id: Some(store_id),
        seller_id: None,
        user_id: None,
        customer_id,
        cart_token: crate::idempotency::cart_token(headers),
        api_key_id: Some(api_key_id),
        server_side_key,
        permissions: PermissionSet::new(),
    })
}

async fn authenticate_admin(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<RequestAuth, ApiError> {
    let token = bearer(headers).ok_or_else(ApiError::authentication_required)?;
    if token.starts_with("sk_") {
        return authenticate_admin_secret(state, &token).await;
    }
    let claims = state
        .keys
        .verify_access(&token, "admin_api")
        .map_err(|_| ApiError::invalid_token())?;
    session_is_live(&state.db, claims.sid, claims.sub, claims.cv, "admin").await?;
    Ok(RequestAuth {
        store_id: None,
        seller_id: None,
        user_id: Some(claims.sub),
        customer_id: None,
        cart_token: None,
        api_key_id: None,
        server_side_key: false,
        permissions: PermissionSet::new(),
    })
}

async fn authenticate_seller(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<RequestAuth, ApiError> {
    let token = bearer(headers).ok_or_else(ApiError::authentication_required)?;
    let claims = state
        .keys
        .verify_access(&token, "seller_api")
        .map_err(|_| ApiError::invalid_token())?;
    session_is_live(&state.db, claims.sid, claims.sub, claims.cv, "seller").await?;
    Ok(RequestAuth {
        store_id: None,
        seller_id: None,
        user_id: Some(claims.sub),
        customer_id: None,
        cart_token: None,
        api_key_id: None,
        server_side_key: false,
        permissions: PermissionSet::new(),
    })
}

async fn authenticate_admin_secret(state: &AppState, token: &str) -> Result<RequestAuth, ApiError> {
    let digest = state.keys.digest(token);
    let resolved = ecom_db::system::resolve_api_key(
        state.db.pool().conn(),
        state.db.pool().dialect(),
        &digest,
    )
    .await
    .map_err(|_| ApiError::internal())?;
    let Some((store_id, api_key_id)) = resolved else {
        return Err(ApiError::invalid_api_key());
    };
    let ctx = TenantContext::new(store_id, format!("api_key:{api_key_id}"));
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let secret_ok = key_is_secret(&tx, api_key_id).await?;
    tx.rollback().await.map_err(|_| ApiError::internal())?;
    if !secret_ok {
        return Err(ApiError::invalid_api_key());
    }
    Ok(RequestAuth {
        store_id: Some(store_id),
        seller_id: None,
        user_id: None,
        customer_id: None,
        cart_token: None,
        api_key_id: Some(api_key_id),
        server_side_key: false,
        permissions: PermissionSet::new(),
    })
}

async fn resolve_tenant(
    state: &AppState,
    spec: &RouteSpec,
    headers: &HeaderMap,
    auth: &mut RequestAuth,
) -> Result<(), ApiError> {
    if spec.group == Group::Public {
        return Ok(());
    }
    match spec.surface {
        Surface::Store => {
            if auth.store_id.is_none() {
                return Err(ApiError::authentication_required());
            }
            Ok(())
        }
        Surface::Admin => {
            if spec.group == Group::Account && !headers.contains_key("x-ecom-store-id") {
                return Ok(());
            }
            if auth.api_key_id.is_some() {
                let key_store = auth.store_id.ok_or_else(ApiError::invalid_api_key)?;
                if let Some(header_store) = store_header(headers) {
                    if header_store != key_store {
                        return Err(ApiError::new(
                            StatusCode::FORBIDDEN,
                            "store_mismatch",
                            "Secret key does not belong to this store",
                        ));
                    }
                }
                auth.store_id = Some(key_store);
                return Ok(());
            }
            let store_id = store_header(headers).ok_or_else(ApiError::store_required)?;
            let user_id = auth.user_id.ok_or_else(ApiError::authentication_required)?;
            let stores = ecom_identity::sellers::staff_stores(&state.db, user_id)
                .await
                .map_err(|_| ApiError::internal())?;
            if !stores.contains(&store_id) {
                return Err(ApiError::access_denied());
            }
            auth.store_id = Some(store_id);
            Ok(())
        }
        Surface::Seller => {
            if spec.group == Group::Account && !headers.contains_key("x-ecom-seller-id") {
                return Ok(());
            }
            let seller_id = seller_header(headers).ok_or_else(ApiError::seller_required)?;
            let user_id = auth.user_id.ok_or_else(ApiError::authentication_required)?;
            let memberships = ecom_identity::sellers::seller_memberships(&state.db, user_id)
                .await
                .map_err(|_| ApiError::internal())?;
            let Some(member) = memberships.into_iter().find(|m| m.seller_id == seller_id) else {
                return Err(ApiError::access_denied());
            };
            auth.store_id = Some(member.store_id);
            auth.seller_id = Some(member.seller_id);
            Ok(())
        }
    }
}

fn plugin_snapshot(req: &mut Request, snapshot: PluginSnapshot) {
    req.extensions_mut().insert(snapshot);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RouteClass {
    Login,
    Register,
    Refresh,
    ResetRequest,
    ResetComplete,
    DiscountCode,
    Webhook,
}

impl RouteClass {
    fn of(spec: &RouteSpec) -> Option<Self> {
        if spec.method != "POST" {
            return None;
        }
        Some(match spec.path {
            "/auth/login" => Self::Login,
            "/auth/register" => Self::Register,
            "/auth/refresh" => Self::Refresh,
            "/auth/password_resets" => Self::ResetRequest,
            "/auth/password_resets/complete" => Self::ResetComplete,
            "/carts/{id}/discount_codes" if spec.surface == Surface::Store => Self::DiscountCode,
            _ => return None,
        })
    }

    fn per_minute(self) -> u32 {
        match self {
            Self::Register | Self::ResetRequest => 3,
            Self::Login | Self::ResetComplete => 5,
            Self::DiscountCode => 20,
            Self::Refresh => 30,
            Self::Webhook => 600,
        }
    }

    /// Credential checks charge only failures, so repeated valid sign-ins stay allowed.
    fn refunds_success(self) -> bool {
        !matches!(self, Self::Register | Self::ResetRequest | Self::Webhook)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Client {
    Address(IpAddr),
    Digest([u8; 32]),
    Key(Uuid),
    Endpoint(Uuid),
}

impl Client {
    fn digest(value: &str) -> Self {
        use sha2::{Digest, Sha256};
        Self::Digest(Sha256::digest(value.as_bytes()).into())
    }
}

/// A server-side key may spread this many clients' worth of attempts across buyer addresses.
const KEY_CEILING: u32 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Bucket {
    store: Option<Uuid>,
    class: RouteClass,
    client: Client,
}

impl Bucket {
    fn limit(&self) -> u32 {
        match self.client {
            Client::Key(_) => self.class.per_minute() * KEY_CEILING,
            _ => self.class.per_minute(),
        }
    }

    fn interval(&self) -> Duration {
        Duration::from_secs(60) / self.limit()
    }
}

const MAX_BUCKETS: usize = 10_000;

#[derive(Clone, Copy)]
struct Entry {
    tat: Instant,
    /// Changes whenever the bucket starts over, so a late refund cannot touch newer charges.
    epoch: u64,
}

#[derive(Default)]
struct Table {
    buckets: std::collections::HashMap<Bucket, Entry>,
    epoch: u64,
}

/// In-process GCRA limiter holding each bucket's theoretical arrival time.
#[derive(Default)]
pub struct RateLimiter {
    table: std::sync::Mutex<Table>,
}

struct Decision {
    allowed: bool,
    limit: u32,
    remaining: u32,
    reset_after: Duration,
    interval: Duration,
}

struct Charge {
    bucket: Bucket,
    epoch: u64,
}

impl RateLimiter {
    fn lock(&self) -> std::sync::MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Charges every bucket or none.
    fn check(&self, buckets: &[Bucket], now: Instant) -> (Decision, Vec<Charge>) {
        let mut guard = self.lock();
        let table = &mut *guard;
        let mut decision: Option<Decision> = None;
        for bucket in buckets {
            let interval = bucket.interval();
            let tolerance = interval * (bucket.limit() - 1);
            let tat = table.buckets.get(bucket).map_or(now, |e| e.tat.max(now));
            let ahead = tat - now;
            if ahead > tolerance {
                let refused = Decision {
                    allowed: false,
                    limit: bucket.limit(),
                    remaining: 0,
                    reset_after: ahead - tolerance,
                    interval,
                };
                return (refused, Vec::new());
            }
            let used = ahead + interval;
            let left = (tolerance + interval).saturating_sub(used);
            let remaining = (left.as_nanos() / interval.as_nanos()) as u32;
            if decision.as_ref().is_none_or(|d| remaining < d.remaining) {
                decision = Some(Decision {
                    allowed: true,
                    limit: bucket.limit(),
                    remaining,
                    reset_after: used,
                    interval,
                });
            }
        }
        let mut charges = Vec::with_capacity(buckets.len());
        for bucket in buckets {
            let map = &mut table.buckets;
            if !map.contains_key(bucket) && map.len() >= MAX_BUCKETS {
                map.retain(|_, e| e.tat > now);
                if map.len() >= MAX_BUCKETS {
                    // Drop the least loaded quarter at once so a full table is not rescanned per insert.
                    let mut times: Vec<Instant> = map.values().map(|e| e.tat).collect();
                    let cut = *times.select_nth_unstable(MAX_BUCKETS / 4).1;
                    map.retain(|_, e| e.tat > cut);
                }
            }
            let entry = match map.get(bucket) {
                Some(e) if e.tat > now => Entry {
                    tat: e.tat + bucket.interval(),
                    epoch: e.epoch,
                },
                _ => {
                    table.epoch += 1;
                    Entry {
                        tat: now + bucket.interval(),
                        epoch: table.epoch,
                    }
                }
            };
            map.insert(*bucket, entry);
            charges.push(Charge {
                bucket: *bucket,
                epoch: entry.epoch,
            });
        }
        (decision.expect("at least one bucket"), charges)
    }

    fn refund(&self, charges: &[Charge]) {
        let mut table = self.lock();
        for charge in charges {
            if let Some(entry) = table.buckets.get_mut(&charge.bucket)
                && entry.epoch == charge.epoch
            {
                entry.tat = entry
                    .tat
                    .checked_sub(charge.bucket.interval())
                    .unwrap_or(entry.tat);
            }
        }
    }
}

/// Charges one inbound webhook against a resolved endpoint. Call it only after the endpoint is found.
pub fn limit_webhook(state: &AppState, store_id: Uuid, endpoint_id: Uuid) -> Result<(), Response> {
    let bucket = Bucket {
        store: Some(store_id),
        class: RouteClass::Webhook,
        client: Client::Endpoint(endpoint_id),
    };
    let (decision, _) = state.limiter.check(&[bucket], Instant::now());
    if decision.allowed {
        Ok(())
    } else {
        Err(refusal(&decision))
    }
}

/// Charges one webhook for an unknown endpoint against the client address.
pub fn limit_unknown_webhook(state: &AppState, req: &Request) -> Result<(), Response> {
    let bucket = Bucket {
        store: None,
        class: RouteClass::Webhook,
        client: Client::Address(client_address(req, &state.settings.trusted_proxies)),
    };
    let (decision, _) = state.limiter.check(&[bucket], Instant::now());
    if decision.allowed {
        Ok(())
    } else {
        Err(refusal(&decision))
    }
}

/// The per-email limit of a login or reset request. Handlers charge it with the email they parsed,
/// and the pipeline refunds it with the address charge when the response succeeds.
#[derive(Clone)]
pub struct EmailLimit {
    limiter: std::sync::Arc<RateLimiter>,
    store: Option<Uuid>,
    class: RouteClass,
    charged: std::sync::Arc<std::sync::Mutex<Option<(Decision, Vec<Charge>)>>>,
}

impl EmailLimit {
    pub fn charge(&self, email: &str) -> Result<(), ApiError> {
        let bucket = Bucket {
            store: self.store,
            class: self.class,
            client: Client::digest(&email.trim().to_ascii_lowercase()),
        };
        let (decision, charges) = self.limiter.check(&[bucket], Instant::now());
        let allowed = decision.allowed;
        *self.charged.lock().unwrap_or_else(|e| e.into_inner()) = Some((decision, charges));
        if allowed {
            Ok(())
        } else {
            Err(ApiError::rate_limit_exceeded())
        }
    }
}

struct Ticket {
    class: RouteClass,
    charges: Vec<Charge>,
    decision: Decision,
    email: Option<EmailLimit>,
}

impl Ticket {
    fn settle(mut self, limiter: &RateLimiter, mut response: Response) -> Response {
        let mut decision = self.decision;
        if let Some(email) = self.email
            && let Some((charged, charges)) = email
                .charged
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
        {
            if !charged.allowed {
                limit_headers(&charged, response.headers_mut());
                return response;
            }
            if charged.remaining < decision.remaining {
                decision = charged;
            }
            self.charges.extend(charges);
        }
        if self.class.refunds_success() && response.status().is_success() {
            limiter.refund(&self.charges);
            decision.remaining += 1;
            decision.reset_after = decision.reset_after.saturating_sub(decision.interval);
        }
        limit_headers(&decision, response.headers_mut());
        response
    }
}

fn refusal(decision: &Decision) -> Response {
    let mut refused = ApiError::rate_limit_exceeded().into_response();
    limit_headers(decision, refused.headers_mut());
    refused
}

fn limit_headers(decision: &Decision, headers: &mut HeaderMap) {
    let reset = decision.reset_after.as_secs_f64().ceil() as u64;
    headers.insert("ratelimit-limit", decision.limit.into());
    headers.insert("ratelimit-remaining", decision.remaining.into());
    headers.insert("ratelimit-reset", reset.into());
    if !decision.allowed {
        headers.insert(axum::http::header::RETRY_AFTER, reset.max(1).into());
    }
}

/// An address or CIDR range whose `X-Forwarded-For` the server believes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrustedProxy {
    network: IpAddr,
    prefix: u8,
}

impl std::str::FromStr for TrustedProxy {
    type Err = ();

    fn from_str(raw: &str) -> Result<Self, ()> {
        let (address, prefix) = match raw.trim().split_once('/') {
            Some((address, prefix)) => (address, Some(prefix)),
            None => (raw.trim(), None),
        };
        let address: IpAddr = address.parse().map_err(|_| ())?;
        let bits = if address.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            Some(prefix) => prefix.parse::<u8>().ok().filter(|p| *p <= bits).ok_or(())?,
            None => bits,
        };
        Ok(Self {
            network: address,
            prefix,
        })
    }
}

impl TrustedProxy {
    fn contains(&self, ip: IpAddr) -> bool {
        let same = |a: u128, b: u128, bits: u32| {
            let shift = bits - u32::from(self.prefix);
            a.checked_shr(shift).unwrap_or(0) == b.checked_shr(shift).unwrap_or(0)
        };
        match (self.network, ip) {
            (IpAddr::V4(net), ip) => match ip.to_canonical() {
                IpAddr::V4(ip) => same(u32::from(net).into(), u32::from(ip).into(), 32),
                IpAddr::V6(_) => false,
            },
            (IpAddr::V6(net), IpAddr::V6(ip)) => same(net.into(), ip.into(), 128),
            (IpAddr::V6(net), IpAddr::V4(ip)) => {
                net.to_ipv4_mapped().is_some() && same(net.into(), ip.to_ipv6_mapped().into(), 128)
            }
        }
    }
}

fn grouped(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) & !u128::from(u64::MAX)).into()),
        v4 => v4,
    }
}

fn client_address(req: &Request, proxies: &[TrustedProxy]) -> IpAddr {
    let Some(info) = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
    else {
        return IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED);
    };
    let trusted = |ip: IpAddr| proxies.iter().any(|proxy| proxy.contains(ip));
    let mut client = info.0.ip();
    if trusted(client) {
        let hops: Vec<&[u8]> = req
            .headers()
            .get_all("x-forwarded-for")
            .iter()
            .flat_map(|value| value.as_bytes().split(|b| *b == b','))
            .collect();
        for hop in hops.into_iter().rev() {
            let Some(ip) = std::str::from_utf8(hop)
                .ok()
                .and_then(|hop| hop.trim().parse::<IpAddr>().ok())
            else {
                break;
            };
            client = ip;
            if !trusted(ip) {
                break;
            }
        }
    }
    grouped(client)
}

/// The shopper address a server-side Store key forwards.
fn buyer_address(
    auth: &RequestAuth,
    headers: &HeaderMap,
) -> Result<Option<(Uuid, IpAddr)>, ApiError> {
    let Some(key_id) = auth.api_key_id.filter(|_| auth.server_side_key) else {
        return Ok(None);
    };
    if !headers.contains_key("x-ecom-buyer-ip") {
        return Ok(None);
    }
    let mut values = headers.get_all("x-ecom-buyer-ip").iter();
    let ip = values
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<IpAddr>().ok())
        .filter(|_| values.next().is_none())
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid_buyer_ip",
                "X-Ecom-Buyer-IP is invalid",
            )
        })?;
    Ok(Some((key_id, grouped(ip))))
}

fn rate_limit(
    state: &AppState,
    spec: &RouteSpec,
    auth: &RequestAuth,
    mut req: Request,
) -> Result<Result<(Request, Option<Ticket>), Response>, ApiError> {
    let buyer = buyer_address(auth, req.headers())?;
    let Some(class) = RouteClass::of(spec) else {
        return Ok(Ok((req, None)));
    };
    let bucket = |client| Bucket {
        store: auth.store_id,
        class,
        client,
    };
    let buckets = match buyer {
        Some((key_id, ip)) => vec![bucket(Client::Address(ip)), bucket(Client::Key(key_id))],
        None => vec![bucket(Client::Address(client_address(
            &req,
            &state.settings.trusted_proxies,
        )))],
    };
    let (decision, charges) = state.limiter.check(&buckets, Instant::now());
    if !decision.allowed {
        return Ok(Err(refusal(&decision)));
    }
    let email = matches!(class, RouteClass::Login | RouteClass::ResetRequest).then(|| EmailLimit {
        limiter: state.limiter.clone(),
        store: auth.store_id,
        class,
        charged: Default::default(),
    });
    if let Some(email) = &email {
        req.extensions_mut().insert(email.clone());
    }
    Ok(Ok((
        req,
        Some(Ticket {
            class,
            charges,
            decision,
            email,
        }),
    )))
}

async fn load_permissions(
    state: &AppState,
    spec: &RouteSpec,
    auth: &mut RequestAuth,
) -> Result<(), ApiError> {
    if spec.group == Group::Public || !matches!(spec.surface, Surface::Admin | Surface::Seller) {
        return Ok(());
    }
    if spec.group == Group::Account && auth.store_id.is_none() {
        return Ok(());
    }
    if spec.surface == Surface::Seller {
        let store_id = auth.store_id.ok_or_else(ApiError::seller_required)?;
        let seller_id = auth.seller_id.ok_or_else(ApiError::seller_required)?;
        let user_id = auth.user_id.ok_or_else(ApiError::authentication_required)?;
        let ctx = TenantContext::new(store_id, format!("user:{user_id}"));
        let tx = state
            .db
            .begin_read(&ctx)
            .await
            .map_err(|_| ApiError::internal())?;
        let set = load_seller_permissions(&tx, user_id, seller_id).await?;
        tx.rollback().await.map_err(|_| ApiError::internal())?;
        auth.permissions = set;
        return Ok(());
    }
    let store_id = auth.store_id.ok_or_else(ApiError::store_required)?;
    if let Some(api_key_id) = auth.api_key_id {
        let ctx = TenantContext::new(store_id, format!("api_key:{api_key_id}"));
        let tx = state
            .db
            .begin_read(&ctx)
            .await
            .map_err(|_| ApiError::internal())?;
        let set = load_secret_scopes(&tx, api_key_id).await?;
        tx.rollback().await.map_err(|_| ApiError::internal())?;
        auth.permissions = set;
        return Ok(());
    }
    let user_id = auth.user_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, format!("user:{user_id}"));
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let (mut set, owner) = load_store_permissions(&tx, user_id).await?;
    tx.rollback().await.map_err(|_| ApiError::internal())?;
    // The owner receives every enabled plugin key. Other staff keep only the plugin keys on their roles.
    if owner {
        for key in state.kernel.plugins.admin_plugin_permissions(&ctx).await {
            set.insert(&key);
        }
    }
    auth.permissions = set;
    Ok(())
}

async fn load_secret_scopes(
    tx: &ecom_kernel::Tx,
    api_key_id: Uuid,
) -> Result<PermissionSet, ApiError> {
    // scopes is jsonb on PostgreSQL; read it as text the same way role permissions are read.
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT kind, status, scopes::text AS scopes FROM api_keys \
             WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT kind, status, scopes FROM api_keys WHERE store_id = ? AND id = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), api_key_id),
            ],
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    let Some(row) = row else {
        return Err(ApiError::invalid_api_key());
    };
    let kind: String = row.try_get("", "kind").map_err(|_| ApiError::internal())?;
    let status: String = row
        .try_get("", "status")
        .map_err(|_| ApiError::internal())?;
    if kind != "secret" || status != "active" {
        return Err(ApiError::invalid_api_key());
    }
    let raw: String = row
        .try_get("", "scopes")
        .map_err(|_| ApiError::internal())?;
    let keys: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
    let mut set = PermissionSet::new();
    for key in keys {
        set.insert(&key);
    }
    Ok(set)
}

async fn load_store_permissions(
    tx: &ecom_kernel::Tx,
    user_id: Uuid,
) -> Result<(PermissionSet, bool), ApiError> {
    // Identity's permissions column is jsonb on PostgreSQL; read it as text here.
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT r.permissions::text AS permissions, r.is_owner FROM roles r \
             JOIN role_assignments a ON a.store_id = r.store_id AND a.role_id = r.id \
             WHERE a.store_id = $1::uuid AND a.user_id = $2::uuid AND r.audience = 'store'"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT r.permissions, r.is_owner FROM roles r \
             JOIN role_assignments a ON a.store_id = r.store_id AND a.role_id = r.id \
             WHERE a.store_id = ? AND a.user_id = ? AND r.audience = 'store'"
        }
    };
    let rows = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), user_id),
            ],
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    let mut set = PermissionSet::new();
    let mut owner = false;
    for row in rows {
        let is_owner = match tx.dialect() {
            ecom_db::Dialect::Postgres => row
                .try_get::<bool>("", "is_owner")
                .map_err(|_| ApiError::internal())?,
            ecom_db::Dialect::Sqlite => {
                let n: i32 = row
                    .try_get("", "is_owner")
                    .map_err(|_| ApiError::internal())?;
                n != 0
            }
        };
        if is_owner {
            owner = true;
            set = ecom_kernel::permissions::admin_role_permissions();
            continue;
        }
        let raw: String = row
            .try_get("", "permissions")
            .map_err(|_| ApiError::internal())?;
        let keys: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
        for key in keys {
            set.insert(&key);
        }
    }
    Ok((set, owner))
}

async fn locale_context(
    state: &AppState,
    spec: &RouteSpec,
    headers: &HeaderMap,
    auth: &RequestAuth,
) -> Result<Option<LocaleContext>, ApiError> {
    if spec.group == Group::Public || spec.surface != Surface::Store {
        return Ok(None);
    }
    let store_id = auth
        .store_id
        .ok_or_else(ApiError::authentication_required)?;
    let api_key_id = auth.api_key_id.ok_or_else(ApiError::invalid_api_key)?;
    let ctx = TenantContext::new(store_id, format!("api_key:{api_key_id}"));
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let bound = bound_channel(&tx, api_key_id).await?;
    let channels = load_channels(&tx).await?;
    let market_id = default_market(&tx).await?;
    let header = channel_header(headers);
    let channel_id = ecom_stores::resolve_channel(&channels, bound, header.as_deref()).map_err(
        |err| match err {
            ecom_stores::ChannelError::Mismatch => ApiError::channel_mismatch(),
            ecom_stores::ChannelError::NotFound => ApiError::channel_not_found(),
            ecom_stores::ChannelError::Inactive => ApiError::channel_inactive(),
        },
    )?;
    let gate = ecom_stores::load_gate(&tx, channel_id)
        .await
        .map_err(|_| ApiError::internal())?;
    let trade = match auth.customer_id {
        Some(customer) => ecom_stores::trade_access(&tx, channel_id, customer)
            .await
            .map_err(|_| ApiError::internal())?,
        None => false,
    };
    tx.rollback().await.map_err(|_| ApiError::internal())?;
    let channel_code = channels
        .iter()
        .find(|channel| channel.id == channel_id)
        .map(|channel| channel.code.clone())
        .unwrap_or_default();
    let trade_channel = gate.kind == "trade";
    let signed_in = auth.customer_id.is_some();
    let sees_prices = match gate.access {
        ecom_stores::StorefrontAccess::Public => true,
        ecom_stores::StorefrontAccess::LoginRequired => signed_in && (!trade_channel || trade),
        ecom_stores::StorefrontAccess::PricesHidden => signed_in && (!trade_channel || trade),
    };
    Ok(Some(LocaleContext {
        channel_id,
        channel_code,
        market_id,
        prices_hidden: !sees_prices,
        trade_access: trade,
        login_required: gate.access == ecom_stores::StorefrontAccess::LoginRequired,
        trade_channel,
    }))
}

async fn default_market(tx: &ecom_kernel::Tx) -> Result<Uuid, ApiError> {
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT id FROM markets WHERE store_id = $1::uuid AND is_default AND deleted_at IS NULL"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT id FROM markets WHERE store_id = ? AND is_default = 1 AND deleted_at IS NULL"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [uuid_val(tx.dialect(), tx.store_id())],
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    let Some(row) = row else {
        return Err(ApiError::internal());
    };
    uuid_req(&row, "id")
}

fn channel_header(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-ecom-channel")
        .map(|value| value.to_str().unwrap_or("").to_string())
}

async fn bound_channel(tx: &ecom_kernel::Tx, api_key_id: Uuid) -> Result<Option<Uuid>, ApiError> {
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT channel_id FROM api_keys WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        ecom_db::Dialect::Sqlite => "SELECT channel_id FROM api_keys WHERE store_id = ? AND id = ?",
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), api_key_id),
            ],
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    let Some(row) = row else {
        return Err(ApiError::invalid_api_key());
    };
    uuid_opt(&row, "channel_id")
}

async fn load_channels(tx: &ecom_kernel::Tx) -> Result<Vec<ecom_stores::ChannelRef>, ApiError> {
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT id, code, active, is_default FROM channels \
             WHERE store_id = $1::uuid AND deleted_at IS NULL"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT id, code, active, is_default FROM channels \
             WHERE store_id = ? AND deleted_at IS NULL"
        }
    };
    let rows = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [uuid_val(tx.dialect(), tx.store_id())],
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    let mut channels = Vec::new();
    for row in rows {
        channels.push(ecom_stores::ChannelRef {
            id: uuid_req(&row, "id")?,
            code: row.try_get("", "code").map_err(|_| ApiError::internal())?,
            active: flag(&row, "active")?,
            is_default: flag(&row, "is_default")?,
        });
    }
    Ok(channels)
}

fn uuid_req(row: &sea_orm::QueryResult, col: &str) -> Result<Uuid, ApiError> {
    uuid_opt(row, col)?.ok_or_else(ApiError::internal)
}

fn uuid_opt(row: &sea_orm::QueryResult, col: &str) -> Result<Option<Uuid>, ApiError> {
    if let Ok(id) = row.try_get::<Uuid>("", col) {
        return Ok(Some(id));
    }
    if let Ok(raw) = row.try_get::<String>("", col) {
        return Uuid::parse_str(&raw)
            .map(Some)
            .map_err(|_| ApiError::internal());
    }
    if let Ok(bytes) = row.try_get::<Vec<u8>>("", col) {
        return Uuid::from_slice(&bytes)
            .map(Some)
            .map_err(|_| ApiError::internal());
    }
    if row
        .try_get::<Option<Uuid>>("", col)
        .ok()
        .flatten()
        .is_none()
        && row
            .try_get::<Option<String>>("", col)
            .ok()
            .flatten()
            .is_none()
        && row
            .try_get::<Option<Vec<u8>>>("", col)
            .ok()
            .flatten()
            .is_none()
    {
        return Ok(None);
    }
    Err(ApiError::internal())
}

fn flag(row: &sea_orm::QueryResult, col: &str) -> Result<bool, ApiError> {
    if let Ok(value) = row.try_get::<bool>("", col) {
        return Ok(value);
    }
    if let Ok(value) = row.try_get::<i32>("", col) {
        return Ok(value != 0);
    }
    if let Ok(value) = row.try_get::<i64>("", col) {
        return Ok(value != 0);
    }
    Err(ApiError::internal())
}

fn authorize(
    spec: &RouteSpec,
    auth: &RequestAuth,
    locale: Option<&LocaleContext>,
) -> Result<(), ApiError> {
    match &spec.access {
        Access::Public => Ok(()),
        Access::Authenticated => {
            if auth.user_id.is_some()
                || (spec.surface == Surface::Admin && auth.api_key_id.is_some())
            {
                Ok(())
            } else {
                Err(ApiError::authentication_required())
            }
        }
        Access::Storefront => {
            if auth.store_id.is_some() {
                Ok(())
            } else {
                Err(ApiError::authentication_required())
            }
        }
        Access::Customer => {
            if auth.customer_id.is_some() {
                Ok(())
            } else {
                Err(ApiError::authentication_required())
            }
        }
        Access::Purchase => {
            if auth.store_id.is_some() {
                Ok(())
            } else {
                Err(ApiError::authentication_required())
            }
        }
        Access::Permission(key) => auth
            .permissions
            .require(key)
            .map_err(|_| ApiError::access_denied()),
        Access::AnyPermission(keys) => {
            let held = keys.iter().any(|key| {
                auth.permissions
                    .contains(&ecom_kernel::permissions::PermissionKey::from_static(key))
            });
            if held {
                Ok(())
            } else {
                Err(ApiError::access_denied())
            }
        }
    }?;
    gate_storefront(spec, auth, locale)
}

fn gate_storefront(
    spec: &RouteSpec,
    auth: &RequestAuth,
    locale: Option<&LocaleContext>,
) -> Result<(), ApiError> {
    if spec.surface != Surface::Store {
        return Ok(());
    }
    let Some(locale) = locale else {
        return Ok(());
    };
    if !locale.login_required {
        return Ok(());
    }
    if auth.customer_id.is_none() && !pre_login(spec.path) {
        return Err(ApiError::authentication_required());
    }
    if locale.trade_channel
        && auth.customer_id.is_some()
        && !locale.trade_access
        && catalog_or_purchase(spec)
    {
        return Err(ApiError::trade_access_required());
    }
    Ok(())
}

fn pre_login(path: &str) -> bool {
    path == "/"
        || path == "/store"
        || path.starts_with("/auth/")
        || path.starts_with("/digital_links/")
}

fn catalog_or_purchase(spec: &RouteSpec) -> bool {
    matches!(spec.access, Access::Purchase)
        || spec.path.starts_with("/products")
        || spec.path.starts_with("/categories")
        || spec.path.starts_with("/carts")
        || spec.path.starts_with("/orders")
        || spec.path.starts_with("/delivery_methods")
}

async fn hide_store_prices(
    locale: Option<&LocaleContext>,
    auth: &RequestAuth,
    mut response: Response,
) -> Result<Response, ApiError> {
    let hide = locale.is_some_and(|locale| locale.prices_hidden);
    let private = hide || auth.customer_id.is_some();
    if private {
        response.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("private, no-store"),
        );
    }
    if !hide {
        return Ok(response);
    }
    let json = response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("application/json"));
    if !json {
        return Ok(response);
    }
    let (mut parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, 2 * 1024 * 1024)
        .await
        .map_err(|_| ApiError::internal())?;
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Ok(Response::from_parts(parts, axum::body::Body::from(bytes)));
    };
    hide_money(&mut value);
    let hidden = serde_json::to_vec(&value).map_err(|_| ApiError::internal())?;
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    Ok(Response::from_parts(parts, axum::body::Body::from(hidden)))
}

fn hide_money(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                if money_key(key) {
                    *child = serde_json::Value::Null;
                } else {
                    hide_money(child);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                hide_money(item);
            }
        }
        _ => {}
    }
}

fn money_key(key: &str) -> bool {
    matches!(
        key,
        "price"
            | "amount"
            | "cost"
            | "total"
            | "item_total"
            | "delivery_total"
            | "discount_total"
            | "fee_total"
            | "included_tax_total"
            | "additional_tax_total"
            | "gift_card_total"
            | "store_credit_total"
            | "amount_due"
            | "refundable_amount"
            | "refund_total"
            | "refundable_total"
            | "settlement_amount"
            | "pre_tax_amount"
    )
}

fn publishable_key(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = headers.get("x-ecom-api-key").and_then(|v| v.to_str().ok()) {
        return Some(value.to_string());
    }
    bearer(headers).filter(|token| token.starts_with("pk_"))
}

pub fn bearer(headers: &HeaderMap) -> Option<String> {
    let value = headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    value
        .strip_prefix("Bearer ")
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(ToOwned::to_owned)
}

fn store_header(headers: &HeaderMap) -> Option<Uuid> {
    let raw = headers.get("x-ecom-store-id")?.to_str().ok()?;
    Uuid::parse_str(raw).ok()
}

fn seller_header(headers: &HeaderMap) -> Option<Uuid> {
    let raw = headers.get("x-ecom-seller-id")?.to_str().ok()?;
    Uuid::parse_str(raw).ok()
}

/// `Some(server_side)` for an active publishable key.
async fn key_is_publishable(
    tx: &ecom_kernel::Tx,
    api_key_id: Uuid,
) -> Result<Option<bool>, ApiError> {
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT kind, status, server_side FROM api_keys WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT kind, status, server_side FROM api_keys WHERE store_id = ? AND id = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), api_key_id),
            ],
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    let Some(row) = row else {
        return Ok(None);
    };
    let kind: String = row.try_get("", "kind").map_err(|_| ApiError::internal())?;
    let status: String = row
        .try_get("", "status")
        .map_err(|_| ApiError::internal())?;
    if kind == "publishable" && status == "active" {
        Ok(Some(flag(&row, "server_side")?))
    } else {
        Ok(None)
    }
}

async fn key_is_secret(tx: &ecom_kernel::Tx, api_key_id: Uuid) -> Result<bool, ApiError> {
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT kind, status FROM api_keys WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT kind, status FROM api_keys WHERE store_id = ? AND id = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), api_key_id),
            ],
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    let Some(row) = row else {
        return Ok(false);
    };
    let kind: String = row.try_get("", "kind").map_err(|_| ApiError::internal())?;
    let status: String = row
        .try_get("", "status")
        .map_err(|_| ApiError::internal())?;
    Ok(kind == "secret" && status == "active")
}

async fn load_seller_permissions(
    tx: &ecom_kernel::Tx,
    user_id: Uuid,
    seller_id: Uuid,
) -> Result<PermissionSet, ApiError> {
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT r.permissions::text AS permissions, r.is_owner FROM roles r \
             JOIN role_assignments a ON a.store_id = r.store_id AND a.role_id = r.id \
             WHERE a.store_id = $1::uuid AND a.user_id = $2::uuid AND r.audience = 'seller' AND r.seller_id = $3::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT r.permissions, r.is_owner FROM roles r \
             JOIN role_assignments a ON a.store_id = r.store_id AND a.role_id = r.id \
             WHERE a.store_id = ? AND a.user_id = ? AND r.audience = 'seller' AND r.seller_id = ?"
        }
    };
    let rows = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), user_id),
                uuid_val(tx.dialect(), seller_id),
            ],
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    let mut set = PermissionSet::new();
    for row in rows {
        let is_owner = match tx.dialect() {
            ecom_db::Dialect::Postgres => row
                .try_get::<bool>("", "is_owner")
                .map_err(|_| ApiError::internal())?,
            ecom_db::Dialect::Sqlite => {
                let n: i32 = row
                    .try_get("", "is_owner")
                    .map_err(|_| ApiError::internal())?;
                n != 0
            }
        };
        if is_owner {
            set = seller_owner_permissions();
            continue;
        }
        let raw: String = row
            .try_get("", "permissions")
            .map_err(|_| ApiError::internal())?;
        let keys: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
        for key in keys {
            set.insert(&key);
        }
    }
    Ok(set)
}

/// Seller owner receives every seller-audience key, the same way a store owner receives store keys.
fn seller_owner_permissions() -> PermissionSet {
    PermissionSet::from_keys([
        "read_dashboard",
        "read_orders",
        "write_orders",
        "read_fulfillments",
        "write_fulfillments",
        "read_products",
        "write_products",
        "read_product_types",
        "read_media",
        "write_media",
        "read_stock",
        "write_stock",
        "read_delivery_methods",
        "write_delivery_methods",
        "read_package_types",
        "write_package_types",
        "read_seller_profile",
        "write_seller_profile",
        "read_seller_team",
        "write_seller_team",
        "read_seller_earnings",
    ])
}

async fn session_is_live(
    db: &Db,
    session_id: Uuid,
    user_id: Uuid,
    credential_version: i32,
    audience: &str,
) -> Result<(), ApiError> {
    let tx = db.begin_global().await.map_err(|_| ApiError::internal())?;
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT s.revoked_at IS NOT NULL AS revoked, s.credential_version AS session_cv, \
             u.status, u.credential_version AS user_cv \
             FROM sessions s JOIN users u ON u.id = s.user_id \
             WHERE s.id = $1::uuid AND s.user_id = $2::uuid AND s.audience = $3"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT CASE WHEN s.revoked_at IS NOT NULL THEN 1 ELSE 0 END AS revoked, \
             s.credential_version AS session_cv, u.status, u.credential_version AS user_cv \
             FROM sessions s JOIN users u ON u.id = s.user_id \
             WHERE s.id = ? AND s.user_id = ? AND s.audience = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), session_id),
                uuid_val(tx.dialect(), user_id),
                audience.to_string().into(),
            ],
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    tx.rollback().await.map_err(|_| ApiError::internal())?;
    let Some(row) = row else {
        return Err(ApiError::invalid_token());
    };
    let revoked = revoked_flag(tx_dialect_from_row(), &row)?;
    let session_cv: i32 = row
        .try_get("", "session_cv")
        .map_err(|_| ApiError::internal())?;
    let user_cv: i32 = row
        .try_get("", "user_cv")
        .map_err(|_| ApiError::internal())?;
    let status: String = row
        .try_get("", "status")
        .map_err(|_| ApiError::internal())?;
    if revoked
        || status != "active"
        || session_cv != credential_version
        || user_cv != credential_version
    {
        return Err(ApiError::invalid_token());
    }
    Ok(())
}

fn tx_dialect_from_row() -> ecom_db::Dialect {
    // revoked comes back as bool on Postgres and 0/1 on SQLite; try both.
    ecom_db::Dialect::Postgres
}

fn revoked_flag(_dialect: ecom_db::Dialect, row: &sea_orm::QueryResult) -> Result<bool, ApiError> {
    if let Ok(value) = row.try_get::<bool>("", "revoked") {
        return Ok(value);
    }
    if let Ok(value) = row.try_get::<i32>("", "revoked") {
        return Ok(value != 0);
    }
    if let Ok(value) = row.try_get::<i64>("", "revoked") {
        return Ok(value != 0);
    }
    Err(ApiError::internal())
}

fn backend(dialect: ecom_db::Dialect) -> DatabaseBackend {
    match dialect {
        ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
    }
}

fn uuid_val(dialect: ecom_db::Dialect, id: Uuid) -> sea_orm::Value {
    match dialect {
        ecom_db::Dialect::Postgres => id.to_string().into(),
        ecom_db::Dialect::Sqlite => id.as_bytes().to_vec().into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bucket(class: RouteClass, client: &str) -> Bucket {
        Bucket {
            store: None,
            class,
            client: Client::digest(client),
        }
    }

    #[test]
    fn limiter_allows_the_burst_and_recovers() {
        let limiter = RateLimiter::default();
        let now = Instant::now();
        let key = [bucket(RouteClass::Login, "a")];
        for left in (0..5).rev() {
            let (decision, _) = limiter.check(&key, now);
            assert!(decision.allowed);
            assert_eq!(decision.remaining, left);
        }
        let (refused, _) = limiter.check(&key, now);
        assert!(!refused.allowed);
        assert_eq!(refused.reset_after, Duration::from_secs(12));
        assert!(limiter.check(&key, now + Duration::from_secs(12)).0.allowed);
    }

    #[test]
    fn late_refund_keeps_newer_charges() {
        let limiter = RateLimiter::default();
        let now = Instant::now();
        let key = [bucket(RouteClass::Refresh, "a")];
        let (_, slow) = limiter.check(&key, now);
        let later = now + Duration::from_secs(3);
        limiter.check(&key, later);
        limiter.refund(&slow);
        assert_eq!(
            limiter.lock().buckets[&key[0]].tat,
            later + key[0].interval()
        );

        let (_, quick) = limiter.check(&key, later);
        limiter.refund(&quick);
        assert_eq!(
            limiter.lock().buckets[&key[0]].tat,
            later + key[0].interval()
        );
    }

    #[test]
    fn limiter_memory_stays_bounded() {
        let limiter = RateLimiter::default();
        let now = Instant::now();
        for n in 0..MAX_BUCKETS + 10 {
            limiter.check(&[bucket(RouteClass::Login, &n.to_string())], now);
        }
        assert!(limiter.lock().buckets.len() <= MAX_BUCKETS);
    }

    #[test]
    fn sensitive_routes_have_a_class() {
        let class = |surface, method, path| {
            RouteClass::of(&RouteSpec {
                surface,
                group: Group::Tenant,
                access: Access::Public,
                method,
                path,
                body_limit: 0,
            })
        };
        for (path, expected) in [
            ("/auth/login", RouteClass::Login),
            ("/auth/password_resets", RouteClass::ResetRequest),
            ("/auth/password_resets/complete", RouteClass::ResetComplete),
            ("/carts/{id}/discount_codes", RouteClass::DiscountCode),
        ] {
            assert_eq!(class(Surface::Store, "POST", path), Some(expected));
        }
        assert_eq!(
            class(
                Surface::Store,
                "DELETE",
                "/carts/{id}/discount_codes/{code}"
            ),
            None
        );
        assert_eq!(class(Surface::Admin, "POST", "/auth/logout"), None);
    }

    fn address(ip: &str, forwarded: &str, proxies: &[&str]) -> IpAddr {
        let mut req = Request::new(axum::body::Body::empty());
        let socket = std::net::SocketAddr::new(ip.parse().unwrap(), 1);
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(socket));
        req.headers_mut()
            .insert("x-forwarded-for", forwarded.parse().unwrap());
        let proxies: Vec<TrustedProxy> = proxies.iter().map(|p| p.parse().unwrap()).collect();
        client_address(&req, &proxies)
    }

    #[test]
    fn ipv6_clients_share_a_prefix() {
        let address = |ip| address(ip, "", &[]);
        assert_eq!(address("2001:db8::1"), address("2001:db8::ffff"));
        assert_ne!(address("2001:db8::1"), address("2001:db8:0:1::1"));
        assert_eq!(address("::ffff:192.0.2.1"), address("192.0.2.1"));
    }

    #[test]
    fn only_trusted_proxies_forward_clients() {
        let ip = |raw: &str| raw.parse::<IpAddr>().unwrap();
        let chain = "203.0.113.9, 198.51.100.7, 10.0.0.2";
        assert_eq!(address("10.0.0.1", chain, &[]), ip("10.0.0.1"));
        assert_eq!(
            address("10.0.0.1", chain, &["10.0.0.0/8"]),
            ip("198.51.100.7")
        );
        assert_eq!(address("10.0.0.1", "junk", &["10.0.0.1"]), ip("10.0.0.1"));
        assert_eq!(
            address("fd00::1", "198.51.100.7", &["fd00::/8"]),
            ip("198.51.100.7")
        );
        let mut req = Request::new(axum::body::Body::empty());
        let socket = std::net::SocketAddr::new(ip("10.0.0.1"), 1);
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(socket));
        let raw = axum::http::HeaderValue::from_bytes(b"\xff, 198.51.100.7").unwrap();
        req.headers_mut().insert("x-forwarded-for", raw);
        let proxies = ["10.0.0.1".parse().unwrap()];
        assert_eq!(client_address(&req, &proxies), ip("198.51.100.7"));
        assert!("10.0.0.0/33".parse::<TrustedProxy>().is_err());
        assert!("proxy".parse::<TrustedProxy>().is_err());
    }
}
