use axum::Json;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use ecom_kernel::Tx;
use ecom_kernel::ports::dto::WorkflowError;
use ecom_pricing::{Page, Paging, PriceRow};
use serde::Deserialize;
use serde_json::{Value, json};

use super::inventory::{Params, commit, read, write_with};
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
    let page = ecom_pricing::list_prices(&tx, variant, paging)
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
