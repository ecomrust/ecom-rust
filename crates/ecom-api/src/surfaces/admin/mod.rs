pub mod auth;
pub mod b2b;
mod catalog;
pub mod companies;
pub mod customers;
pub mod delivery;
pub mod digital;
pub mod fulfillments;
pub mod imports;
mod inventory;
pub mod loyalty;
pub mod marketplace;
pub mod payments;
pub mod pricing;
pub mod returns;
mod settings;
pub mod store_plugins;
pub mod webhooks;

pub use catalog::*;
pub use inventory::*;
pub use settings::*;

use crate::error::ApiError;
use crate::purchase::{self, order_json};
use crate::state::AppState;
use axum::Json;
use axum::extract::{Path, State};
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct AdminSkeleton {
    pub ok: bool,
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

pub(super) fn admin_tenant(
    req: &axum::extract::Request,
) -> Result<ecom_kernel::TenantContext, ApiError> {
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

#[utoipa::path(get, path = "/api/v1/admin/orders", params(("filter[customer_id][eq]" = Option<String>, Query)), responses((status = 200, description = "Admin orders")), tag = "admin")]
pub async fn orders_index(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ctx = admin_tenant(&req)?;
    let customer = inventory::Params::of(&req).id("filter[customer_id][eq]")?;
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let orders = match customer {
        Some(customer) => {
            ecom_orders::admin_customer_orders(&tx, &state.kernel.ports, customer).await
        }
        None => ecom_orders::admin_list_orders(&tx, &state.kernel.ports).await,
    }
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
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let order = ecom_orders::admin_order(&tx, &state.kernel.ports, id)
        .await
        .map_err(ApiError::from_workflow)?;
    // Payments stay on their own route behind read_payments.
    purchase::order_detail(tx, &order, false).await.map(Json)
}

#[utoipa::path(post, path = "/api/v1/admin/orders/{id}/cancel", responses((status = 200, description = "Order canceled")), tag = "admin")]
pub async fn orders_cancel(
    State(state): State<AppState>,
    Path(id): Path<uuid::Uuid>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ctx = admin_tenant(&req)?;
    let mut tx = state
        .db
        .begin(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    if let Some(claim) = req
        .extensions()
        .get::<crate::idempotency::IdempotencyClaim>()
    {
        crate::idempotency::mark_committed(&tx, claim.id).await?;
    }
    let order = ecom_orders::cancel_order(&mut tx, &state.kernel.ports, id)
        .await
        .map_err(ApiError::from_workflow)?;
    // Payments stay on their own route behind read_payments.
    purchase::order_detail(tx, &order, false).await.map(Json)
}

#[utoipa::path(get, path = "/api/v1/admin/orders/{id}/payments", responses((status = 200, description = "Order payments")), tag = "admin")]
pub async fn orders_payments(
    State(state): State<AppState>,
    Path(id): Path<uuid::Uuid>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ctx = admin_tenant(&req)?;
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let order = ecom_orders::admin_order(&tx, &state.kernel.ports, id)
        .await
        .map_err(ApiError::from_workflow)?;
    let payments = ecom_payments::reads::for_order(&tx, id)
        .await
        .map_err(ApiError::from_workflow)?;
    let actions = ecom_payments::lifecycle::actions(&tx, id, &order.status)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(purchase::list(
        payments
            .iter()
            .map(|p| purchase::admin_payment_json(p, &actions))
            .collect(),
    )))
}

#[utoipa::path(get, path = "/api/v1/admin/files/{id}/download", responses((status = 200, description = "Signed private file URL and its expiry")), tag = "admin")]
pub async fn files_download(
    State(state): State<AppState>,
    Path(id): Path<uuid::Uuid>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ctx = admin_tenant(&req)?;
    state
        .kernel
        .ports
        .file
        .open_private(&ctx, id)
        .await
        .map_err(ApiError::from_workflow)?;
    Ok(Json(crate::files::private_download(
        &state,
        ctx.store_id(),
        id,
    )))
}
