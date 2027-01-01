use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use ecom_fulfillment::{CalculatorInput, Method, MethodInput, Zone, ZoneInput};
use ecom_kernel::Tx;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;
use uuid::Uuid;

use super::admin_tenant;
use crate::error::ApiError;
use crate::purchase::list;
use crate::state::AppState;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ZoneBody {
    pub name: Option<String>,
    /// Two-letter country codes.
    pub members: Option<Vec<String>>,
}

impl From<ZoneBody> for ZoneInput {
    fn from(body: ZoneBody) -> Self {
        Self {
            name: body.name,
            members: body.members,
        }
    }
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CalculatorBody {
    /// `flat_rate` or `per_item`.
    pub kind: String,
    pub amount: String,
    /// Defaults to the store currency.
    pub currency: Option<String>,
}

fn nullable<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MethodBody {
    pub name: Option<String>,
    /// `shipping` or `pickup`.
    pub fulfillment_type: Option<String>,
    /// Pickup locations of a `pickup` method.
    #[schema(value_type = Option<Vec<String>>)]
    pub stock_location_ids: Option<Vec<Uuid>>,
    /// Null serves everywhere.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub delivery_zone_id: Option<Option<Uuid>>,
    pub calculator: Option<CalculatorBody>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<i32>)]
    pub estimated_transit_business_days_min: Option<Option<i32>>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<i32>)]
    pub estimated_transit_business_days_max: Option<Option<i32>>,
    pub storefront_visible: Option<bool>,
}

impl From<MethodBody> for MethodInput {
    fn from(body: MethodBody) -> Self {
        Self {
            name: body.name,
            fulfillment_type: body.fulfillment_type,
            delivery_zone_id: body.delivery_zone_id,
            calculator: body.calculator.map(|c| CalculatorInput {
                kind: c.kind,
                amount: c.amount,
                currency: c.currency,
            }),
            transit_min: body.estimated_transit_business_days_min,
            transit_max: body.estimated_transit_business_days_max,
            storefront_visible: body.storefront_visible,
            stock_location_ids: body.stock_location_ids,
        }
    }
}

async fn body<T: serde::de::DeserializeOwned>(req: Request) -> Result<T, ApiError> {
    let bytes = axum::body::to_bytes(req.into_body(), 64 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())
}

pub(super) async fn read(state: &AppState, req: Request) -> Result<Tx, ApiError> {
    let ctx = admin_tenant(&req)?;
    drop(req);
    state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())
}

pub(super) async fn write(state: &AppState, req: Request) -> Result<Tx, ApiError> {
    let ctx = admin_tenant(&req)?;
    let claim = req
        .extensions()
        .get::<crate::idempotency::IdempotencyClaim>()
        .map(|claim| claim.id);
    drop(req);
    begin(state, &ctx, claim).await
}

async fn begin(
    state: &AppState,
    ctx: &ecom_kernel::TenantContext,
    claim: Option<Uuid>,
) -> Result<Tx, ApiError> {
    let tx = state
        .db
        .begin(ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    if let Some(claim) = claim {
        crate::idempotency::mark_committed(&tx, claim).await?;
    }
    Ok(tx)
}

pub(super) async fn write_with<T: serde::de::DeserializeOwned>(
    state: &AppState,
    req: Request,
) -> Result<(Tx, T), ApiError> {
    let ctx = admin_tenant(&req)?;
    let claim = req
        .extensions()
        .get::<crate::idempotency::IdempotencyClaim>()
        .map(|claim| claim.id);
    let input = body(req).await?;
    Ok((begin(state, &ctx, claim).await?, input))
}

pub(super) async fn commit(tx: Tx) -> Result<(), ApiError> {
    tx.commit().await.map_err(|_| ApiError::internal())
}

fn zone_json(zone: &Zone) -> Value {
    json!({
        "id": zone.id,
        "name": zone.name,
        "delivery_profile_id": zone.delivery_profile_id,
        "members": zone.members,
    })
}

fn method_json(method: &Method, zones: &[Zone], currency: &str) -> Value {
    let zone = method
        .delivery_zone_id
        .and_then(|id| zones.iter().find(|z| z.id == id))
        .map(|z| json!({ "id": z.id, "name": z.name }));
    json!({
        "id": method.id,
        "name": method.name,
        "code": method.code,
        "is_default": method.is_default,
        "fulfillment_type": method.fulfillment_type,
        "delivery_profile_id": method.delivery_profile_id,
        "delivery_zone_id": method.delivery_zone_id,
        "delivery_zone": zone,
        "calculator": {
            "kind": method.calculator_kind,
            "amount": method.amount_in(currency),
            "currency": currency,
        },
        "estimated_transit_business_days_min": method.transit_min,
        "estimated_transit_business_days_max": method.transit_max,
        "storefront_visible": method.storefront_visible,
        "stock_location_ids": method.stock_location_ids,
        "editable": method.editable(),
    })
}

async fn methods_json(tx: Tx, methods: &[Method]) -> Result<Vec<Value>, ApiError> {
    let zones = ecom_fulfillment::zones(&tx)
        .await
        .map_err(ApiError::from_workflow)?;
    let currency = ecom_fulfillment::store_currency(&tx)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(methods
        .iter()
        .map(|m| method_json(m, &zones, &currency))
        .collect())
}

async fn one_method(tx: Tx, method: Method) -> Result<Json<Value>, ApiError> {
    let mut out = methods_json(tx, &[method]).await?;
    Ok(Json(out.remove(0)))
}

#[utoipa::path(get, path = "/api/v1/admin/delivery_profiles", responses((status = 200, description = "Delivery profiles")), tag = "admin")]
pub async fn delivery_profiles_index(
    State(state): State<AppState>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let mut tx = write(&state, req).await?;
    let profiles = ecom_fulfillment::profiles(&mut tx)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(list(
        profiles
            .iter()
            .map(|p| json!({ "id": p.id, "name": p.name, "kind": p.kind, "is_default": p.is_default }))
            .collect(),
    )))
}

#[utoipa::path(get, path = "/api/v1/admin/delivery_zones", responses((status = 200, description = "Delivery zones")), tag = "admin")]
pub async fn delivery_zones_index(
    State(state): State<AppState>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let tx = read(&state, req).await?;
    let zones = ecom_fulfillment::zones(&tx)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(list(zones.iter().map(zone_json).collect())))
}

#[utoipa::path(post, path = "/api/v1/admin/delivery_zones", request_body = ZoneBody, responses((status = 201, description = "Delivery zone created")), tag = "admin")]
pub async fn delivery_zones_create(
    State(state): State<AppState>,
    req: Request,
) -> Result<impl IntoResponse, ApiError> {
    let (mut tx, input) = write_with::<ZoneBody>(&state, req).await?;
    let zone = ecom_fulfillment::create_zone(&mut tx, input.into())
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok((StatusCode::CREATED, Json(zone_json(&zone))))
}

#[utoipa::path(get, path = "/api/v1/admin/delivery_zones/{id}", responses((status = 200, description = "Delivery zone")), tag = "admin")]
pub async fn delivery_zones_show(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let tx = read(&state, req).await?;
    let zone = ecom_fulfillment::zone(&tx, id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(zone_json(&zone)))
}

#[utoipa::path(patch, path = "/api/v1/admin/delivery_zones/{id}", request_body = ZoneBody, responses((status = 200, description = "Delivery zone updated")), tag = "admin")]
pub async fn delivery_zones_update(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let (mut tx, input) = write_with::<ZoneBody>(&state, req).await?;
    let zone = ecom_fulfillment::update_zone(&mut tx, id, input.into())
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(zone_json(&zone)))
}

#[utoipa::path(delete, path = "/api/v1/admin/delivery_zones/{id}", responses((status = 204, description = "Delivery zone and its methods deleted")), tag = "admin")]
pub async fn delivery_zones_destroy(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    ecom_fulfillment::delete_zone(&mut tx, id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/api/v1/admin/delivery_methods", responses((status = 200, description = "Delivery methods")), tag = "admin")]
pub async fn delivery_methods_index(
    State(state): State<AppState>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let mut tx = write(&state, req).await?;
    ecom_fulfillment::profiles(&mut tx)
        .await
        .map_err(ApiError::from_workflow)?;
    let methods = ecom_fulfillment::methods(&tx)
        .await
        .map_err(ApiError::from_workflow)?;
    Ok(Json(list(methods_json(tx, &methods).await?)))
}

#[utoipa::path(post, path = "/api/v1/admin/delivery_methods", request_body = MethodBody, responses((status = 201, description = "Delivery method created")), tag = "admin")]
pub async fn delivery_methods_create(
    State(state): State<AppState>,
    req: Request,
) -> Result<impl IntoResponse, ApiError> {
    let (mut tx, input) = write_with::<MethodBody>(&state, req).await?;
    let method = ecom_fulfillment::create_method(&mut tx, input.into())
        .await
        .map_err(ApiError::from_workflow)?;
    Ok((StatusCode::CREATED, one_method(tx, method).await?))
}

#[utoipa::path(get, path = "/api/v1/admin/delivery_methods/{id}", responses((status = 200, description = "Delivery method")), tag = "admin")]
pub async fn delivery_methods_show(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let tx = read(&state, req).await?;
    let method = ecom_fulfillment::method(&tx, id)
        .await
        .map_err(ApiError::from_workflow)?;
    one_method(tx, method).await
}

#[utoipa::path(patch, path = "/api/v1/admin/delivery_methods/{id}", request_body = MethodBody, responses((status = 200, description = "Delivery method updated")), tag = "admin")]
pub async fn delivery_methods_update(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let (mut tx, input) = write_with::<MethodBody>(&state, req).await?;
    let method = ecom_fulfillment::update_method(&mut tx, id, input.into())
        .await
        .map_err(ApiError::from_workflow)?;
    one_method(tx, method).await
}

#[utoipa::path(delete, path = "/api/v1/admin/delivery_methods/{id}", responses((status = 204, description = "Delivery method deleted")), tag = "admin")]
pub async fn delivery_methods_destroy(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    ecom_fulfillment::delete_method(&mut tx, id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}
