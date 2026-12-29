//! Outbound webhooks: endpoints, fan-out, signing, and delivery.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use ecom_kernel::network::{WebhookPolicy, WebhookRuntime, is_public};
use ecom_kernel::permissions::{PermissionKey, PermissionSet};
use ecom_kernel::ports::dto::WorkflowError;
use ecom_kernel::{Db, TenantContext, Tx};
use hmac::{Hmac, Mac};
use rand::RngCore;
use reqwest::Url;
use sea_orm::QueryResult;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::Sha256;
use uuid::Uuid;

use crate::retry;
use crate::sql::{self, Arg, Res, all, args, exec, get, one};

pub const DELIVER: &str = "webhooks.deliver";
pub const TEST_EVENT: &str = "webhook.test";
const MAX_ATTEMPTS: i32 = 5;
const DISABLE_AFTER: i32 = 15;
const PER_MINUTE: i64 = 600;
/// Deliveries one endpoint may have in flight at once.
pub const IN_FLIGHT: i64 = 2;
/// Deliveries one job sends before handing the rest of a backlog to a new job.
const CHAIN: usize = 20;
/// How long one job keeps sending chained deliveries.
const CHAIN_TIME: Duration = Duration::from_secs(30);
const DELIVERIES: &str = "webhook_deliveries";
const MAX_RESPONSE: usize = 10_000;
const TABLE: &str = "webhook_endpoints";

/// Event resources offered to webhooks and the permission each needs. Others stay internal.
const RESOURCES: &[(&str, &str)] = &[
    ("order", "read_orders"),
    ("return", "read_orders"),
    ("fulfillment", "read_fulfillments"),
    ("payment", "read_payments"),
    ("refund", "read_refunds"),
    ("customer", "read_customers"),
    ("product", "read_products"),
    ("variant", "read_products"),
    ("option_type", "read_products"),
    ("option_value", "read_products"),
    ("price", "read_products"),
    ("media_item", "read_media"),
    ("category", "read_categories"),
    ("product_category", "read_categories"),
    ("collection", "read_products"),
    ("product_collection", "read_products"),
    ("stock_level", "read_stock"),
    ("promotion", "read_promotions"),
    ("gift_card", "read_gift_cards"),
    ("store_credit", "read_store_credits"),
    ("delivery_method", "read_delivery_methods"),
    ("delivery_zone", "read_settings"),
    ("payment_method", "read_settings"),
    ("store", "read_settings"),
    ("import", "read_settings"),
    ("export", "read_settings"),
];

/// The permission needed to receive `event`, or `None` when webhooks never carry it.
pub fn event_permission(event: &str) -> Option<&'static str> {
    if event == TEST_EVENT {
        return Some("read_webhooks");
    }
    let (resource, action) = event.split_once('.')?;
    if action.is_empty() {
        return None;
    }
    RESOURCES.iter().find(|(r, _)| *r == resource).map(|(_, p)| *p)
}

/// Subscriber patterns for every catalogued resource.
pub fn event_patterns() -> Vec<String> {
    RESOURCES.iter().map(|(r, _)| format!("{r}.*")).collect()
}

fn holds(perms: &PermissionSet, key: &'static str) -> bool {
    perms.contains(&PermissionKey::from_static(key))
}

pub fn may_read(perms: &PermissionSet, event: &str) -> bool {
    event_permission(event).is_some_and(|key| holds(perms, key))
}

fn require(perms: &PermissionSet, key: &'static str) -> Res<()> {
    if holds(perms, key) { Ok(()) } else { Err(WorkflowError::new("access_denied", format!("missing permission {key}"))) }
}

fn segment_ok(s: &str) -> bool {
    s == "*" || (!s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
}

pub fn matches(pattern: &str, event: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let mut want = pattern.split('.');
    let mut have = event.split('.');
    loop {
        match (want.next(), have.next()) {
            (None, None) => return true,
            (Some(w), Some(h)) if w == "*" || w == h => {}
            _ => return false,
        }
    }
}

fn subscribed(patterns: &[String], event: &str) -> bool {
    patterns.is_empty() || patterns.iter().any(|p| matches(p, event))
}

/// Normalized subscription patterns the caller may receive.
fn subscriptions(raw: &[String], perms: &PermissionSet) -> Res<Vec<String>> {
    let invalid = || WorkflowError::new("invalid_subscription", "subscription is not a valid event pattern");
    if raw.len() > 200 {
        return Err(invalid());
    }
    let mut out: Vec<String> = Vec::new();
    for pattern in raw {
        let pattern = pattern.trim().to_ascii_lowercase();
        let parts: Vec<&str> = pattern.split('.').collect();
        let shaped = pattern == "*" || (parts.len() >= 2 && parts.iter().all(|p| segment_ok(p)));
        if pattern.len() > 100 || !shaped {
            return Err(invalid());
        }
        if parts[0] != "*" && !RESOURCES.iter().any(|(r, _)| *r == parts[0]) {
            return Err(invalid());
        }
        if !out.contains(&pattern) {
            out.push(pattern);
        }
    }
    require_subscriptions(&out, perms)?;
    Ok(out)
}

fn require_subscriptions(patterns: &[String], perms: &PermissionSet) -> Res<()> {
    for (resource, key) in RESOURCES {
        let covered = patterns.is_empty() || patterns.iter().any(|p| {
            let head = p.split('.').next().unwrap_or_default();
            head == "*" || head == *resource
        });
        if covered {
            require(perms, key)?;
        }
    }
    Ok(())
}

fn invalid_url() -> WorkflowError {
    WorkflowError::new("invalid_webhook_url", "webhook URL must be an HTTPS address")
}

fn blocked() -> WorkflowError {
    WorkflowError::new("blocked_address", "webhook URL points at a private address")
}

fn host_of(url: &Url) -> String {
    url.host_str()
        .unwrap_or_default()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn internal_allowed(policy: &WebhookPolicy, host: &str) -> bool {
    policy.allowed_internal_hosts.iter().any(|h| h == host)
}

/// Parse and check a webhook URL without resolving it.
fn parse_url(policy: &WebhookPolicy, raw: &str) -> Res<Url> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 2048 || !raw.contains("://") || raw.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\') {
        return Err(invalid_url());
    }
    let url = Url::parse(raw).map_err(|_| invalid_url())?;
    let host = host_of(&url);
    if host.is_empty() || !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(invalid_url());
    }
    let internal = internal_allowed(policy, &host);
    match url.scheme() {
        "https" => {}
        "http" if internal => {}
        _ => return Err(invalid_url()),
    }
    if !internal && (host == "localhost" || host.ends_with(".localhost") || host.parse::<IpAddr>().is_ok_and(|ip| !is_public(ip))) {
        return Err(blocked());
    }
    if url.as_str().len() > 2048 {
        return Err(invalid_url());
    }
    Ok(url)
}

async fn resolve(policy: &WebhookPolicy, url: &Url) -> Res<Vec<SocketAddr>> {
    let host = host_of(url);
    let port = url.port_or_known_default().ok_or_else(invalid_url)?;
    let unresolved = || WorkflowError::new("invalid_webhook_url", "webhook host could not be resolved");
    let addrs: Vec<SocketAddr> = match host.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) => tokio::time::timeout(Duration::from_secs(5), tokio::net::lookup_host((host.as_str(), port)))
            .await
            .map_err(|_| unresolved())?
            .map_err(|_| unresolved())?
            .collect(),
    };
    if addrs.is_empty() {
        return Err(unresolved());
    }
    if !internal_allowed(policy, &host) && addrs.iter().any(|a| !is_public(a.ip())) {
        return Err(blocked());
    }
    Ok(addrs)
}

/// A checked, normalized webhook URL. Resolves its host, so call it outside any transaction.
pub async fn check_url(runtime: &WebhookRuntime, raw: &str) -> Res<CheckedUrl> {
    let policy = runtime.policy();
    let url = parse_url(&policy, raw)?;
    resolve(&policy, &url).await?;
    Ok(CheckedUrl(url.into(), true))
}

/// A normalized URL and whether its host was resolved.
pub struct CheckedUrl(String, bool);

/// Check a URL for an existing endpoint. The stored URL is accepted again without resolving it.
pub async fn recheck_url(runtime: &WebhookRuntime, raw: &str, stored: &str) -> Res<CheckedUrl> {
    let url = parse_url(&runtime.policy(), raw)?;
    if url.as_str() == stored {
        return Ok(CheckedUrl(stored.to_string(), false));
    }
    check_url(runtime, raw).await
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The hex HMAC-SHA256 of `<timestamp>.<body>`.
pub fn signature(secret: &[u8], timestamp: i64, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("hmac takes any key");
    mac.update(format!("{timestamp}.").as_bytes());
    mac.update(body);
    hex(&mac.finalize().into_bytes())
}

fn new_secret(runtime: &WebhookRuntime, tx: &Tx, id: Uuid) -> Res<(String, Vec<u8>)> {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let secret = format!("whsec_{}", hex(&bytes));
    let sealed = runtime
        .secrets()
        .ok_or_else(|| sql::internal("secret keys are not set"))?
        .seal(tx.store_id(), TABLE, "secret", id, secret.as_bytes())
        .map_err(sql::internal)?;
    Ok((secret, sealed))
}

#[derive(Debug, Clone, Serialize)]
pub struct Endpoint {
    pub id: Uuid,
    pub name: Option<String>,
    pub url: String,
    pub status: String,
    pub subscriptions: Vec<String>,
    pub consecutive_failures: i32,
    pub disabled_at: Option<String>,
    pub disabled_reason: Option<String>,
    pub last_delivery_at: Option<String>,
    pub recent_delivery_count: i64,
    pub recent_failure_count: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Delivery {
    pub id: Uuid,
    pub webhook_endpoint_id: Uuid,
    pub event_id: Option<Uuid>,
    pub event_name: String,
    pub redelivery_of_id: Option<Uuid>,
    pub status: String,
    pub attempts: i32,
    pub response_code: Option<i32>,
    pub response_body: Option<String>,
    pub duration_ms: Option<i32>,
    pub error_type: Option<String>,
    pub error_message: Option<String>,
    pub delivered_at: Option<String>,
    pub created_at: String,
    pub payload: Value,
}

pub struct Page<T> {
    pub data: Vec<T>,
    pub next_cursor: Option<Uuid>,
}

fn endpoint_select(tx: &Tx) -> String {
    let of = "FROM webhook_deliveries d WHERE d.store_id = e.store_id AND d.webhook_endpoint_id = e.id";
    let last = ecom_db::dialect::rfc3339_expr(tx.dialect(), &format!("(SELECT max(d.delivered_at) {of})"));
    format!(
        "SELECT e.id, e.name, e.url, e.status, e.subscriptions::text AS subscriptions, e.consecutive_failures, \
         e.disabled_reason, {}, {}, {}, {last} AS last_delivery_at, \
         (SELECT count(*) {of} AND d.created_at > $2) AS recent_delivery_count, \
         (SELECT count(*) {of} AND d.created_at > $2 AND d.status = 'failed') AS recent_failure_count \
         FROM webhook_endpoints e WHERE e.store_id = $1 AND e.deleted_at IS NULL",
        sql::stamp(tx, "disabled_at"),
        sql::stamp(tx, "created_at"),
        sql::stamp(tx, "updated_at"),
    )
}

fn recent() -> i64 {
    sql::unix_now() - 86_400
}

fn patterns(row: &QueryResult) -> Res<Vec<String>> {
    serde_json::from_value(sql::json(row, "subscriptions")?).map_err(sql::internal)
}

fn endpoint(tx: &Tx, row: &QueryResult) -> Res<Endpoint> {
    Ok(Endpoint {
        id: sql::id(tx, row, "id")?,
        name: get(row, "name")?,
        url: get(row, "url")?,
        status: get(row, "status")?,
        subscriptions: patterns(row)?,
        consecutive_failures: get(row, "consecutive_failures")?,
        disabled_at: get(row, "disabled_at")?,
        disabled_reason: get(row, "disabled_reason")?,
        last_delivery_at: get(row, "last_delivery_at")?,
        recent_delivery_count: get(row, "recent_delivery_count")?,
        recent_failure_count: get(row, "recent_failure_count")?,
        created_at: get(row, "created_at")?,
        updated_at: get(row, "updated_at")?,
    })
}

fn missing() -> WorkflowError {
    WorkflowError::new("not_found", "webhook was not found")
}

pub async fn get_endpoint(tx: &Tx, id: Uuid) -> Res<Endpoint> {
    let row = one(tx, &format!("{} AND e.id = $3", endpoint_select(tx)), args![recent(), id]).await?.ok_or_else(missing)?;
    endpoint(tx, &row)
}

/// Newest first, after `cursor`.
async fn paged<T>(
    tx: &Tx,
    mut select: String,
    mut binds: Vec<Arg>,
    column: &str,
    cursor: Option<Uuid>,
    limit: i32,
    read: fn(&Tx, &QueryResult) -> Res<T>,
    key: fn(&T) -> Uuid,
) -> Res<Page<T>> {
    if let Some(cursor) = cursor {
        binds.push(cursor.into());
        select.push_str(&format!(" AND {column} < ${}", binds.len() + 1));
    }
    select.push_str(&format!(" ORDER BY {column} DESC LIMIT {}", limit + 1));
    let mut data = all(tx, &select, binds).await?.iter().map(|r| read(tx, r)).collect::<Res<Vec<_>>>()?;
    let more = data.len() > limit as usize;
    data.truncate(limit as usize);
    let next_cursor = if more { data.last().map(key) } else { None };
    Ok(Page { data, next_cursor })
}

pub async fn list_endpoints(tx: &Tx, status: Option<&str>, cursor: Option<Uuid>, limit: i32) -> Res<Page<Endpoint>> {
    let mut select = endpoint_select(tx);
    let mut binds = args![recent()];
    if let Some(status) = status {
        select.push_str(" AND e.status = $3");
        binds.push(status.into());
    }
    paged(tx, select, binds, "e.id", cursor, limit, endpoint, |e| e.id).await
}

fn delivery_select(tx: &Tx) -> String {
    format!(
        "SELECT id, webhook_endpoint_id, event_id, event_name, redelivery_of_id, status, attempts, response_code, \
         response_body, duration_ms, error_type, error_message, payload::text AS payload, {}, {} \
         FROM webhook_deliveries WHERE store_id = $1 AND webhook_endpoint_id = $2",
        sql::stamp(tx, "delivered_at"),
        sql::stamp(tx, "created_at"),
    )
}

fn delivery(tx: &Tx, row: &QueryResult) -> Res<Delivery> {
    Ok(Delivery {
        id: sql::id(tx, row, "id")?,
        webhook_endpoint_id: sql::id(tx, row, "webhook_endpoint_id")?,
        event_id: sql::opt_id(tx, row, "event_id")?,
        event_name: get(row, "event_name")?,
        redelivery_of_id: sql::opt_id(tx, row, "redelivery_of_id")?,
        status: get(row, "status")?,
        attempts: get(row, "attempts")?,
        response_code: get(row, "response_code")?,
        response_body: get(row, "response_body")?,
        duration_ms: get(row, "duration_ms")?,
        error_type: get(row, "error_type")?,
        error_message: get(row, "error_message")?,
        delivered_at: get(row, "delivered_at")?,
        created_at: get(row, "created_at")?,
        payload: sql::json(row, "payload")?,
    })
}

pub async fn get_delivery(tx: &Tx, endpoint: Uuid, id: Uuid) -> Res<Delivery> {
    let row = one(tx, &format!("{} AND id = $3", delivery_select(tx)), args![endpoint, id])
        .await?
        .ok_or_else(|| WorkflowError::new("not_found", "delivery was not found"))?;
    delivery(tx, &row)
}

pub async fn list_deliveries(tx: &Tx, endpoint: Uuid, status: Option<&str>, cursor: Option<Uuid>, limit: i32) -> Res<Page<Delivery>> {
    get_endpoint(tx, endpoint).await?;
    let mut select = delivery_select(tx);
    let mut binds = args![endpoint];
    if let Some(status) = status {
        select.push_str(" AND status = $3");
        binds.push(status.into());
    }
    paged(tx, select, binds, "id", cursor, limit, delivery, |d| d.id).await
}

fn label(field: &'static str, raw: Option<String>) -> Res<Option<String>> {
    let Some(raw) = raw else { return Ok(None) };
    let value = raw.trim();
    if value.chars().count() > 255 || value.chars().any(char::is_control) {
        return Err(WorkflowError::invalid(field, "must be at most 255 characters"));
    }
    Ok((!value.is_empty()).then(|| value.to_string()))
}

async fn emit(tx: &mut Tx, action: &str, id: Uuid) -> Res<()> {
    tx.emit(&format!("webhook_endpoint.{action}"), &json!({"webhook_endpoint_id": id}).to_string())
        .await
        .map_err(sql::internal)?;
    Ok(())
}

fn url_taken() -> WorkflowError {
    WorkflowError::new("url_taken", "another webhook uses this URL")
}

pub struct NewEndpoint {
    pub name: Option<String>,
    pub url: CheckedUrl,
    pub subscriptions: Vec<String>,
    pub active: bool,
}

/// Create an endpoint and return it with its secret, which is never shown again.
pub async fn create(tx: &mut Tx, runtime: &WebhookRuntime, perms: &PermissionSet, input: NewEndpoint) -> Res<(Endpoint, String)> {
    let name = label("name", input.name)?;
    let subs = json!(subscriptions(&input.subscriptions, perms)?);
    let id = Uuid::now_v7();
    let (secret, sealed) = new_secret(runtime, tx, id)?;
    let creator = tx.ctx().actor().strip_prefix("user:").and_then(|u| u.parse::<Uuid>().ok());
    let (status, disabled) = if input.active { ("active", "NULL") } else { ("disabled", "now()") };
    let inserted = exec(
        tx,
        &format!(
            "INSERT INTO webhook_endpoints (id, store_id, name, url, status, subscriptions, secret, disabled_at, \
             created_by_type, created_by_id, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, $5, $6, $7, {disabled}, $8, $9, now(), now()) \
             ON CONFLICT (store_id, url) WHERE deleted_at IS NULL DO NOTHING"
        ),
        args![id, name, input.url.0, status, &subs, sealed, creator.map(|_| "user".to_string()), creator],
    )
    .await?;
    if inserted == 0 {
        return Err(url_taken());
    }
    emit(tx, "created", id).await?;
    Ok((get_endpoint(tx, id).await?, secret))
}

async fn lock(tx: &Tx, id: Uuid) -> Res<Endpoint> {
    sql::begin_write(tx, TABLE).await?;
    one(tx, "SELECT id FROM webhook_endpoints WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL FOR UPDATE", args![id])
        .await?
        .ok_or_else(missing)?;
    get_endpoint(tx, id).await
}

#[derive(Default)]
pub struct EndpointPatch {
    pub name: Option<Option<String>>,
    pub url: Option<CheckedUrl>,
    pub subscriptions: Option<Vec<String>>,
}

pub async fn update(tx: &mut Tx, perms: &PermissionSet, id: Uuid, patch: EndpointPatch) -> Res<Endpoint> {
    let name = patch.name.map(|n| label("name", n)).transpose()?;
    let subs = patch.subscriptions.map(|s| subscriptions(&s, perms)).transpose()?;
    let current = lock(tx, id).await?;
    let url = match patch.url {
        Some(CheckedUrl(url, resolved)) if url != current.url => {
            if !resolved {
                return Err(WorkflowError::new("concurrent_update", "webhook was changed"));
            }
            // Whoever moves an endpoint receives what it sends.
            require_subscriptions(subs.as_deref().unwrap_or(&current.subscriptions), perms)?;
            let unfinished = all(
                tx,
                "SELECT DISTINCT event_name FROM webhook_deliveries WHERE store_id = $1 AND webhook_endpoint_id = $2 \
                 AND status IN ('pending', 'retrying')",
                args![id],
            )
            .await?;
            for row in unfinished {
                let event: String = get(&row, "event_name")?;
                require(perms, event_permission(&event).unwrap_or("read_webhooks"))?;
            }
            let taken = one(tx, "SELECT id FROM webhook_endpoints WHERE store_id = $1 AND url = $2 AND deleted_at IS NULL", args![&url]).await?;
            if taken.is_some() {
                return Err(url_taken());
            }
            url
        }
        _ => current.url,
    };
    let subs = json!(subs.unwrap_or(current.subscriptions));
    exec(
        tx,
        "UPDATE webhook_endpoints SET name = $3, url = $4, subscriptions = $5, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id, name.unwrap_or(current.name), url, &subs],
    )
    .await
    .map_err(|err| if err.message.contains("unique") || err.message.contains("UNIQUE") { url_taken() } else { err })?;
    emit(tx, "updated", id).await?;
    get_endpoint(tx, id).await
}

pub async fn enable(tx: &mut Tx, perms: &PermissionSet, id: Uuid) -> Res<Endpoint> {
    let current = lock(tx, id).await?;
    require_subscriptions(&current.subscriptions, perms)?;
    if current.status == "active" {
        return Ok(current);
    }
    exec(
        tx,
        "UPDATE webhook_endpoints SET status = 'active', consecutive_failures = 0, disabled_at = NULL, \
         disabled_reason = NULL, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id],
    )
    .await?;
    emit(tx, "enabled", id).await?;
    get_endpoint(tx, id).await
}

async fn turn_off(tx: &mut Tx, id: Uuid, reason: Option<String>) -> Res<()> {
    exec(
        tx,
        "UPDATE webhook_endpoints SET status = 'disabled', disabled_at = now(), disabled_reason = $3, updated_at = now() \
         WHERE store_id = $1 AND id = $2",
        args![id, reason],
    )
    .await?;
    emit(tx, "disabled", id).await
}

pub async fn disable(tx: &mut Tx, id: Uuid, reason: Option<String>) -> Res<Endpoint> {
    let reason = label("reason", reason)?;
    let current = lock(tx, id).await?;
    if current.status == "disabled" {
        return Ok(current);
    }
    turn_off(tx, id, reason).await?;
    get_endpoint(tx, id).await
}

pub async fn rotate_secret(tx: &mut Tx, runtime: &WebhookRuntime, perms: &PermissionSet, id: Uuid) -> Res<(Endpoint, String)> {
    let current = lock(tx, id).await?;
    require_subscriptions(&current.subscriptions, perms)?;
    let (secret, sealed) = new_secret(runtime, tx, id)?;
    exec(tx, "UPDATE webhook_endpoints SET secret = $3, updated_at = now() WHERE store_id = $1 AND id = $2", args![id, sealed]).await?;
    emit(tx, "updated", id).await?;
    Ok((get_endpoint(tx, id).await?, secret))
}

pub async fn delete(tx: &mut Tx, id: Uuid) -> Res<()> {
    lock(tx, id).await?;
    exec(tx, "UPDATE webhook_endpoints SET deleted_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2", args![id]).await?;
    exec(
        tx,
        "UPDATE webhook_deliveries SET status = 'canceled', claimed_at = NULL, next_attempt_at = NULL, parked = 0, updated_at = now() \
         WHERE store_id = $1 AND webhook_endpoint_id = $2 AND status IN ('pending', 'retrying')",
        args![id],
    )
    .await?;
    emit(tx, "deleted", id).await
}

/// RFC 3339 time of a UUIDv7, or now for other ids.
fn created(id: Uuid) -> String {
    let ms = id.get_timestamp().map_or(sql::unix_now() * 1000, |t| {
        let (s, n) = t.to_unix();
        s as i64 * 1000 + i64::from(n / 1_000_000)
    });
    let secs = ms.div_euclid(1000);
    let (days, time) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        time / 3600,
        time % 3600 / 60,
        time % 60,
        ms.rem_euclid(1000)
    )
}

fn body(store: Uuid, id: Uuid, name: &str, data: &Value) -> Value {
    json!({"id": id, "name": name, "version": 1, "store_id": store, "created_at": created(id), "data": data, "metadata": {}})
}

async fn queue(tx: &mut Tx, id: Uuid, endpoint: Uuid, event: Option<Uuid>, name: &str, of: Option<Uuid>, payload: &Value) -> Res<()> {
    let inserted = exec(
        tx,
        "INSERT INTO webhook_deliveries (id, store_id, webhook_endpoint_id, event_id, event_name, redelivery_of_id, \
         payload, created_at, updated_at) VALUES ($2, $1, $3, $4, $5, $6, $7, now(), now()) \
         ON CONFLICT (store_id, webhook_endpoint_id, event_id) WHERE event_id IS NOT NULL DO NOTHING",
        args![id, endpoint, event, name, of, payload],
    )
    .await?;
    if inserted == 1 {
        retry::schedule(tx, DELIVERIES, DELIVER, id, 0).await?;
    }
    Ok(())
}

async fn active(tx: &Tx, id: Uuid) -> Res<Endpoint> {
    let current = lock(tx, id).await?;
    if current.status != "active" {
        return Err(WorkflowError::new("endpoint_disabled", "webhook is disabled"));
    }
    Ok(current)
}

pub async fn send_test(tx: &mut Tx, endpoint: Uuid) -> Res<Delivery> {
    active(tx, endpoint).await?;
    let id = Uuid::now_v7();
    let payload = body(tx.store_id(), id, TEST_EVENT, &json!({"webhook_endpoint_id": endpoint}));
    queue(tx, id, endpoint, None, TEST_EVENT, None, &payload).await?;
    get_delivery(tx, endpoint, id).await
}

pub async fn redeliver(tx: &mut Tx, perms: &PermissionSet, endpoint: Uuid, original: Uuid) -> Res<Delivery> {
    active(tx, endpoint).await?;
    let source = get_delivery(tx, endpoint, original).await?;
    require(perms, event_permission(&source.event_name).unwrap_or("read_webhooks"))?;
    let id = Uuid::now_v7();
    queue(tx, id, endpoint, None, &source.event_name, Some(original), &source.payload).await?;
    get_delivery(tx, endpoint, id).await
}

/// Queue one delivery of `event` for each active endpoint subscribed to it.
pub async fn fan_out(db: &Db, runtime: &WebhookRuntime, tenant: &TenantContext, event: Uuid, name: &str, data: &Value) -> Res<()> {
    if !runtime.policy().enabled || name == TEST_EVENT || event_permission(name).is_none() {
        return Ok(());
    }
    let select = "SELECT id, subscriptions::text AS subscriptions FROM webhook_endpoints \
                  WHERE store_id = $1 AND status = 'active' AND deleted_at IS NULL ORDER BY id";
    let tx = db.begin_read(tenant).await.map_err(sql::internal)?;
    let any = !all(&tx, select, vec![]).await?.is_empty();
    sql::commit(tx).await?;
    if !any {
        return Ok(());
    }
    let mut tx = sql::write(db, tenant, TABLE).await?;
    // Hold the endpoints so a concurrent delete cancels what is queued here.
    let rows = all(&tx, &format!("{select} FOR UPDATE"), vec![]).await?;
    let payload = body(tenant.store_id(), event, name, data);
    for row in rows {
        if subscribed(&patterns(&row)?, name) {
            let endpoint = sql::id(&tx, &row, "id")?;
            queue(&mut tx, Uuid::now_v7(), endpoint, Some(event), name, None, &payload).await?;
        }
    }
    sql::commit(tx).await
}

struct Attempt {
    code: Option<i32>,
    body: Option<String>,
    error: Option<(&'static str, String)>,
}

impl Attempt {
    fn failed(kind: &'static str, message: &str) -> Self {
        Self { code: None, body: None, error: Some((kind, message.into())) }
    }
}

/// Refuses any lookup other than the pinned address.
struct NoLookup;

impl reqwest::dns::Resolve for NoLookup {
    fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async { Err("unpinned host".into()) })
    }
}

fn transport(err: reqwest::Error) -> Attempt {
    if err.is_timeout() {
        Attempt::failed("timeout", "the endpoint did not answer in time")
    } else {
        Attempt::failed("connection_error", "the endpoint could not be reached")
    }
}

async fn post(policy: &WebhookPolicy, target: &str, secret: &[u8], event: &str, payload: &Value) -> Attempt {
    let url = match parse_url(policy, target) {
        Ok(url) => url,
        Err(_) => return Attempt::failed("blocked_address", "the webhook address is not allowed"),
    };
    let deadline = tokio::time::Instant::now() + policy.timeout;
    let send = async {
        let addrs = match resolve(policy, &url).await {
            Ok(addrs) => addrs,
            Err(err) if err.code == "blocked_address" => return Err(Attempt::failed("blocked_address", &err.message)),
            Err(err) => return Err(Attempt::failed("connection_error", &err.message)),
        };
        let internal = internal_allowed(policy, &host_of(&url));
        let Ok(client) = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .https_only(!internal)
            .dns_resolver(NoLookup)
            .resolve_to_addrs(url.host_str().unwrap_or_default(), &addrs)
            .timeout(policy.timeout)
            .build()
        else {
            return Err(Attempt::failed("connection_error", "the HTTP client could not start"));
        };
        let raw = serde_json::to_vec(payload).unwrap_or_default();
        let timestamp = sql::unix_now();
        client
            .post(url)
            .header("content-type", "application/json")
            .header("user-agent", "Ecom-Webhooks/1.0")
            .header("x-ecom-webhook-id", payload["id"].as_str().unwrap_or_default())
            .header("x-ecom-webhook-event", event)
            .header("x-ecom-webhook-timestamp", timestamp.to_string())
            .header("x-ecom-webhook-signature", signature(secret, timestamp, &raw))
            .body(raw)
            .send()
            .await
            .map_err(transport)
    };
    let mut response = match tokio::time::timeout_at(deadline, send).await {
        Ok(Ok(response)) => response,
        Ok(Err(attempt)) => return attempt,
        Err(_) => return Attempt::failed("timeout", "the endpoint did not answer in time"),
    };
    let status = response.status();
    let mut bytes = Vec::new();
    // The status decides the outcome; a broken or stalled body only loses detail.
    let body_deadline = deadline.min(tokio::time::Instant::now() + Duration::from_secs(5));
    while bytes.len() < MAX_RESPONSE * 4 {
        match tokio::time::timeout_at(body_deadline, response.chunk()).await {
            Ok(Ok(Some(chunk))) => bytes.extend_from_slice(&chunk[..chunk.len().min(MAX_RESPONSE * 4 - bytes.len())]),
            _ => break,
        }
    }
    Attempt {
        code: Some(i32::from(status.as_u16())),
        body: Some(sql::stored(&String::from_utf8_lossy(&bytes), MAX_RESPONSE)),
        error: (!status.is_success()).then(|| ("http_status", format!("the endpoint answered {}", status.as_u16()))),
    }
}

async fn count(tx: &Tx, sql: &str, binds: Vec<Arg>) -> Res<i64> {
    one(tx, sql, binds).await?.map(|r| get::<i64>(&r, "n")).transpose().map(Option::unwrap_or_default)
}

/// Make one delivery attempt, or schedule the next one, then send a bounded run of the
/// endpoint's parked deliveries. Only database failures are errors.
pub async fn deliver(db: &Db, runtime: &WebhookRuntime, tenant: &TenantContext, id: Uuid, schedule: Option<i32>) -> Res<()> {
    let started = Instant::now();
    let mut next = Some((id, schedule));
    let mut sent = 0;
    while let Some((id, schedule)) = next {
        sent += 1;
        let chain = sent < CHAIN && started.elapsed() < CHAIN_TIME;
        next = attempt(db, runtime, tenant, id, schedule, chain).await?.map(|(id, n)| (id, Some(n)));
    }
    Ok(())
}

async fn attempt(
    db: &Db,
    runtime: &WebhookRuntime,
    tenant: &TenantContext,
    id: Uuid,
    schedule: Option<i32>,
    chain: bool,
) -> Res<Option<(Uuid, i32)>> {
    let policy = runtime.policy();
    let mut tx = sql::write(db, tenant, TABLE).await?;
    let Some(row) = one(&tx, "SELECT webhook_endpoint_id FROM webhook_deliveries WHERE store_id = $1 AND id = $2", args![id]).await? else {
        return Ok(None);
    };
    let endpoint = sql::id(&tx, &row, "webhook_endpoint_id")?;
    // Endpoints are locked before their deliveries everywhere.
    let target = one(
        &tx,
        "SELECT url, secret FROM webhook_endpoints WHERE store_id = $1 AND id = $2 AND status = 'active' AND deleted_at IS NULL FOR UPDATE",
        args![endpoint],
    )
    .await?;
    let current = get_delivery(&tx, endpoint, id).await?;
    if !matches!(current.status.as_str(), "pending" | "retrying") {
        return Ok(None);
    }
    let now = sql::unix_now();
    let lease = policy.timeout.as_secs() as i64 + 30;
    let state = one(
        &tx,
        "SELECT schedule, parked, CASE WHEN claimed_at IS NOT NULL AND claimed_at >= $3 THEN 1 ELSE 0 END AS held \
         FROM webhook_deliveries WHERE store_id = $1 AND id = $2",
        args![id, now - lease],
    )
    .await?
    .ok_or_else(missing)?;
    if schedule.is_some_and(|n| get::<i32>(&state, "schedule").ok() != Some(n)) {
        return Ok(None);
    }
    let Some(target) = target.filter(|_| policy.enabled) else {
        // Nothing else will be sent to this endpoint, so its waiting deliveries end here too.
        exec(
            &tx,
            "UPDATE webhook_deliveries SET status = 'canceled', claimed_at = NULL, next_attempt_at = NULL, parked = 0, updated_at = now() \
             WHERE store_id = $1 AND webhook_endpoint_id = $2 AND (id = $3 OR parked = 1)",
            args![endpoint, id],
        )
        .await?;
        return sql::commit(tx).await.map(|()| None);
    };
    if get::<i32>(&state, "held")? == 1 {
        retry::schedule(&mut tx, DELIVERIES, DELIVER, id, lease).await?;
        return sql::commit(tx).await.map(|()| None);
    }
    if current.attempts >= MAX_ATTEMPTS || retry::expired(&tx, DELIVERIES, id).await? {
        // The last attempt's worker died before recording it, or the delivery waited too long.
        exec(
            &tx,
            "UPDATE webhook_deliveries SET status = 'failed', error_type = COALESCE(error_type, 'timeout'), \
             error_message = COALESCE(error_message, 'the delivery did not finish'), claimed_at = NULL, \
             next_attempt_at = NULL, parked = 0, updated_at = now() WHERE store_id = $1 AND id = $2",
            args![id],
        )
        .await?;
        // An expired delivery says nothing about the endpoint's health.
        if current.attempts >= MAX_ATTEMPTS {
            tally(&mut tx, endpoint, &current.event_name, "failed").await?;
        }
        let next = if chain { take_next(&mut tx, endpoint, lease).await? } else { None };
        wake(&mut tx, endpoint, lease).await?;
        sql::commit(tx).await?;
        return Ok(next);
    }
    let behind = get::<i32>(&state, "parked")? == 0 && queued_before(&tx, endpoint, id).await?;
    if behind || flying(&tx, endpoint, lease).await? >= IN_FLIGHT || limited(&tx, endpoint).await? {
        park(&tx, id).await?;
        wake(&mut tx, endpoint, lease).await?;
        return sql::commit(tx).await.map(|()| None);
    }
    let url: String = get(&target, "url")?;
    let sealed: Vec<u8> = get(&target, "secret")?;
    let secret = runtime
        .secrets()
        .and_then(|keys| keys.open(tenant.store_id(), TABLE, "secret", endpoint, &sealed).ok());
    let attempt = current.attempts + 1;
    // A worker that dies here is replaced by the recovery sweep once the lease runs out.
    exec(
        &tx,
        "UPDATE webhook_deliveries SET attempts = $3, claimed_at = now(), next_attempt_at = $4, parked = 0, \
         recoveries = 0, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id, attempt, now + lease],
    )
    .await?;
    sql::commit(tx).await?;

    let started = Instant::now();
    let result = match secret {
        Some(secret) => post(&policy, &url, &secret, &current.event_name, &current.payload).await,
        None => Attempt::failed("connection_error", "the webhook secret could not be opened"),
    };
    let duration = i32::try_from(started.elapsed().as_millis()).unwrap_or(i32::MAX);

    let mut tx = sql::write(db, tenant, TABLE).await?;
    one(&tx, "SELECT id FROM webhook_endpoints WHERE store_id = $1 AND id = $2 FOR UPDATE", args![endpoint]).await?;
    let status = match &result.error {
        None => "succeeded",
        Some(_) if attempt >= MAX_ATTEMPTS => "failed",
        Some(_) => "retrying",
    };
    let (kind, message) = match &result.error {
        Some((kind, message)) => (Some(kind.to_string()), Some(sql::stored(message, 1000))),
        None => (None, None),
    };
    let recorded = exec(
        &tx,
        "UPDATE webhook_deliveries SET status = $4, response_code = $5, response_body = $6, duration_ms = $7, \
         error_type = $8, error_message = $9, delivered_at = now(), claimed_at = NULL, next_attempt_at = NULL, \
         updated_at = now() \
         WHERE store_id = $1 AND id = $2 AND attempts = $3 AND claimed_at IS NOT NULL AND status IN ('pending', 'retrying')",
        args![id, attempt, status, result.code, result.body, duration, kind, message],
    )
    .await?;
    if recorded == 0 {
        return Ok(None);
    }
    if status == "retrying" {
        retry::schedule(&mut tx, DELIVERIES, DELIVER, id, retry::backoff(attempt)).await?;
    }
    tally(&mut tx, endpoint, &current.event_name, status).await?;
    let next = if chain { take_next(&mut tx, endpoint, lease).await? } else { None };
    wake(&mut tx, endpoint, lease).await?;
    sql::commit(tx).await?;
    Ok(next)
}

/// Whether an older delivery of the endpoint is parked or woken.
async fn queued_before(tx: &Tx, endpoint: Uuid, id: Uuid) -> Res<bool> {
    Ok(one(
        tx,
        "SELECT id FROM webhook_deliveries WHERE store_id = $1 AND webhook_endpoint_id = $2 AND id < $3 \
         AND parked IN (1, 2) AND status IN ('pending', 'retrying') LIMIT 1",
        args![endpoint, id],
    )
    .await?
    .is_some())
}

/// Reserve the oldest parked delivery for the job that just freed a slot.
/// It keeps a recovery time, so the sweep replaces it if this job dies.
async fn take_next(tx: &mut Tx, endpoint: Uuid, lease: i64) -> Res<Option<(Uuid, i32)>> {
    let Some(row) = one(
        tx,
        "SELECT id FROM webhook_deliveries WHERE store_id = $1 AND webhook_endpoint_id = $2 AND parked = 1 \
         AND status IN ('pending', 'retrying') ORDER BY id LIMIT 1",
        args![endpoint],
    )
    .await?
    else {
        return Ok(None);
    };
    let id = sql::id(tx, &row, "id")?;
    let woken = count(
        tx,
        "SELECT count(*) AS n FROM webhook_deliveries WHERE store_id = $1 AND webhook_endpoint_id = $2 \
         AND status IN ('pending', 'retrying') AND parked = 2",
        args![endpoint],
    )
    .await?;
    if flying(tx, endpoint, lease).await? + woken >= IN_FLIGHT || limited(tx, endpoint).await? {
        return Ok(None);
    }
    let row = one(
        tx,
        "UPDATE webhook_deliveries SET parked = 2, schedule = schedule + 1, next_attempt_at = $3, updated_at = now() \
         WHERE store_id = $1 AND id = $2 RETURNING schedule",
        args![id, sql::unix_now() + lease],
    )
    .await?
    .ok_or_else(missing)?;
    Ok(Some((id, get(&row, "schedule")?)))
}

async fn flying(tx: &Tx, endpoint: Uuid, lease: i64) -> Res<i64> {
    count(
        tx,
        "SELECT count(*) AS n FROM webhook_deliveries WHERE store_id = $1 AND webhook_endpoint_id = $2 \
         AND status IN ('pending', 'retrying') AND claimed_at >= $3",
        args![endpoint, sql::unix_now() - lease],
    )
    .await
}

async fn limited(tx: &Tx, endpoint: Uuid) -> Res<bool> {
    let busy = count(
        tx,
        "SELECT count(*) AS n FROM webhook_deliveries WHERE store_id = $1 AND webhook_endpoint_id = $2 AND delivered_at > $3",
        args![endpoint, sql::unix_now() - 60],
    )
    .await?;
    Ok(busy >= PER_MINUTE)
}

/// Hold a delivery without a job until its endpoint has room.
async fn park(tx: &Tx, id: Uuid) -> Res<()> {
    exec(
        tx,
        "UPDATE webhook_deliveries SET parked = 1, schedule = schedule + 1, next_attempt_at = NULL, claimed_at = NULL, \
         updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id],
    )
    .await?;
    Ok(())
}

/// Schedule the oldest parked deliveries of a locked endpoint into its free slots.
/// `parked = 2` marks a woken delivery that has not been claimed yet.
async fn wake(tx: &mut Tx, endpoint: Uuid, lease: i64) -> Res<()> {
    let waiting = all(
        tx,
        "SELECT id FROM webhook_deliveries WHERE store_id = $1 AND webhook_endpoint_id = $2 AND parked = 1 \
         AND status IN ('pending', 'retrying') ORDER BY id LIMIT 2",
        args![endpoint],
    )
    .await?
    .iter()
    .map(|r| sql::id(tx, r, "id"))
    .collect::<Res<Vec<_>>>()?;
    if waiting.is_empty() {
        return Ok(());
    }
    let woken = count(
        tx,
        "SELECT count(*) AS n FROM webhook_deliveries WHERE store_id = $1 AND webhook_endpoint_id = $2 \
         AND status IN ('pending', 'retrying') AND parked = 2",
        args![endpoint],
    )
    .await?;
    let busy = flying(tx, endpoint, lease).await? + woken;
    let (slots, delay) = if limited(tx, endpoint).await? {
        // One delayed delivery restarts the endpoint once the rate window frees.
        (i64::from(busy == 0), 60)
    } else {
        (IN_FLIGHT - busy, 0)
    };
    for id in waiting.into_iter().take(slots.max(0) as usize) {
        exec(tx, "UPDATE webhook_deliveries SET parked = 2 WHERE store_id = $1 AND id = $2", args![id]).await?;
        retry::schedule(tx, DELIVERIES, DELIVER, id, delay).await?;
    }
    Ok(())
}

/// Wake parked deliveries of endpoints that have room, in case their waker was lost.
pub(crate) async fn wake_parked(db: &Db, runtime: &WebhookRuntime, tenant: &TenantContext) -> Res<()> {
    let lease = runtime.policy().timeout.as_secs() as i64 + 30;
    let tx = db.begin_read(tenant).await.map_err(sql::internal)?;
    let rows = all(&tx, "SELECT DISTINCT webhook_endpoint_id FROM webhook_deliveries WHERE store_id = $1 AND parked = 1", vec![]).await?;
    let endpoints = rows.iter().map(|r| sql::id(&tx, r, "webhook_endpoint_id")).collect::<Res<Vec<_>>>()?;
    sql::commit(tx).await?;
    for endpoint in endpoints {
        let mut tx = sql::write(db, tenant, TABLE).await?;
        one(&tx, "SELECT id FROM webhook_endpoints WHERE store_id = $1 AND id = $2 FOR UPDATE", args![endpoint]).await?;
        wake(&mut tx, endpoint, lease).await?;
        sql::commit(tx).await?;
    }
    Ok(())
}

/// Count a finished delivery toward disabling its endpoint.
async fn tally(tx: &mut Tx, endpoint: Uuid, event: &str, status: &str) -> Res<()> {
    if event == TEST_EVENT || status == "retrying" {
        return Ok(());
    }
    let Some(owner) = one(
        tx,
        "SELECT consecutive_failures FROM webhook_endpoints WHERE store_id = $1 AND id = $2 AND status = 'active' AND deleted_at IS NULL",
        args![endpoint],
    )
    .await?
    else {
        return Ok(());
    };
    let failures: i32 = get(&owner, "consecutive_failures")?;
    let next = if status == "succeeded" { 0 } else { failures + 1 };
    if next != failures {
        exec(tx, "UPDATE webhook_endpoints SET consecutive_failures = $3, updated_at = now() WHERE store_id = $1 AND id = $2", args![endpoint, next]).await?;
    }
    if next >= DISABLE_AFTER {
        turn_off(tx, endpoint, Some("too many failed deliveries".into())).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_must_be_public_https() {
        let prod = WebhookPolicy::default();
        let code = |p: &WebhookPolicy, u: &str| parse_url(p, u).err().map(|e| e.code);
        assert_eq!(code(&prod, " https://Hooks.Example.com/in "), None);
        assert_eq!(parse_url(&prod, " https://Hooks.Example.com/in ").unwrap().as_str(), "https://hooks.example.com/in");
        for bad in ["http://example.com", "ftp://example.com", "https://u:p@example.com", "nope", "https://example.com/#x"] {
            assert_eq!(code(&prod, bad), Some("invalid_webhook_url"), "{bad}");
        }
        for private in ["https://127.0.0.1", "https://10.0.0.1", "https://169.254.169.254/x", "https://[::1]", "https://localhost", "https://2130706433"] {
            assert_eq!(code(&prod, private), Some("blocked_address"), "{private}");
        }
        let dev = WebhookPolicy { allowed_internal_hosts: vec!["127.0.0.1".into()], ..Default::default() };
        assert_eq!(code(&dev, "http://127.0.0.1:8080/hook"), None);
        assert_eq!(code(&dev, "http://10.0.0.1/hook"), Some("invalid_webhook_url"));
    }

    #[test]
    fn subscriptions_need_event_permissions() {
        let orders = PermissionSet::from_keys(["read_orders", "write_webhooks"]);
        assert_eq!(subscriptions(&[" Order.* ".into(), "order.*".into()], &orders).unwrap(), ["order.*"]);
        assert_eq!(subscriptions(&[], &orders).unwrap_err().code, "access_denied");
        assert_eq!(subscriptions(&["payment.*".into()], &orders).unwrap_err().code, "access_denied");
        for bad in ["order", "session.*", "order.p*", "order..x"] {
            assert_eq!(subscriptions(&[bad.into()], &orders).unwrap_err().code, "invalid_subscription", "{bad}");
        }
        assert!(matches("order.*", "order.placed") && matches("*.placed", "order.placed") && matches("*", "a.b"));
        assert!(!matches("order.*", "orders.placed"));
        assert_eq!(event_permission("session.created"), None);
        assert_eq!(event_permission("webhook_endpoint.created"), None);
    }

    #[test]
    fn signatures_cover_timestamp_and_body() {
        let sig = signature(b"key", 1, b"{}");
        assert_eq!(sig.len(), 64);
        assert_ne!(sig, signature(b"key", 2, b"{}"));
        assert_ne!(sig, signature(b"key", 1, b"{ }"));
        let id = Uuid::from_u128(0x0189_0a5d_ac96_7000_8000_0000_0000_0000);
        assert_eq!(created(id), "2023-06-30T03:34:18.518Z");
    }
}
