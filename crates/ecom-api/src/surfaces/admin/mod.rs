mod catalog;

pub use catalog::*;

use crate::error::ApiError;
use crate::state::AppState;
use axum::Json;
use axum::extract::{Path, State};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct AdminSkeleton {
    pub ok: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
}

#[derive(Serialize, ToSchema)]
pub struct LoginResponse {
    pub access_token: String,
}

#[utoipa::path(
    get,
    path = "/api/v1/admin",
    responses((status = 200, description = "Admin skeleton", body = AdminSkeleton)),
    tag = "admin"
)]
pub async fn admin_get() -> Json<AdminSkeleton> {
    Json(AdminSkeleton { ok: true })
}

#[utoipa::path(
    post,
    path = "/api/v1/admin/auth/login",
    request_body = LoginRequest,
    responses((status = 200, description = "Staff login", body = LoginResponse)),
    tag = "admin"
)]
pub async fn login(
    State(state): State<AppState>,
    Json(body): Json<LoginRequest>,
) -> Result<Json<LoginResponse>, ApiError> {
    let result = ecom_identity::login(&state.db, &state.keys, &body.email, &body.password)
        .await
        .map_err(|err| {
            if err.code == "invalid_credentials" {
                ApiError::invalid_credentials()
            } else {
                ApiError::internal()
            }
        })?;
    Ok(Json(LoginResponse {
        access_token: result.access_token,
    }))
}

fn admin_tenant(req: &axum::extract::Request) -> Result<ecom_kernel::TenantContext, ApiError> {
    let auth = req
        .extensions()
        .get::<crate::middleware::RequestAuth>()
        .ok_or_else(ApiError::internal)?;
    let store_id = auth.store_id.ok_or_else(ApiError::store_required)?;
    let actor = auth
        .user_id
        .map(|id| format!("user:{id}"))
        .unwrap_or_else(|| "staff".into());
    Ok(ecom_kernel::TenantContext::new(store_id, actor))
}

fn order_json(order: &ecom_orders::OrderBody) -> serde_json::Value {
    serde_json::json!({
        "id": order.id,
        "number": order.number,
        "status": order.status,
        "payment_status": order.payment_status,
        "cart_id": order.cart_id,
        "email": order.email,
        "currency": order.currency,
        "total": order.total,
        "total_quantity": order.total_quantity,
    })
}

#[utoipa::path(get, path = "/api/v1/admin/orders", responses((status = 200, description = "Admin orders")), tag = "admin")]
pub async fn orders_index(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ctx = admin_tenant(&req)?;
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    let orders = ecom_orders::list_orders(&tx)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(serde_json::json!({
        "data": orders.iter().map(order_json).collect::<Vec<_>>(),
    })))
}

#[utoipa::path(get, path = "/api/v1/admin/orders/{id}", responses((status = 200, description = "Admin order")), tag = "admin")]
pub async fn orders_show(
    State(state): State<AppState>,
    Path(id): Path<uuid::Uuid>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ctx = admin_tenant(&req)?;
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    let order = ecom_orders::load_order(&tx, id)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(order_json(&order)))
}

#[utoipa::path(post, path = "/api/v1/admin/orders/{id}/cancel", responses((status = 200, description = "Order canceled")), tag = "admin")]
pub async fn orders_cancel(
    State(state): State<AppState>,
    Path(id): Path<uuid::Uuid>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ctx = admin_tenant(&req)?;
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    if let Some(claim) = req
        .extensions()
        .get::<crate::idempotency::IdempotencyClaim>()
    {
        crate::idempotency::mark_committed(&tx, claim.id).await?;
    }
    let order = ecom_orders::cancel_order(&mut tx, &state.kernel.ports, id)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(order_json(&order)))
}
