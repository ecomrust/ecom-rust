use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use ecom_kernel::Tx;
use ecom_kernel::ports::dto::RefundPlan;
use ecom_payments::lifecycle::{self, Operation, RefundBody};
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
