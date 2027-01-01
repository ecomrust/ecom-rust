use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use ecom_kernel::ports::dto::WorkflowError;
use ecom_kernel::{TenantContext, Tx};
use ecom_payments::Payments;
use ecom_payments::sessions::{self, SessionBody};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{actor, cart_context, refresh_for};
use crate::error::ApiError;
use crate::idempotency::{self, IdempotencyClaim};
use crate::middleware::RequestAuth;
use crate::purchase;
use crate::state::AppState;

#[derive(Deserialize)]
struct SessionInput {
    payment_method_id: Uuid,
    return_url: String,
    expected_amount_due: Option<String>,
}

#[derive(Default, Deserialize)]
struct CompleteInput {
    client_data: Option<serde_json::Map<String, Value>>,
}

fn id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| ApiError::not_found())
}

pub(super) fn payments(state: &AppState) -> Payments {
    Payments::new(state.db.clone(), state.kernel.plugins.clone())
}

fn context(auth: &RequestAuth) -> Result<TenantContext, ApiError> {
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    Ok(TenantContext::new(store_id, actor(auth)))
}

async fn authorize(tx: &Tx, cart: Uuid, auth: &RequestAuth, channel_id: Uuid) -> Result<(), ApiError> {
    ecom_checkout::authorize(tx, cart, auth.cart_token.as_deref(), auth.customer_id)
        .await
        .map_err(ApiError::from_workflow)?;
    ecom_checkout::require_channel(tx, cart, channel_id)
        .await
        .map_err(ApiError::from_workflow)
}

async fn bytes(req: Request) -> Result<axum::body::Bytes, ApiError> {
    axum::body::to_bytes(req.into_body(), 64 * 1024).await.map_err(|_| ApiError::validation())
}

/// A provider outage leaves the session repeatable, so the same idempotency key may try again.
async fn outcome(state: &AppState, claim: Option<&IdempotencyClaim>, result: Result<SessionBody, WorkflowError>) -> Result<SessionBody, ApiError> {
    match result {
        Ok(session) => Ok(session),
        Err(e) => {
            if e.code == "provider_unavailable"
                && let Some(claim) = claim
            {
                idempotency::release(state, claim).await?;
            }
            Err(ApiError::from_workflow(e))
        }
    }
}

fn session_json(s: &SessionBody) -> Value {
    json!({
        "id": s.id,
        "status": s.status,
        "amount": s.amount,
        "currency": s.currency,
        "payment_method_id": s.payment_method_id,
        "cart_id": s.cart_id,
        "order_id": s.order_id,
        "external_id": s.external_id,
        "client_data": s.client_data,
        "expires_at": s.expires_at,
        "failure_kind": s.failure_kind,
        "payment": s.payment.as_ref().map(purchase::payment_json),
    })
}

#[utoipa::path(post, path = "/api/v1/store/carts/{id}/payment_sessions", responses((status = 201, description = "Payment session created")), tag = "store")]
pub async fn payment_sessions_create(
    State(state): State<AppState>,
    Path(cart): Path<String>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let cart = id(&cart)?;
    let (auth, locale, claim) = cart_context(&req)?;
    let ctx = context(&auth)?;
    let input: SessionInput = serde_json::from_slice(&bytes(req).await?).map_err(|_| ApiError::validation())?;
    let payments = payments(&state);
    let ports = &state.kernel.ports;
    refresh_for(&state, &ctx, &auth, cart, locale.channel_id).await?;
    let provider = payments.provider(&ctx, input.payment_method_id).await.map_err(ApiError::from_workflow)?;
    let mut attempts = 0;
    let mut tx = loop {
        attempts += 1;
        let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
        if let Some(claim) = &claim {
            idempotency::mark_committed(&tx, claim.id).await?;
        }
        authorize(&tx, cart, &auth, locale.channel_id).await?;
        ports.cart.lock(&mut tx, cart).await.map_err(ApiError::from_workflow)?;
        if !ecom_checkout::delivery_stale(&tx, ports, cart).await.map_err(ApiError::from_workflow)? {
            break tx;
        }
        tx.rollback().await.map_err(|_| ApiError::internal())?;
        if attempts == 3 {
            return Err(ApiError::from_workflow(WorkflowError::new("cart_changed", "cart delivery keeps changing")));
        }
        refresh_for(&state, &ctx, &auth, cart, locale.channel_id).await?;
    };
    let owner = match ecom_checkout::prepare_payment(&mut tx, ports, cart, auth.customer_id, input.expected_amount_due.as_deref()).await.map_err(ApiError::from_workflow)? {
        ecom_checkout::Prepared::Ready(owner) => owner,
        ecom_checkout::Prepared::Lost(err) => {
            tx.commit().await.map_err(|_| ApiError::internal())?;
            return Err(ApiError::from_workflow(err));
        }
    };
    let opened = sessions::open(&mut tx, ports, cart, input.payment_method_id, &input.return_url, provider.as_ref())
        .await
        .map_err(ApiError::from_workflow)?;
    if let Some(owner) = owner {
        sessions::authorize_stored_value(&tx, &opened, owner).await.map_err(ApiError::from_workflow)?;
    }
    tx.commit().await.map_err(|_| ApiError::internal())?;
    let session = outcome(&state, claim.as_ref(), payments.start_session(&ctx, opened).await).await?;
    Ok((StatusCode::CREATED, Json(session_json(&session))))
}

#[utoipa::path(get, path = "/api/v1/store/carts/{id}/payment_sessions/{session_id}", responses((status = 200, description = "Payment session")), tag = "store")]
pub async fn payment_sessions_show(
    State(state): State<AppState>,
    Path((cart, session)): Path<(String, String)>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let (cart, session) = (id(&cart)?, id(&session)?);
    let (auth, locale, _) = cart_context(&req)?;
    let ctx = context(&auth)?;
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    authorize(&tx, cart, &auth, locale.channel_id).await?;
    let found = sessions::get(&tx, cart, session).await.map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(session_json(&found)))
}

#[utoipa::path(post, path = "/api/v1/store/carts/{id}/payment_sessions/{session_id}/complete", responses((status = 200, description = "Payment session completed")), tag = "store")]
pub async fn payment_sessions_complete(
    State(state): State<AppState>,
    Path((cart, session)): Path<(String, String)>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let (cart, session) = (id(&cart)?, id(&session)?);
    let (auth, locale, claim) = cart_context(&req)?;
    let ctx = context(&auth)?;
    let raw = bytes(req).await?;
    let input: CompleteInput =
        if raw.is_empty() { CompleteInput::default() } else { serde_json::from_slice(&raw).map_err(|_| ApiError::validation())? };
    let client_data = Value::Object(input.client_data.unwrap_or_default());
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    if let Some(claim) = &claim {
        idempotency::mark_committed(&tx, claim.id).await?;
    }
    authorize(&tx, cart, &auth, locale.channel_id).await?;
    let claimed = sessions::claim_completion(&mut tx, cart, session).await.map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    let finished = payments(&state).finish_session(&ctx, &state.kernel.ports, claimed, &client_data).await;
    let done = outcome(&state, claim.as_ref(), finished).await?;
    Ok(Json(session_json(&done)))
}

/// The method a plain cart payment would use, checked before the payment's transaction.
pub(super) struct Checked {
    pub method: Uuid,
    refusal: Option<WorkflowError>,
}

impl Checked {
    /// Refuse a session method unless the locked, refreshed cart owes nothing.
    pub(super) async fn check(&mut self, tx: &Tx, cart: Uuid) -> Result<(), ApiError> {
        match self.refusal.take() {
            Some(error) if !sessions::owes_nothing(tx, cart).await.map_err(ApiError::from_workflow)? => {
                Err(ApiError::from_workflow(error))
            }
            _ => Ok(()),
        }
    }
}

pub(super) async fn check_method(
    state: &AppState,
    ctx: &TenantContext,
    auth: &RequestAuth,
    cart: Uuid,
    method: Option<Uuid>,
) -> Result<Option<Checked>, ApiError> {
    let tx = state.db.begin_read(ctx).await.map_err(|_| ApiError::internal())?;
    ecom_checkout::authorize(&tx, cart, auth.cart_token.as_deref(), auth.customer_id)
        .await
        .map_err(ApiError::from_workflow)?;
    let methods = ecom_payments::reads::storefront_methods(&tx).await.map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    let Some(chosen) = methods.iter().find(|m| method.is_none_or(|wanted| wanted == m.id)) else {
        return Ok(None);
    };
    let refusal = if chosen.storefront_adapter.is_some() {
        None
    } else {
        match payments(state).provider_info(&chosen.provider).await {
            None => Some(WorkflowError::new("provider_unavailable", "payment provider is unavailable")),
            Some(info) if sessions::requires_session(&info) => {
                Some(WorkflowError::new("session_required", "payment method requires a session"))
            }
            Some(_) => None,
        }
    };
    Ok(Some(Checked { method: chosen.id, refusal }))
}
