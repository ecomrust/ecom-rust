use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use ecom_fulfillment::{FulfillInput, OrderFulfillment, TrackingInput};
use ecom_kernel::Tx;
use ecom_kernel::ports::dto::WorkflowError;
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

use super::admin_tenant;
use crate::error::ApiError;
use crate::purchase::{list, order_fulfillment_json};
use crate::state::AppState;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FulfillItemBody {
    #[schema(value_type = String)]
    pub line_item_id: Uuid,
    pub quantity: i32,
}

#[derive(Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FulfillBody {
    /// Units to ship per line item. Omitted ships every unit.
    pub items: Option<Vec<FulfillItemBody>>,
    pub tracking_number: Option<String>,
    pub carrier: Option<String>,
    /// Whether the customer is emailed about the shipment. Defaults to true.
    pub notify_customer: Option<bool>,
}

fn nullable<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TrackingBody {
    pub tracking_number: Option<String>,
    /// Null clears the carrier.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub carrier: Option<Option<String>>,
}

fn error(err: WorkflowError) -> ApiError {
    match err.code {
        // Checkout reports this as out_of_stock; staff need the fulfillment code.
        "insufficient_stock" => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "insufficient_stock",
            "The location does not have enough stock",
        ),
        _ => ApiError::from_workflow(err),
    }
}

/// Open a write transaction on a visible order.
async fn begin(state: &AppState, req: Request, order: Uuid) -> Result<Tx, ApiError> {
    let ctx = admin_tenant(&req)?;
    let claim = req
        .extensions()
        .get::<crate::idempotency::IdempotencyClaim>()
        .map(|claim| claim.id);
    drop(req);
    let mut tx = state
        .db
        .begin(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    if let Some(claim) = claim {
        crate::idempotency::mark_committed(&tx, claim).await?;
    }
    // Take the order lock before any read, so a SQLite writer never has to upgrade.
    state
        .kernel
        .ports
        .order
        .lock(&mut tx, order)
        .await
        .map_err(error)?;
    ecom_orders::admin_order(&tx, &state.kernel.ports, order)
        .await
        .map_err(error)?;
    Ok(tx)
}

async fn write<T: Default + serde::de::DeserializeOwned>(
    state: &AppState,
    mut req: Request,
    order: Uuid,
) -> Result<(Tx, T), ApiError> {
    let body = std::mem::take(req.body_mut());
    let bytes = axum::body::to_bytes(body, 64 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let input = if bytes.is_empty() {
        T::default()
    } else {
        serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?
    };
    Ok((begin(state, req, order).await?, input))
}

/// Admin fulfillments carry their location's name, which `read_fulfillments` alone cannot look up.
async fn render(
    state: &AppState,
    tx: Tx,
    found: &[OrderFulfillment],
) -> Result<Vec<Value>, ApiError> {
    let mut ids: Vec<Uuid> = found.iter().map(|f| f.stock_location_id).collect();
    ids.sort();
    ids.dedup();
    let locations = if ids.is_empty() {
        Default::default()
    } else {
        state
            .kernel
            .ports
            .inventory
            .locations(&tx, &ids)
            .await
            .map_err(error)?
    };
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(found
        .iter()
        .map(|f| {
            let mut body = order_fulfillment_json(f);
            body["stock_location_name"] = locations
                .get(&f.stock_location_id)
                .map(|l| l.name.as_str())
                .into();
            body
        })
        .collect())
}

async fn done(
    state: &AppState,
    tx: Tx,
    f: Result<OrderFulfillment, WorkflowError>,
) -> Result<Json<Value>, ApiError> {
    let f = f.map_err(error)?;
    let mut out = render(state, tx, &[f]).await?;
    Ok(Json(out.remove(0)))
}

#[utoipa::path(get, path = "/api/v1/admin/orders/{id}/fulfillments", responses((status = 200, description = "Order fulfillments")), tag = "admin")]
pub async fn fulfillments_index(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let mut tx = begin(&state, req, id).await?;
    let found = ecom_fulfillment::list_fulfillments(&mut tx, &state.kernel.ports, id)
        .await
        .map_err(error)?;
    Ok(Json(list(render(&state, tx, &found).await?)))
}

#[utoipa::path(post, path = "/api/v1/admin/orders/{id}/fulfillments/{fulfillment_id}/fulfill", request_body = FulfillBody, responses((status = 200, description = "Fulfillment fulfilled")), tag = "admin")]
pub async fn fulfillments_fulfill(
    State(state): State<AppState>,
    Path((id, fulfillment_id)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let (mut tx, body) = write::<FulfillBody>(&state, req, id).await?;
    let input = FulfillInput {
        items: body.items.map(|items| {
            items
                .into_iter()
                .map(|i| (i.line_item_id, i.quantity))
                .collect()
        }),
        tracking_number: body.tracking_number,
        carrier: body.carrier,
        notify_customer: body.notify_customer,
    };
    let f =
        ecom_fulfillment::fulfill(&mut tx, &state.kernel.ports, id, fulfillment_id, input).await;
    done(&state, tx, f).await
}

#[utoipa::path(patch, path = "/api/v1/admin/orders/{id}/fulfillments/{fulfillment_id}", request_body = TrackingBody, responses((status = 200, description = "Fulfillment tracking updated")), tag = "admin")]
pub async fn fulfillments_update(
    State(state): State<AppState>,
    Path((id, fulfillment_id)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let (mut tx, body) = write::<TrackingBody>(&state, req, id).await?;
    let input = TrackingInput {
        tracking_number: body.tracking_number,
        carrier: body.carrier,
    };
    let f =
        ecom_fulfillment::update_tracking(&mut tx, &state.kernel.ports, id, fulfillment_id, input)
            .await;
    done(&state, tx, f).await
}

#[utoipa::path(post, path = "/api/v1/admin/orders/{id}/fulfillments/{fulfillment_id}/mark_delivered", responses((status = 200, description = "Fulfillment delivered")), tag = "admin")]
pub async fn fulfillments_mark_delivered(
    State(state): State<AppState>,
    Path((id, fulfillment_id)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let mut tx = begin(&state, req, id).await?;
    let f =
        ecom_fulfillment::mark_delivered(&mut tx, &state.kernel.ports, id, fulfillment_id).await;
    done(&state, tx, f).await
}

#[utoipa::path(post, path = "/api/v1/admin/orders/{id}/fulfillments/{fulfillment_id}/cancel", responses((status = 200, description = "Fulfillment canceled")), tag = "admin")]
pub async fn fulfillments_cancel(
    State(state): State<AppState>,
    Path((id, fulfillment_id)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let mut tx = begin(&state, req, id).await?;
    let f = ecom_fulfillment::cancel_fulfillment(&mut tx, &state.kernel.ports, id, fulfillment_id)
        .await;
    done(&state, tx, f).await
}
