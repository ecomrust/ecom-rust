use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use ecom_kernel::Tx;
use ecom_kernel::permissions::PermissionSet;
use ecom_platform::webhooks::{self, Delivery, Endpoint, EndpointPatch, NewEndpoint, Page};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use utoipa::ToSchema;
use uuid::Uuid;

use super::admin_tenant;
use super::inventory::{Params, commit, read, write, write_optional};
use crate::error::ApiError;
use crate::state::AppState;

type Reply = Result<Json<Value>, ApiError>;

fn nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WebhookEndpointBody {
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub name: Option<Option<String>>,
    /// An HTTPS address. Required on create.
    pub url: Option<String>,
    /// Event patterns such as `order.*`. Empty subscribes to every event.
    pub subscriptions: Option<Vec<String>>,
    /// Create only.
    pub active: Option<bool>,
}

#[derive(Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DisableWebhookBody {
    pub reason: Option<String>,
}

fn permissions(req: &Request) -> Result<PermissionSet, ApiError> {
    req.extensions()
        .get::<crate::middleware::RequestAuth>()
        .map(|auth| auth.permissions.clone())
        .ok_or_else(ApiError::internal)
}

fn endpoint_json(e: &Endpoint) -> Value {
    json!(e)
}

fn with_secret(e: &Endpoint, secret: String) -> Value {
    let mut body = endpoint_json(e);
    body["secret"] = secret.into();
    body
}

/// A delivery shows its payload only to callers who may read its event.
fn delivery_json(d: &Delivery, perms: &PermissionSet) -> Value {
    let mut body = json!(d);
    if !webhooks::may_read(perms, &d.event_name) {
        let fields = body.as_object_mut().expect("delivery object");
        fields.remove("payload");
        fields.remove("response_body");
    }
    body
}

fn list<T>(page: Page<T>, render: impl Fn(&T) -> Value) -> Json<Value> {
    Json(json!({
        "data": page.data.iter().map(render).collect::<Vec<_>>(),
        "meta": {
            "next_cursor": page.next_cursor.map(|id| id.to_string()),
            "has_more": page.next_cursor.is_some(),
        }
    }))
}

fn status_filter(params: &Params) -> Result<Option<&str>, ApiError> {
    let status = params.get("filter[status][eq]");
    if status.is_some_and(|s| !s.bytes().all(|b| b.is_ascii_lowercase())) {
        return Err(ApiError::validation().with_field("filter[status][eq]", "is not a status"));
    }
    Ok(status)
}

/// Read the body and check its URL before any transaction opens.
async fn checked<T: DeserializeOwned>(
    state: &AppState,
    req: Request,
    existing: Option<Uuid>,
    url: impl Fn(&T) -> Option<&str>,
) -> Result<(Tx, T, Option<webhooks::CheckedUrl>), ApiError> {
    let ctx = admin_tenant(&req)?;
    let claim = req.extensions().get::<crate::idempotency::IdempotencyClaim>().map(|c| c.id);
    let bytes = axum::body::to_bytes(req.into_body(), 64 * 1024).await.map_err(|_| ApiError::validation())?;
    let body: T = serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?;
    let runtime = &state.kernel.ports.webhooks;
    let checked = match (url(&body), existing) {
        (Some(raw), Some(id)) => {
            let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
            let stored = webhooks::get_endpoint(&tx, id).await;
            let stored = done(tx, stored).await?;
            Some(webhooks::recheck_url(runtime, raw, &stored.url).await.map_err(ApiError::from_workflow)?)
        }
        (Some(raw), None) => Some(webhooks::check_url(runtime, raw).await.map_err(ApiError::from_workflow)?),
        (None, _) => None,
    };
    let tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    if let Some(claim) = claim {
        crate::idempotency::mark_committed(&tx, claim).await?;
    }
    Ok((tx, body, checked))
}

async fn done<T>(tx: Tx, result: Result<T, ecom_kernel::ports::dto::WorkflowError>) -> Result<T, ApiError> {
    let value = result.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(value)
}

#[utoipa::path(get, path = "/api/v1/admin/webhook_endpoints", params(("filter[status][eq]" = Option<String>, Query), ("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Webhook endpoints")), tag = "admin")]
pub async fn webhook_endpoints_index(State(state): State<AppState>, req: Request) -> Reply {
    let params = Params::of(&req);
    let paging = params.paging()?;
    let tx = read(&state, req).await?;
    let page = webhooks::list_endpoints(&tx, status_filter(&params)?, paging.cursor, paging.limit).await;
    Ok(list(done(tx, page).await?, endpoint_json))
}

#[utoipa::path(post, path = "/api/v1/admin/webhook_endpoints", request_body = WebhookEndpointBody, responses((status = 201, description = "Webhook endpoint created with its secret")), tag = "admin")]
pub async fn webhook_endpoints_create(State(state): State<AppState>, req: Request) -> Result<(StatusCode, Json<Value>), ApiError> {
    let perms = permissions(&req)?;
    let (mut tx, body, url) = checked::<WebhookEndpointBody>(&state, req, None, |b| b.url.as_deref()).await?;
    let url = url.ok_or_else(|| ApiError::validation().with_field("url", "is required"))?;
    let input = NewEndpoint {
        name: body.name.flatten(),
        url,
        subscriptions: body.subscriptions.unwrap_or_default(),
        active: body.active.unwrap_or(true),
    };
    let created = webhooks::create(&mut tx, &state.kernel.ports.webhooks, &perms, input).await;
    let (endpoint, secret) = done(tx, created).await?;
    Ok((StatusCode::CREATED, Json(with_secret(&endpoint, secret))))
}

#[utoipa::path(get, path = "/api/v1/admin/webhook_endpoints/{id}", responses((status = 200, description = "Webhook endpoint")), tag = "admin")]
pub async fn webhook_endpoints_show(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    let found = webhooks::get_endpoint(&tx, id).await;
    Ok(Json(endpoint_json(&done(tx, found).await?)))
}

#[utoipa::path(patch, path = "/api/v1/admin/webhook_endpoints/{id}", request_body = WebhookEndpointBody, responses((status = 200, description = "Webhook endpoint updated")), tag = "admin")]
pub async fn webhook_endpoints_update(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let perms = permissions(&req)?;
    let (mut tx, body, url) = checked::<WebhookEndpointBody>(&state, req, Some(id), |b| b.url.as_deref()).await?;
    if body.active.is_some() {
        return Err(ApiError::validation().with_field("active", "use enable or disable"));
    }
    let patch = EndpointPatch { name: body.name, url, subscriptions: body.subscriptions };
    let updated = webhooks::update(&mut tx, &perms, id, patch).await;
    Ok(Json(endpoint_json(&done(tx, updated).await?)))
}

#[utoipa::path(delete, path = "/api/v1/admin/webhook_endpoints/{id}", responses((status = 204, description = "Webhook endpoint deleted")), tag = "admin")]
pub async fn webhook_endpoints_destroy(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    let deleted = webhooks::delete(&mut tx, id).await;
    done(tx, deleted).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(post, path = "/api/v1/admin/webhook_endpoints/{id}/enable", responses((status = 200, description = "Webhook endpoint enabled")), tag = "admin")]
pub async fn webhook_endpoints_enable(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let perms = permissions(&req)?;
    let mut tx = write(&state, req).await?;
    let enabled = webhooks::enable(&mut tx, &perms, id).await;
    Ok(Json(endpoint_json(&done(tx, enabled).await?)))
}

#[utoipa::path(post, path = "/api/v1/admin/webhook_endpoints/{id}/disable", request_body = DisableWebhookBody, responses((status = 200, description = "Webhook endpoint disabled")), tag = "admin")]
pub async fn webhook_endpoints_disable(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let (mut tx, body): (Tx, DisableWebhookBody) = write_optional(&state, req).await?;
    let disabled = webhooks::disable(&mut tx, id, body.reason).await;
    Ok(Json(endpoint_json(&done(tx, disabled).await?)))
}

#[utoipa::path(post, path = "/api/v1/admin/webhook_endpoints/{id}/rotate_secret", responses((status = 200, description = "Webhook endpoint with its new secret")), tag = "admin")]
pub async fn webhook_endpoints_rotate_secret(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let perms = permissions(&req)?;
    let mut tx = write(&state, req).await?;
    let rotated = webhooks::rotate_secret(&mut tx, &state.kernel.ports.webhooks, &perms, id).await;
    let (endpoint, secret) = done(tx, rotated).await?;
    Ok(Json(with_secret(&endpoint, secret)))
}

#[utoipa::path(post, path = "/api/v1/admin/webhook_endpoints/{id}/send_test", responses((status = 200, description = "Test delivery queued")), tag = "admin")]
pub async fn webhook_endpoints_send_test(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let perms = permissions(&req)?;
    let mut tx = write(&state, req).await?;
    let queued = webhooks::send_test(&mut tx, id).await;
    Ok(Json(delivery_json(&done(tx, queued).await?, &perms)))
}

#[utoipa::path(get, path = "/api/v1/admin/webhook_endpoints/{id}/deliveries", params(("filter[status][eq]" = Option<String>, Query), ("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Webhook deliveries")), tag = "admin")]
pub async fn webhook_deliveries_index(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let perms = permissions(&req)?;
    let params = Params::of(&req);
    let paging = params.paging()?;
    let tx = read(&state, req).await?;
    let page = webhooks::list_deliveries(&tx, id, status_filter(&params)?, paging.cursor, paging.limit).await;
    Ok(list(done(tx, page).await?, |d| delivery_json(d, &perms)))
}

#[utoipa::path(get, path = "/api/v1/admin/webhook_endpoints/{id}/deliveries/{delivery_id}", responses((status = 200, description = "Webhook delivery")), tag = "admin")]
pub async fn webhook_deliveries_show(State(state): State<AppState>, Path((id, delivery)): Path<(Uuid, Uuid)>, req: Request) -> Reply {
    let perms = permissions(&req)?;
    let tx = read(&state, req).await?;
    webhooks::get_endpoint(&tx, id).await.map_err(ApiError::from_workflow)?;
    let found = webhooks::get_delivery(&tx, id, delivery).await;
    Ok(Json(delivery_json(&done(tx, found).await?, &perms)))
}

#[utoipa::path(post, path = "/api/v1/admin/webhook_endpoints/{id}/deliveries/{delivery_id}/redeliver", responses((status = 200, description = "Redelivery queued")), tag = "admin")]
pub async fn webhook_deliveries_redeliver(State(state): State<AppState>, Path((id, delivery)): Path<(Uuid, Uuid)>, req: Request) -> Reply {
    let perms = permissions(&req)?;
    let mut tx = write(&state, req).await?;
    let queued = webhooks::redeliver(&mut tx, &perms, id, delivery).await;
    Ok(Json(delivery_json(&done(tx, queued).await?, &perms)))
}
