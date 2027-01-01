use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use ecom_fulfillment::ReturnInput;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{actor, cart_context};
use crate::error::ApiError;
use crate::purchase::list;
use crate::state::AppState;

fn fail(err: ecom_kernel::ports::dto::WorkflowError) -> ApiError {
    ApiError::from_workflow(err)
}

fn order_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| ApiError::not_found())
}

#[utoipa::path(get, path = "/api/v1/store/orders/{id}/returns", responses((status = 200, description = "Order returns")), tag = "store")]
pub async fn returns_index(
    State(state): State<AppState>,
    Path(id): Path<String>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let order = order_id(&id)?;
    let (auth, locale, _) = cart_context(&req)?;
    let store = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = ecom_kernel::TenantContext::new(store, actor(&auth));
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    ecom_orders::authorize_shopper(&tx, order, auth.cart_token.as_deref(), auth.customer_id)
        .await
        .map_err(fail)?;
    let placed = ecom_orders::load_order(&tx, order).await.map_err(fail)?;
    if placed.channel_id != locale.channel_id {
        return Err(ApiError::not_found());
    }
    let found = ecom_fulfillment::list(&tx, order).await.map_err(fail)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(list(found.into_iter().map(|record| {
        let mut value = json!(record);
        if let Some(body) = value.as_object_mut() {
            body.remove("memo");
        }
        value
    }).collect())))
}

#[utoipa::path(post, path = "/api/v1/store/orders/{id}/returns", responses((status = 201, description = "Return requested")), tag = "store")]
pub async fn returns_create(
    State(state): State<AppState>,
    Path(id): Path<String>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let order = order_id(&id)?;
    let (auth, locale, claim) = cart_context(&req)?;
    let customer = auth.customer_id.ok_or_else(ApiError::authentication_required)?;
    let store = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let bytes = axum::body::to_bytes(req.into_body(), 64 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let input: ReturnInput = if bytes.is_empty() {
        ReturnInput::default()
    } else {
        serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?
    };
    let ctx = ecom_kernel::TenantContext::new(store, format!("customer:{customer}"));
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    if let Some(claim) = claim {
        crate::idempotency::mark_committed(&tx, claim.id).await?;
    }
    ecom_orders::authorize_shopper(&tx, order, None, Some(customer))
        .await
        .map_err(fail)?;
    let placed = ecom_orders::load_order(&tx, order).await.map_err(fail)?;
    if placed.channel_id != locale.channel_id {
        return Err(ApiError::not_found());
    }
    let created = ecom_fulfillment::create(&mut tx, &state.kernel.ports, order, input, false)
        .await
        .map_err(fail)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok((StatusCode::CREATED, Json(json!(created))))
}

#[utoipa::path(get, path = "/api/v1/store/return_reasons", responses((status = 200, description = "Return reasons")), tag = "store")]
pub async fn return_reasons_index(State(state): State<AppState>, req: Request) -> Result<Json<Value>, ApiError> {
    let (auth, _, _) = cart_context(&req)?;
    let store = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = ecom_kernel::TenantContext::new(store, actor(&auth));
    let tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    let found = ecom_fulfillment::list_reasons(&tx).await.map_err(fail)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(list(found.into_iter().map(|r| json!(r)).collect())))
}
