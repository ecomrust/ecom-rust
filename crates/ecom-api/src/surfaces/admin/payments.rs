use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use ecom_kernel::Tx;
use ecom_kernel::ports::dto::RefundPlan;
use ecom_payments::lifecycle::{self, Operation, RefundBody};
use ecom_payments::methods;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::inventory::{commit, read, write, write_optional, write_with};
use crate::error::ApiError;
use crate::purchase;
use crate::state::AppState;

type Reply = Result<Json<Value>, ApiError>;

#[derive(Default, Deserialize)]
struct CaptureInput {
    amount: Option<String>,
}

#[derive(Deserialize)]
struct RefundInput {
    payment_id: Uuid,
    amount: String,
}

/// Commit the claim, then call the provider with no transaction open.
async fn finish(state: &AppState, tx: Tx, order: Uuid, payment: Uuid, op: Operation) -> Reply {
    let ctx = tx.ctx().clone();
    commit(tx).await?;
    let ports = &state.kernel.ports;
    ecom_payments::Payments::new(state.db.clone(), state.kernel.plugins.clone())
        .run(&ctx, ports, op)
        .await
        .map_err(ApiError::from_workflow)?;
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    let status = ecom_orders::status_of(&tx, order).await.map_err(ApiError::from_workflow)?;
    let payments = ecom_payments::reads::for_order(&tx, order).await.map_err(ApiError::from_workflow)?;
    let actions = lifecycle::actions(&tx, order, &status).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    let body = payments.iter().find(|p| p.id == payment).ok_or_else(ApiError::not_found)?;
    Ok(Json(purchase::admin_payment_json(body, &actions)))
}

#[utoipa::path(post, path = "/api/v1/admin/orders/{id}/payments/{payment_id}/capture", responses((status = 200, description = "Payment captured")), tag = "admin")]
pub async fn payments_capture(
    State(state): State<AppState>,
    Path((id, payment_id)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Reply {
    let (mut tx, input): (Tx, CaptureInput) = write_optional(&state, req).await?;
    lifecycle::require_on(&tx, id, payment_id).await.map_err(ApiError::from_workflow)?;
    let op = lifecycle::claim_capture(&mut tx, payment_id, input.amount.as_deref())
        .await
        .map_err(ApiError::from_workflow)?;
    finish(&state, tx, id, payment_id, op).await
}

#[utoipa::path(post, path = "/api/v1/admin/orders/{id}/payments/{payment_id}/void", responses((status = 200, description = "Payment voided")), tag = "admin")]
pub async fn payments_void(
    State(state): State<AppState>,
    Path((id, payment_id)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Reply {
    let mut tx = write(&state, req).await?;
    lifecycle::require_on(&tx, id, payment_id).await.map_err(ApiError::from_workflow)?;
    let op = lifecycle::claim_void(&mut tx, &state.kernel.ports, payment_id)
        .await
        .map_err(ApiError::from_workflow)?;
    finish(&state, tx, id, payment_id, op).await
}

fn refund_json(r: &RefundBody) -> Value {
    json!({
        "id": r.id,
        "payment_id": r.payment_id,
        "order_id": r.order_id,
        "amount": r.amount,
        "tax_amount": r.tax_amount,
        "currency": r.currency,
        "status": r.status,
        "outcome_unknown": r.outcome_unknown,
        "failure_message": r.failure_message,
        "created_at": r.created_at,
    })
}

#[utoipa::path(get, path = "/api/v1/admin/orders/{id}/refunds", responses((status = 200, description = "Order refunds")), tag = "admin")]
pub async fn refunds_index(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    ecom_orders::admin_order(&tx, &state.kernel.ports, id).await.map_err(ApiError::from_workflow)?;
    let refunds = lifecycle::refunds(&tx, id).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(purchase::list(refunds.iter().map(refund_json).collect())))
}

#[utoipa::path(post, path = "/api/v1/admin/orders/{id}/refunds", responses((status = 201, description = "Refund created")), tag = "admin")]
pub async fn refunds_create(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, input): (Tx, RefundInput) = write_with(&state, req).await?;
    let ports = &state.kernel.ports;
    let plan = RefundPlan {
        order: id,
        amount: input.amount,
        tax: None,
        payment: Some(input.payment_id),
        reason: None,
        return_id: None,
    };
    let ids = ports.payment.reserve_refunds(&mut tx, &plan).await.map_err(ApiError::from_workflow)?;
    let ctx = tx.ctx().clone();
    commit(tx).await?;
    ports.payment.execute_refunds(&ctx, ports, &ids).await.map_err(ApiError::from_workflow)?;
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    let refunds = lifecycle::refunds(&tx, id).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    let refund = refunds.iter().find(|r| ids.contains(&r.id)).ok_or_else(ApiError::not_found)?;
    Ok((StatusCode::CREATED, Json(refund_json(refund))))
}

fn nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PaymentMethodBody {
    /// `ecom.payments:offline` or `ecom.stripe:checkout`. Fixed after creation.
    pub provider: Option<String>,
    pub name: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub description: Option<Option<String>>,
    pub active: Option<bool>,
    /// Provider secrets such as `secret_key` and `webhook_secret`. Blank values keep the stored secret.
    #[serde(default)]
    pub secrets: std::collections::BTreeMap<String, String>,
}

impl From<PaymentMethodBody> for methods::MethodInput {
    fn from(body: PaymentMethodBody) -> Self {
        Self { name: body.name, description: body.description, active: body.active, secrets: body.secrets }
    }
}

fn method_json(state: &AppState, m: &methods::Method) -> Value {
    let base = state.settings.public_url.trim_end_matches('/');
    json!({
        "id": m.id,
        "name": m.name,
        "description": m.description,
        "provider": m.provider,
        "active": m.active,
        "secrets": m.secrets,
        "webhook_url": m.webhook.map(|id| format!("{base}/api/v1/webhooks/{id}")),
        "session_required": m.session_required,
        "storefront_adapter": m.storefront_adapter,
    })
}

async fn provider_info(state: &AppState, provider: &str) -> Option<ecom_kernel::ProviderInfo> {
    ecom_payments::Payments::new(state.db.clone(), state.kernel.plugins.clone()).provider_info(provider).await
}

/// The provider of method `id`, looked up outside any transaction.
async fn method_provider(state: &AppState, ctx: ecom_kernel::TenantContext, id: Uuid) -> Result<Option<ecom_kernel::ProviderInfo>, ApiError> {
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    let method = methods::get(&tx, id).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(provider_info(state, &method.provider).await)
}

#[utoipa::path(get, path = "/api/v1/admin/payment_methods", responses((status = 200, description = "Payment methods")), tag = "admin")]
pub async fn payment_methods_index(State(state): State<AppState>, req: Request) -> Reply {
    let ctx = super::admin_tenant(&req)?;
    let tx = read(&state, req).await?;
    let listed = methods::list(&tx).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    let mut infos = std::collections::HashMap::new();
    for m in &listed {
        if !infos.contains_key(&m.provider) {
            infos.insert(m.provider.clone(), provider_info(&state, &m.provider).await);
        }
    }
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    let mut data = Vec::with_capacity(listed.len());
    for m in listed {
        let info = infos.get(&m.provider).and_then(Option::as_ref);
        let m = methods::describe(&tx, &state.kernel.ports, m, info).await.map_err(ApiError::from_workflow)?;
        data.push(method_json(&state, &m));
    }
    commit(tx).await?;
    Ok(Json(purchase::list(data)))
}

#[utoipa::path(post, path = "/api/v1/admin/payment_methods", request_body = PaymentMethodBody, responses((status = 201, description = "Payment method created")), tag = "admin")]
pub async fn payment_methods_create(State(state): State<AppState>, req: Request) -> Result<(StatusCode, Json<Value>), ApiError> {
    let ctx = super::admin_tenant(&req)?;
    let claim = req.extensions().get::<crate::idempotency::IdempotencyClaim>().map(|c| c.id);
    let bytes = axum::body::to_bytes(req.into_body(), 64 * 1024).await.map_err(|_| ApiError::validation())?;
    let body: PaymentMethodBody = serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?;
    let provider = body.provider.as_deref().unwrap_or_default().trim();
    let info = if provider.is_empty() || provider.len() > 200 || provider.contains('\0') {
        None
    } else {
        provider_info(&state, provider).await
    };
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    if let Some(claim) = claim {
        crate::idempotency::mark_committed(&tx, claim).await?;
    }
    let method = methods::create(&mut tx, &state.kernel.ports, info.as_ref(), body.into()).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok((StatusCode::CREATED, Json(method_json(&state, &method))))
}

#[utoipa::path(get, path = "/api/v1/admin/payment_methods/{id}", responses((status = 200, description = "Payment method")), tag = "admin")]
pub async fn payment_methods_show(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let info = method_provider(&state, super::admin_tenant(&req)?, id).await?;
    let tx = read(&state, req).await?;
    let method = methods::get(&tx, id).await.map_err(ApiError::from_workflow)?;
    let method = methods::describe(&tx, &state.kernel.ports, method, info.as_ref()).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(method_json(&state, &method)))
}

#[utoipa::path(patch, path = "/api/v1/admin/payment_methods/{id}", request_body = PaymentMethodBody, responses((status = 200, description = "Payment method updated")), tag = "admin")]
pub async fn payment_methods_update(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let info = method_provider(&state, super::admin_tenant(&req)?, id).await?;
    let (mut tx, body): (Tx, PaymentMethodBody) = write_with(&state, req).await?;
    if body.provider.is_some() {
        return Err(ApiError::from_workflow(ecom_kernel::ports::dto::WorkflowError::invalid("provider", "provider cannot be changed")));
    }
    let method = methods::update(&mut tx, &state.kernel.ports, id, info.as_ref(), body.into()).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(method_json(&state, &method)))
}

#[utoipa::path(delete, path = "/api/v1/admin/payment_methods/{id}", responses((status = 204, description = "Payment method deleted")), tag = "admin")]
pub async fn payment_methods_destroy(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    methods::delete(&mut tx, id).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/api/v1/admin/payment_providers", responses((status = 200, description = "Installed payment providers")), tag = "admin")]
pub async fn payment_providers_index(State(state): State<AppState>, req: Request) -> Reply {
    super::admin_tenant(&req)?;
    drop(req);
    let providers = methods::providers(&state.kernel.plugins).await;
    let data = providers
        .iter()
        .map(|info| {
            json!({
                "provider": methods::canonical(info),
                "label": info.label.as_deref().unwrap_or(&info.key),
                "secrets": info.secrets,
            })
        })
        .collect();
    Ok(Json(purchase::list(data)))
}
