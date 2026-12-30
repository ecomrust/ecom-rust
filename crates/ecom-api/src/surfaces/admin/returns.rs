use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use ecom_fulfillment::{ReceiveInput, RefundInput, ReturnInput};
use ecom_kernel::Tx;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::admin_tenant;
use crate::error::ApiError;
use crate::purchase::list;
use crate::state::AppState;

fn fail(err: ecom_kernel::ports::dto::WorkflowError) -> ApiError {
    ApiError::from_workflow(err)
}

async fn begin(state: &AppState, req: Request, order: Uuid) -> Result<Tx, ApiError> {
    let ctx = admin_tenant(&req)?;
    let claim = req
        .extensions()
        .get::<crate::idempotency::IdempotencyClaim>()
        .map(|claim| claim.id);
    drop(req);
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    if let Some(claim) = claim {
        crate::idempotency::mark_committed(&tx, claim).await?;
    }
    state
        .kernel
        .ports
        .order
        .lock(&mut tx, order)
        .await
        .map_err(fail)?;
    ecom_orders::admin_order(&tx, &state.kernel.ports, order)
        .await
        .map_err(fail)?;
    Ok(tx)
}

async fn body<T: Default + serde::de::DeserializeOwned>(req: &mut Request) -> Result<T, ApiError> {
    let bytes = axum::body::to_bytes(std::mem::take(req.body_mut()), 64 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    if bytes.is_empty() {
        Ok(T::default())
    } else {
        serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())
    }
}

fn json_of(record: ecom_fulfillment::ReturnRecord) -> Value {
    json!(record)
}

#[utoipa::path(get, path = "/api/v1/admin/orders/{id}/returns", responses((status = 200, description = "Order returns")), tag = "admin")]
pub async fn returns_index(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let tx = begin(&state, req, id).await?;
    let found = ecom_fulfillment::list(&tx, id).await.map_err(fail)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(list(found.into_iter().map(json_of).collect())))
}

#[utoipa::path(post, path = "/api/v1/admin/orders/{id}/returns", responses((status = 201, description = "Return created")), tag = "admin")]
pub async fn returns_create(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    mut req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let input: ReturnInput = body(&mut req).await.unwrap_or_default();
    let mut tx = begin(&state, req, id).await?;
    let created = ecom_fulfillment::create(&mut tx, &state.kernel.ports, id, input, true)
        .await
        .map_err(fail)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok((StatusCode::CREATED, Json(json_of(created))))
}

async fn act(
    state: AppState,
    order: Uuid,
    rid: Uuid,
    req: Request,
    kind: &str,
) -> Result<Json<Value>, ApiError> {
    let mut req = req;
    let receive: ReceiveInput = if kind == "receive" { body(&mut req).await? } else { ReceiveInput::default() };
    let refund: RefundInput = if kind == "refund" { body(&mut req).await? } else { RefundInput::default() };
    #[derive(Default, Deserialize)]
    struct Cancel {
        reason: Option<String>,
    }
    let cancel: Cancel = if kind == "cancel" { body(&mut req).await? } else { Cancel::default() };
    let mut tx = begin(&state, req, order).await?;
    let ports = &state.kernel.ports;
    let (record, refunds) = match kind {
        "approve" => (ecom_fulfillment::approve(&mut tx, ports, order, rid).await.map_err(fail)?, Vec::new()),
        "receive" => (ecom_fulfillment::receive(&mut tx, ports, order, rid, receive).await.map_err(fail)?, Vec::new()),
        "cancel" => (ecom_fulfillment::cancel(&mut tx, ports, order, rid, cancel.reason).await.map_err(fail)?, Vec::new()),
        "refund" => ecom_fulfillment::prepare_refund(&mut tx, ports, order, rid, refund).await.map_err(fail)?,
        _ => return Err(ApiError::not_found()),
    };
    let ctx = tx.ctx().clone();
    tx.commit().await.map_err(|_| ApiError::internal())?;
    if !refunds.is_empty() {
        ports.payment.execute_refunds(&ctx, ports, &refunds).await.map_err(fail)?;
    }
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    let record = if kind == "refund" {
        ecom_fulfillment::load(&tx, order, rid).await.map_err(fail)?
    } else {
        record
    };
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(json_of(record)))
}

#[utoipa::path(post, path = "/api/v1/admin/orders/{id}/returns/{rid}/approve", responses((status = 200, description = "Return approved")), tag = "admin")]
pub async fn returns_approve(State(state): State<AppState>, Path((id, rid)): Path<(Uuid, Uuid)>, req: Request) -> Result<Json<Value>, ApiError> {
    act(state, id, rid, req, "approve").await
}

#[utoipa::path(post, path = "/api/v1/admin/orders/{id}/returns/{rid}/receive", responses((status = 200, description = "Return received")), tag = "admin")]
pub async fn returns_receive(State(state): State<AppState>, Path((id, rid)): Path<(Uuid, Uuid)>, req: Request) -> Result<Json<Value>, ApiError> {
    act(state, id, rid, req, "receive").await
}

#[utoipa::path(post, path = "/api/v1/admin/orders/{id}/returns/{rid}/refund", responses((status = 200, description = "Return refunded")), tag = "admin")]
pub async fn returns_refund(State(state): State<AppState>, Path((id, rid)): Path<(Uuid, Uuid)>, req: Request) -> Result<Json<Value>, ApiError> {
    act(state, id, rid, req, "refund").await
}

#[utoipa::path(post, path = "/api/v1/admin/orders/{id}/returns/{rid}/cancel", responses((status = 200, description = "Return canceled")), tag = "admin")]
pub async fn returns_cancel(State(state): State<AppState>, Path((id, rid)): Path<(Uuid, Uuid)>, req: Request) -> Result<Json<Value>, ApiError> {
    act(state, id, rid, req, "cancel").await
}

#[utoipa::path(get, path = "/api/v1/admin/return_reasons", responses((status = 200, description = "Return reasons")), tag = "admin")]
pub async fn return_reasons_index(State(state): State<AppState>, req: Request) -> Result<Json<Value>, ApiError> {
    let ctx = admin_tenant(&req)?;
    let tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    let found = ecom_fulfillment::list_reasons(&tx).await.map_err(fail)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(list(found.into_iter().map(|r| json!(r)).collect())))
}
