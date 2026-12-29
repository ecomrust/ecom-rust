use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use ecom_kernel::Tx;
use ecom_kernel::ports::dto::WorkflowError;
use ecom_pricing::{Page, Paging, PriceRow, PromotionInput};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::inventory::{Params, commit, read, write, write_with};
use crate::error::ApiError;
use crate::state::AppState;

type Reply = Result<Json<Value>, ApiError>;

fn fail(err: WorkflowError) -> ApiError {
    // The product editor keeps its validation_error contract; price routes name the code.
    if err.code == "invalid_price" {
        return ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_price",
            "Price is invalid",
        )
        .with_field(err.field.unwrap_or("price"), err.message);
    }
    ApiError::from_workflow(err)
}

fn paging(params: &Params) -> Result<Paging, ApiError> {
    let p = params.paging()?;
    Ok(Paging {
        cursor: p.cursor,
        limit: p.limit,
    })
}

fn list<T: serde::Serialize>(page: Page<T>) -> Json<Value> {
    Json(json!({
        "data": page.data,
        "meta": {
            "next_cursor": page.next_cursor.map(|id| id.to_string()),
            "has_more": page.next_cursor.is_some(),
        }
    }))
}

#[utoipa::path(get, path = "/api/v1/admin/prices", params(("filter[variant_id][eq]" = Option<String>, Query), ("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Base prices")), tag = "admin")]
pub async fn prices_index(State(state): State<AppState>, req: Request) -> Reply {
    let params = Params::of(&req);
    let paging = paging(&params)?;
    let variant = params.id("filter[variant_id][eq]")?;
    let tx = read(&state, req).await?;
    let page = ecom_pricing::list_prices(&tx, &state.kernel.ports, variant, paging)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(list(page))
}

#[derive(Deserialize)]
struct BulkPrices {
    prices: Vec<PriceRow>,
}

#[utoipa::path(post, path = "/api/v1/admin/prices/bulk_upsert", responses((status = 200, description = "Base prices written")), tag = "admin")]
pub async fn prices_bulk_upsert(State(state): State<AppState>, req: Request) -> Reply {
    let (mut tx, bulk): (Tx, BulkPrices) = write_with(&state, req).await?;
    let count = ecom_pricing::bulk_upsert(&mut tx, &state.kernel.ports, &bulk.prices)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!({ "price_count": count })))
}

#[utoipa::path(get, path = "/api/v1/admin/promotions", params(("filter[search][contains]" = Option<String>, Query), ("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Promotions, newest first")), tag = "admin")]
pub async fn promotions_index(State(state): State<AppState>, req: Request) -> Reply {
    let params = Params::of(&req);
    let paging = paging(&params)?;
    let tx = read(&state, req).await?;
    let page = ecom_pricing::list_promotions(&tx, params.search(), paging)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(list(page))
}

#[utoipa::path(post, path = "/api/v1/admin/promotions", responses((status = 201, description = "Promotion created")), tag = "admin")]
pub async fn promotions_create(
    State(state): State<AppState>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, input): (Tx, PromotionInput) = write_with(&state, req).await?;
    let promotion = ecom_pricing::create_promotion(&mut tx, &state.kernel.ports, input)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok((StatusCode::CREATED, Json(json!(promotion))))
}

#[utoipa::path(get, path = "/api/v1/admin/promotions/{id}", responses((status = 200, description = "Promotion")), tag = "admin")]
pub async fn promotions_show(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let tx = read(&state, req).await?;
    let promotion = ecom_pricing::get_promotion(&tx, id).await.map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!(promotion)))
}

#[utoipa::path(patch, path = "/api/v1/admin/promotions/{id}", responses((status = 200, description = "Promotion updated")), tag = "admin")]
pub async fn promotions_update(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, input): (Tx, PromotionInput) = write_with(&state, req).await?;
    let promotion = ecom_pricing::update_promotion(&mut tx, &state.kernel.ports, id, input)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!(promotion)))
}

#[utoipa::path(delete, path = "/api/v1/admin/promotions/{id}", responses((status = 204, description = "Promotion deleted")), tag = "admin")]
pub async fn promotions_destroy(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    ecom_pricing::destroy_promotion(&mut tx, id)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn visible_order(state: &AppState, tx: &Tx, id: Uuid) -> Result<(), ApiError> {
    ecom_orders::admin_order(tx, &state.kernel.ports, id).await.map_err(fail)?;
    Ok(())
}

#[utoipa::path(get, path = "/api/v1/admin/orders/{id}/fees", responses((status = 200, description = "Order fees")), tag = "admin")]
pub async fn fees_index(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    visible_order(&state, &tx, id).await?;
    let fees = ecom_pricing::list_fees(&tx, id).await.map_err(fail)?;
    commit(tx).await?;
    Ok(Json(crate::purchase::list(fees.into_iter().map(|f| json!(f)).collect())))
}

#[utoipa::path(post, path = "/api/v1/admin/orders/{id}/fees", responses((status = 201, description = "Fee added")), tag = "admin")]
pub async fn fees_create(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, input): (Tx, ecom_pricing::FeeInput) = write_with(&state, req).await?;
    visible_order(&state, &tx, id).await?;
    let fee = ecom_pricing::create_fee(&mut tx, &state.kernel.ports, id, input).await.map_err(fail)?;
    commit(tx).await?;
    Ok((StatusCode::CREATED, Json(json!(fee))))
}

#[utoipa::path(get, path = "/api/v1/admin/orders/{id}/fees/{fee_id}", responses((status = 200, description = "Order fee")), tag = "admin")]
pub async fn fees_show(State(state): State<AppState>, Path((id, fee)): Path<(Uuid, Uuid)>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    visible_order(&state, &tx, id).await?;
    let fee = ecom_pricing::get_fee(&tx, id, fee).await.map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!(fee)))
}

#[utoipa::path(patch, path = "/api/v1/admin/orders/{id}/fees/{fee_id}", responses((status = 200, description = "Fee updated")), tag = "admin")]
pub async fn fees_update(
    State(state): State<AppState>,
    Path((id, fee)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Reply {
    let (mut tx, input): (Tx, ecom_pricing::FeeInput) = write_with(&state, req).await?;
    visible_order(&state, &tx, id).await?;
    let fee = ecom_pricing::update_fee(&mut tx, &state.kernel.ports, id, fee, input).await.map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!(fee)))
}

#[utoipa::path(delete, path = "/api/v1/admin/orders/{id}/fees/{fee_id}", responses((status = 204, description = "Fee removed")), tag = "admin")]
pub async fn fees_destroy(
    State(state): State<AppState>,
    Path((id, fee)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    visible_order(&state, &tx, id).await?;
    ecom_pricing::destroy_fee(&mut tx, &state.kernel.ports, id, fee).await.map_err(fail)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/api/v1/admin/tax_categories", params(("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Tax categories")), tag = "admin")]
pub async fn tax_categories_index(State(state): State<AppState>, req: Request) -> Reply {
    let paging = paging(&Params::of(&req))?;
    // The default category is created on first read.
    let ctx = super::admin_tenant(&req)?;
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    let page = ecom_pricing::list_tax_categories(&mut tx, paging).await.map_err(fail)?;
    commit(tx).await?;
    Ok(list(page))
}

#[utoipa::path(post, path = "/api/v1/admin/tax_categories", responses((status = 201, description = "Tax category created")), tag = "admin")]
pub async fn tax_categories_create(State(state): State<AppState>, req: Request) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, input): (Tx, ecom_pricing::TaxCategoryInput) = write_with(&state, req).await?;
    let category = ecom_pricing::create_tax_category(&mut tx, input).await.map_err(fail)?;
    commit(tx).await?;
    Ok((StatusCode::CREATED, Json(json!(category))))
}

#[utoipa::path(get, path = "/api/v1/admin/tax_categories/{id}", responses((status = 200, description = "Tax category")), tag = "admin")]
pub async fn tax_categories_show(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    let category = ecom_pricing::get_tax_category(&tx, id).await.map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!(category)))
}

#[utoipa::path(patch, path = "/api/v1/admin/tax_categories/{id}", responses((status = 200, description = "Tax category updated")), tag = "admin")]
pub async fn tax_categories_update(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let (mut tx, input): (Tx, ecom_pricing::TaxCategoryInput) = write_with(&state, req).await?;
    let category = ecom_pricing::update_tax_category(&mut tx, id, input).await.map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!(category)))
}

#[utoipa::path(delete, path = "/api/v1/admin/tax_categories/{id}", responses((status = 204, description = "Tax category deleted")), tag = "admin")]
pub async fn tax_categories_destroy(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    ecom_pricing::destroy_tax_category(&mut tx, &state.kernel.ports, id).await.map_err(fail)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/api/v1/admin/tax_rates", params(("filter[tax_category_id][eq]" = Option<String>, Query), ("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Tax rates")), tag = "admin")]
pub async fn tax_rates_index(State(state): State<AppState>, req: Request) -> Reply {
    let params = Params::of(&req);
    let paging = paging(&params)?;
    let category = params.id("filter[tax_category_id][eq]")?;
    let tx = read(&state, req).await?;
    let page = ecom_pricing::list_tax_rates(&tx, category, paging).await.map_err(fail)?;
    commit(tx).await?;
    Ok(list(page))
}

#[utoipa::path(post, path = "/api/v1/admin/tax_rates", responses((status = 201, description = "Tax rate created")), tag = "admin")]
pub async fn tax_rates_create(State(state): State<AppState>, req: Request) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, input): (Tx, ecom_pricing::TaxRateInput) = write_with(&state, req).await?;
    let rate = ecom_pricing::create_tax_rate(&mut tx, input).await.map_err(fail)?;
    commit(tx).await?;
    Ok((StatusCode::CREATED, Json(json!(rate))))
}

#[utoipa::path(get, path = "/api/v1/admin/tax_rates/{id}", responses((status = 200, description = "Tax rate")), tag = "admin")]
pub async fn tax_rates_show(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    let rate = ecom_pricing::get_tax_rate(&tx, id).await.map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!(rate)))
}

#[utoipa::path(patch, path = "/api/v1/admin/tax_rates/{id}", responses((status = 200, description = "Tax rate updated")), tag = "admin")]
pub async fn tax_rates_update(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let (mut tx, input): (Tx, ecom_pricing::TaxRateInput) = write_with(&state, req).await?;
    let rate = ecom_pricing::update_tax_rate(&mut tx, id, input).await.map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!(rate)))
}

#[utoipa::path(delete, path = "/api/v1/admin/tax_rates/{id}", responses((status = 204, description = "Tax rate deleted")), tag = "admin")]
pub async fn tax_rates_destroy(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    ecom_pricing::destroy_tax_rate(&mut tx, id).await.map_err(fail)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}
