use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use ecom_inventory::admin::{self, BulkRow, Correction, Page, Paging};
use ecom_inventory::transfers::{self, CancelInput, CloseInput, ReceiptInput};
use ecom_kernel::Tx;
use ecom_kernel::ports::dto::WorkflowError;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::admin_tenant;
use crate::error::ApiError;
use crate::query::{query_pairs, query_value};
use crate::state::AppState;

type Reply = Result<Json<Value>, ApiError>;

fn fail(err: WorkflowError) -> ApiError {
    // Checkout reports this as out_of_stock; staff screens expect the inventory code.
    if err.code == "insufficient_stock" {
        return ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "insufficient_stock",
            "There is not enough stock at this location",
        );
    }
    ApiError::from_workflow(err)
}

fn body(value: impl serde::Serialize) -> Json<Value> {
    Json(json!(value))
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

pub(super) async fn read(state: &AppState, req: Request) -> Result<Tx, ApiError> {
    let ctx = admin_tenant(&req)?;
    drop(req);
    state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())
}

/// Begin an inventory write that commits its idempotency claim with the change.
pub(super) async fn write(state: &AppState, req: Request) -> Result<Tx, ApiError> {
    let writer = Writer::of(&req)?;
    drop(req);
    writer.begin(state).await
}

pub(super) async fn write_with<T: DeserializeOwned>(
    state: &AppState,
    req: Request,
) -> Result<(Tx, T), ApiError> {
    let writer = Writer::of(&req)?;
    let body = input(req).await?;
    Ok((writer.begin(state).await?, body))
}

/// Like `write_with`, treating an empty body as the default input.
pub(super) async fn write_optional<T: DeserializeOwned + Default>(
    state: &AppState,
    req: Request,
) -> Result<(Tx, T), ApiError> {
    let writer = Writer::of(&req)?;
    let bytes = axum::body::to_bytes(req.into_body(), 512 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let body = if bytes.iter().all(u8::is_ascii_whitespace) {
        T::default()
    } else {
        serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?
    };
    Ok((writer.begin(state).await?, body))
}

struct Writer {
    ctx: ecom_kernel::TenantContext,
    claim: Option<Uuid>,
}

impl Writer {
    fn of(req: &Request) -> Result<Self, ApiError> {
        Ok(Self {
            ctx: admin_tenant(req)?,
            claim: req
                .extensions()
                .get::<crate::idempotency::IdempotencyClaim>()
                .map(|claim| claim.id),
        })
    }

    async fn begin(self, state: &AppState) -> Result<Tx, ApiError> {
        let tx = state
            .db
            .begin(&self.ctx)
            .await
            .map_err(|_| ApiError::internal())?;
        if let Some(claim) = self.claim {
            crate::idempotency::mark_committed(&tx, claim).await?;
        }
        Ok(tx)
    }
}

pub(super) async fn commit(tx: Tx) -> Result<(), ApiError> {
    tx.commit().await.map_err(|_| ApiError::internal())
}

async fn input<T: DeserializeOwned>(req: Request) -> Result<T, ApiError> {
    let bytes = axum::body::to_bytes(req.into_body(), 512 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())
}

pub(super) struct Params(Vec<(String, String)>);

impl Params {
    pub(super) fn of(req: &Request) -> Self {
        Self(query_pairs(req))
    }

    pub(super) fn get(&self, key: &str) -> Option<&str> {
        query_value(&self.0, key)
            .map(str::trim)
            .filter(|v| !v.is_empty())
    }

    pub(super) fn id(&self, key: &str) -> Result<Option<Uuid>, ApiError> {
        self.get(key)
            .map(|raw| {
                Uuid::parse_str(raw)
                    .map_err(|_| ApiError::validation().with_field(key, "is not an id"))
            })
            .transpose()
    }

    pub(super) fn search(&self) -> &str {
        self.get("filter[search][contains]").unwrap_or("")
    }

    pub(super) fn paging(&self) -> Result<Paging, ApiError> {
        let limit = match self.get("limit") {
            Some(raw) => raw
                .parse::<i32>()
                .ok()
                .filter(|n| (1..=100).contains(n))
                .ok_or_else(|| ApiError::validation().with_field("limit", "must be 1 to 100"))?,
            None => 25,
        };
        Ok(Paging {
            cursor: self.id("cursor")?,
            limit,
        })
    }
}

#[utoipa::path(get, path = "/api/v1/admin/variants", params(("filter[search][contains]" = Option<String>, Query), ("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Variant search")), tag = "admin")]
pub async fn variants_index(State(state): State<AppState>, req: Request) -> Reply {
    let params = Params::of(&req);
    let paging = params.paging()?;
    let tx = read(&state, req).await?;
    let page = admin::search_variants(&tx, params.search(), paging)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(list(page))
}

#[utoipa::path(get, path = "/api/v1/admin/stock_locations", params(("filter[search][contains]" = Option<String>, Query), ("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Stock locations")), tag = "admin")]
pub async fn stock_locations_index(State(state): State<AppState>, req: Request) -> Reply {
    let params = Params::of(&req);
    let paging = params.paging()?;
    let tx = read(&state, req).await?;
    let page = admin::list_locations(&tx, params.search(), paging)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(list(page))
}

#[utoipa::path(get, path = "/api/v1/admin/stock_locations/{id}", responses((status = 200, description = "Stock location")), tag = "admin")]
pub async fn stock_locations_show(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let tx = read(&state, req).await?;
    let location = admin::get_location(&tx, id).await.map_err(fail)?;
    commit(tx).await?;
    Ok(body(location))
}

#[utoipa::path(post, path = "/api/v1/admin/stock_locations", responses((status = 201, description = "Stock location created")), tag = "admin")]
pub async fn stock_locations_create(
    State(state): State<AppState>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, fields): (Tx, Map<String, Value>) = write_with(&state, req).await?;
    let location = admin::create_location(&mut tx, &fields)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok((StatusCode::CREATED, body(location)))
}

#[utoipa::path(patch, path = "/api/v1/admin/stock_locations/{id}", responses((status = 200, description = "Stock location updated")), tag = "admin")]
pub async fn stock_locations_update(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, fields): (Tx, Map<String, Value>) = write_with(&state, req).await?;
    let location = admin::update_location(&mut tx, id, &fields)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(body(location))
}

#[utoipa::path(delete, path = "/api/v1/admin/stock_locations/{id}", responses((status = 204, description = "Stock location removed")), tag = "admin")]
pub async fn stock_locations_destroy(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    admin::delete_location(&mut tx, id).await.map_err(fail)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/api/v1/admin/stock_levels", params(("filter[search][contains]" = Option<String>, Query), ("filter[stock_location_id][eq]" = Option<String>, Query), ("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Stock levels")), tag = "admin")]
pub async fn stock_levels_index(State(state): State<AppState>, req: Request) -> Reply {
    let params = Params::of(&req);
    let paging = params.paging()?;
    let location = params.id("filter[stock_location_id][eq]")?;
    let tx = read(&state, req).await?;
    let page = admin::list_levels(&tx, params.search(), location, paging)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(list(page))
}

#[utoipa::path(get, path = "/api/v1/admin/stock_levels/{id}", responses((status = 200, description = "Stock level")), tag = "admin")]
pub async fn stock_levels_show(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let tx = read(&state, req).await?;
    let level = admin::get_level(&tx, id).await.map_err(fail)?;
    commit(tx).await?;
    Ok(body(level))
}

#[utoipa::path(patch, path = "/api/v1/admin/stock_levels/{id}", responses((status = 200, description = "Stock level updated")), tag = "admin")]
pub async fn stock_levels_update(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, correction): (Tx, Correction) = write_with(&state, req).await?;
    let level = admin::update_level(&mut tx, id, &correction)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(body(level))
}

#[utoipa::path(delete, path = "/api/v1/admin/stock_levels/{id}", responses((status = 204, description = "Stock level removed")), tag = "admin")]
pub async fn stock_levels_destroy(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    admin::delete_level(&mut tx, id).await.map_err(fail)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct BulkBody {
    stock_levels: Vec<BulkRow>,
}

#[utoipa::path(post, path = "/api/v1/admin/stock_levels/bulk_upsert", responses((status = 200, description = "Stock levels written")), tag = "admin")]
pub async fn stock_levels_bulk_upsert(State(state): State<AppState>, req: Request) -> Reply {
    let (mut tx, bulk): (Tx, BulkBody) = write_with(&state, req).await?;
    let count = admin::bulk_upsert(&mut tx, &bulk.stock_levels)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!({ "stock_level_count": count })))
}

#[utoipa::path(get, path = "/api/v1/admin/stock_movements", params(("filter[stock_level_id][eq]" = Option<String>, Query), ("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Stock movements, newest first")), tag = "admin")]
pub async fn stock_movements_index(State(state): State<AppState>, req: Request) -> Reply {
    let params = Params::of(&req);
    let paging = params.paging()?;
    let level = params.id("filter[stock_level_id][eq]")?;
    let tx = read(&state, req).await?;
    let page = admin::list_movements(&tx, level, paging)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(list(page))
}

#[utoipa::path(get, path = "/api/v1/admin/stock_reservations", params(("filter[stock_level_id][eq]" = Option<String>, Query), ("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Stock reservations")), tag = "admin")]
pub async fn stock_reservations_index(State(state): State<AppState>, req: Request) -> Reply {
    let params = Params::of(&req);
    let paging = params.paging()?;
    let level = params.id("filter[stock_level_id][eq]")?;
    let tx = read(&state, req).await?;
    let page = admin::list_reservations(&tx, level, paging)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(list(page))
}

#[utoipa::path(post, path = "/api/v1/admin/stock_levels/recount", responses((status = 200, description = "Stock counters rebuilt")), tag = "admin")]
pub async fn stock_levels_recount(State(state): State<AppState>, req: Request) -> Reply {
    let mut tx = write(&state, req).await?;
    let count = admin::recount(&mut tx).await.map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!({ "stock_level_count": count })))
}

#[utoipa::path(delete, path = "/api/v1/admin/stock_reservations/{id}", responses((status = 204, description = "Cart hold released")), tag = "admin")]
pub async fn stock_reservations_destroy(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    admin::release_reservation(&mut tx, id)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/api/v1/admin/stock_transfers", params(("filter[search][contains]" = Option<String>, Query), ("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Stock transfers, newest first")), tag = "admin")]
pub async fn stock_transfers_index(State(state): State<AppState>, req: Request) -> Reply {
    let params = Params::of(&req);
    let paging = params.paging()?;
    let tx = read(&state, req).await?;
    let page = transfers::list(&tx, params.search(), paging)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(list(page))
}

#[utoipa::path(post, path = "/api/v1/admin/stock_transfers", responses((status = 201, description = "Stock transfer created")), tag = "admin")]
pub async fn stock_transfers_create(
    State(state): State<AppState>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, fields): (Tx, Map<String, Value>) = write_with(&state, req).await?;
    let transfer = transfers::create(&mut tx, &fields).await.map_err(fail)?;
    commit(tx).await?;
    Ok((StatusCode::CREATED, body(transfer)))
}

#[utoipa::path(get, path = "/api/v1/admin/stock_transfers/{id}", responses((status = 200, description = "Stock transfer")), tag = "admin")]
pub async fn stock_transfers_show(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let tx = read(&state, req).await?;
    let transfer = transfers::show(&tx, id).await.map_err(fail)?;
    commit(tx).await?;
    Ok(body(transfer))
}

#[utoipa::path(patch, path = "/api/v1/admin/stock_transfers/{id}", responses((status = 200, description = "Stock transfer updated")), tag = "admin")]
pub async fn stock_transfers_update(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, fields): (Tx, Map<String, Value>) = write_with(&state, req).await?;
    let transfer = transfers::update(&mut tx, id, &fields)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(body(transfer))
}

#[utoipa::path(delete, path = "/api/v1/admin/stock_transfers/{id}", responses((status = 204, description = "Stock transfer removed")), tag = "admin")]
pub async fn stock_transfers_destroy(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    transfers::destroy(&mut tx, id).await.map_err(fail)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(post, path = "/api/v1/admin/stock_transfers/{id}/mark_in_transit", responses((status = 200, description = "Stock transfer shipped")), tag = "admin")]
pub async fn stock_transfers_mark_in_transit(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let mut tx = write(&state, req).await?;
    let transfer = transfers::mark_in_transit(&mut tx, id)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(body(transfer))
}

#[utoipa::path(post, path = "/api/v1/admin/stock_transfers/{id}/stock_receipts", responses((status = 201, description = "Stock receipt created")), tag = "admin")]
pub async fn stock_transfers_receive(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, input): (Tx, ReceiptInput) = write_optional(&state, req).await?;
    let receipt = transfers::receive(&mut tx, id, input).await.map_err(fail)?;
    commit(tx).await?;
    Ok((StatusCode::CREATED, body(receipt)))
}

#[utoipa::path(post, path = "/api/v1/admin/stock_transfers/{id}/close", responses((status = 200, description = "Stock transfer closed short")), tag = "admin")]
pub async fn stock_transfers_close(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, input): (Tx, CloseInput) = write_optional(&state, req).await?;
    let transfer = transfers::close(&mut tx, id, input).await.map_err(fail)?;
    commit(tx).await?;
    Ok(body(transfer))
}

#[utoipa::path(post, path = "/api/v1/admin/stock_transfers/{id}/cancel", responses((status = 200, description = "Stock transfer canceled")), tag = "admin")]
pub async fn stock_transfers_cancel(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, input): (Tx, CancelInput) = write_optional(&state, req).await?;
    let transfer = transfers::cancel(&mut tx, id, input).await.map_err(fail)?;
    commit(tx).await?;
    Ok(body(transfer))
}
