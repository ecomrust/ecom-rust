use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use ecom_kernel::Tx;
use ecom_kernel::ports::dto::WorkflowError;
use ecom_pricing::{GiftCard, GiftCardInput, Page, Paging, StoreCredit, StoreCreditInput};
use serde_json::{Value, json};
use uuid::Uuid;

use super::inventory::{Params, commit, read, write, write_with};
use crate::error::ApiError;
use crate::state::AppState;

type Reply = Result<Json<Value>, ApiError>;

fn fail(err: WorkflowError) -> ApiError {
    ApiError::from_workflow(err)
}

pub(crate) fn paging(cursor: Option<Uuid>, limit: i32) -> Paging {
    Paging { cursor, limit }
}

pub(crate) fn list(data: Vec<Value>, next: Option<Uuid>) -> Json<Value> {
    Json(json!({
        "data": data,
        "meta": { "next_cursor": next.map(|id| id.to_string()), "has_more": next.is_some() },
    }))
}

fn page_of(params: &Params) -> Result<Paging, ApiError> {
    let p = params.paging()?;
    Ok(paging(p.cursor, p.limit))
}

/// Bodies with the customer each names inlined as `customer`.
async fn with_customers<T: serde::Serialize>(tx: &Tx, rows: &[T], customer: impl Fn(&T) -> Option<Uuid>) -> Result<Vec<Value>, ApiError> {
    let mut seen: HashMap<Uuid, Value> = HashMap::new();
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let mut body = json!(row);
        body["customer"] = match customer(row) {
            Some(id) => {
                if let std::collections::hash_map::Entry::Vacant(slot) = seen.entry(id) {
                    let found = match ecom_customers::show(tx, id).await {
                        Ok(c) => json!({ "id": c.id, "email": c.email, "full_name": c.full_name }),
                        Err(e) if e.code == "not_found" => Value::Null,
                        Err(e) => return Err(fail(e)),
                    };
                    slot.insert(found);
                }
                seen[&id].clone()
            }
            None => Value::Null,
        };
        out.push(body);
    }
    Ok(out)
}

async fn card(tx: Tx, card: GiftCard) -> Reply {
    let body = with_customers(&tx, std::slice::from_ref(&card), |c| c.customer_id).await?.remove(0);
    commit(tx).await?;
    Ok(Json(body))
}

pub(crate) async fn credits(tx: Tx, page: Page<StoreCredit>) -> Reply {
    let data = with_customers(&tx, &page.data, |c| c.customer_id).await?;
    commit(tx).await?;
    Ok(list(data, page.next_cursor))
}

#[utoipa::path(get, path = "/api/v1/admin/gift_cards", params(("filter[search][contains]" = Option<String>, Query), ("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Gift cards")), tag = "admin")]
pub async fn gift_cards_index(State(state): State<AppState>, req: Request) -> Reply {
    let params = Params::of(&req);
    let paging = page_of(&params)?;
    let tx = read(&state, req).await?;
    let page = ecom_pricing::list_gift_cards(&tx, params.search(), None, paging).await.map_err(fail)?;
    let data = with_customers(&tx, &page.data, |c| c.customer_id).await?;
    commit(tx).await?;
    Ok(list(data, page.next_cursor))
}

#[utoipa::path(post, path = "/api/v1/admin/gift_cards", responses((status = 201, description = "Gift card issued")), tag = "admin")]
pub async fn gift_cards_create(State(state): State<AppState>, req: Request) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, input): (Tx, GiftCardInput) = write_with(&state, req).await?;
    let created = ecom_pricing::create_gift_card(&mut tx, &state.kernel.ports, input).await.map_err(fail)?;
    Ok((StatusCode::CREATED, card(tx, created).await?))
}

#[utoipa::path(get, path = "/api/v1/admin/gift_cards/{id}", responses((status = 200, description = "Gift card")), tag = "admin")]
pub async fn gift_cards_show(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    let found = ecom_pricing::get_gift_card(&tx, id).await.map_err(fail)?;
    card(tx, found).await
}

#[utoipa::path(patch, path = "/api/v1/admin/gift_cards/{id}", responses((status = 200, description = "Gift card updated")), tag = "admin")]
pub async fn gift_cards_update(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let (mut tx, input): (Tx, GiftCardInput) = write_with(&state, req).await?;
    let updated = ecom_pricing::update_gift_card(&mut tx, &state.kernel.ports, id, input).await.map_err(fail)?;
    card(tx, updated).await
}

#[utoipa::path(post, path = "/api/v1/admin/gift_cards/{id}/cancel", responses((status = 200, description = "Gift card canceled")), tag = "admin")]
pub async fn gift_cards_cancel(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let mut tx = write(&state, req).await?;
    let canceled = ecom_pricing::cancel_gift_card(&mut tx, &state.kernel.ports, id).await.map_err(fail)?;
    card(tx, canceled).await
}

#[utoipa::path(delete, path = "/api/v1/admin/gift_cards/{id}", responses((status = 204, description = "Gift card deleted")), tag = "admin")]
pub async fn gift_cards_destroy(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    ecom_pricing::destroy_gift_card(&mut tx, &state.kernel.ports, id).await.map_err(fail)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/api/v1/admin/store_credits", params(("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Store credits")), tag = "admin")]
pub async fn store_credits_index(State(state): State<AppState>, req: Request) -> Reply {
    let paging = page_of(&Params::of(&req))?;
    let tx = read(&state, req).await?;
    let page = ecom_pricing::list_store_credits(&tx, None, paging).await.map_err(fail)?;
    credits(tx, page).await
}

#[utoipa::path(post, path = "/api/v1/admin/customers/{id}/store_credits", responses((status = 201, description = "Store credit issued")), tag = "admin")]
pub async fn store_credits_create(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, input): (Tx, StoreCreditInput) = write_with(&state, req).await?;
    let created = ecom_pricing::create_store_credit(&mut tx, &state.kernel.ports, id, input).await.map_err(fail)?;
    let body = with_customers(&tx, std::slice::from_ref(&created), |c| c.customer_id).await?.remove(0);
    commit(tx).await?;
    Ok((StatusCode::CREATED, Json(body)))
}

#[utoipa::path(delete, path = "/api/v1/admin/customers/{id}/store_credits/{credit_id}", responses((status = 204, description = "Store credit deleted")), tag = "admin")]
pub async fn store_credits_destroy(State(state): State<AppState>, Path((id, credit)): Path<(Uuid, Uuid)>, req: Request) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    ecom_pricing::destroy_store_credit(&mut tx, &state.kernel.ports, id, credit).await.map_err(fail)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}
