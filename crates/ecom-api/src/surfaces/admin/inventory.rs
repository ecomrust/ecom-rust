use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use ecom_inventory::admin::{self, BulkRow, Correction, Level, Page, Paging};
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

async fn read(state: &AppState, req: Request) -> Result<Tx, ApiError> {
    let ctx = admin_tenant(&req)?;
    drop(req);
    state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())
}

async fn write(state: &AppState, req: Request) -> Result<Tx, ApiError> {
    let ctx = admin_tenant(&req)?;
    drop(req);
    state.db.begin(&ctx).await.map_err(|_| ApiError::internal())
}

async fn commit(tx: Tx) -> Result<(), ApiError> {
    tx.commit().await.map_err(|_| ApiError::internal())
}

async fn input<T: DeserializeOwned>(req: Request) -> Result<T, ApiError> {
    let bytes = axum::body::to_bytes(req.into_body(), 512 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())
}

struct Params(Vec<(String, String)>);

impl Params {
    fn of(req: &Request) -> Self {
        Self(query_pairs(req))
    }

    fn get(&self, key: &str) -> Option<&str> {
        query_value(&self.0, key)
            .map(str::trim)
            .filter(|v| !v.is_empty())
    }

    fn id(&self, key: &str) -> Result<Option<Uuid>, ApiError> {
        self.get(key)
            .map(|raw| {
                Uuid::parse_str(raw)
                    .map_err(|_| ApiError::validation().with_field(key, "is not an id"))
            })
            .transpose()
    }

    fn search(&self) -> &str {
        self.get("filter[search][contains]").unwrap_or("")
    }

    fn paging(&self) -> Result<Paging, ApiError> {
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

async fn options(state: &AppState, tx: &Tx, variant: Uuid) -> Result<String, ApiError> {
    state
        .kernel
        .ports
        .catalog_domain
        .options_text(tx, variant)
        .await
        .map_err(fail)
}

async fn with_options(state: &AppState, tx: &Tx, mut level: Level) -> Result<Level, ApiError> {
    level.options_text = options(state, tx, level.variant_id).await?;
    Ok(level)
}

#[utoipa::path(get, path = "/api/v1/admin/variants", params(("filter[search][contains]" = Option<String>, Query), ("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Variant search")), tag = "admin")]
pub async fn variants_index(State(state): State<AppState>, req: Request) -> Reply {
    let params = Params::of(&req);
    let paging = params.paging()?;
    let tx = read(&state, req).await?;
    let mut page = admin::search_variants(&tx, params.search(), paging)
        .await
        .map_err(fail)?;
    for variant in &mut page.data {
        variant.options_text = options(&state, &tx, variant.id).await?;
    }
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
    let ctx = admin_tenant(&req)?;
    let fields: Map<String, Value> = input(req).await?;
    let mut tx = state
        .db
        .begin(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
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
    let ctx = admin_tenant(&req)?;
    let fields: Map<String, Value> = input(req).await?;
    let mut tx = state
        .db
        .begin(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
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
    let mut page = admin::list_levels(&tx, params.search(), location, paging)
        .await
        .map_err(fail)?;
    for level in &mut page.data {
        level.options_text = options(&state, &tx, level.variant_id).await?;
    }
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
    let level = with_options(&state, &tx, level).await?;
    commit(tx).await?;
    Ok(body(level))
}

#[utoipa::path(patch, path = "/api/v1/admin/stock_levels/{id}", responses((status = 200, description = "Stock level updated")), tag = "admin")]
pub async fn stock_levels_update(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let ctx = admin_tenant(&req)?;
    let correction: Correction = input(req).await?;
    let mut tx = state
        .db
        .begin(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let level = admin::update_level(&mut tx, id, &correction)
        .await
        .map_err(fail)?;
    let level = with_options(&state, &tx, level).await?;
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
    let ctx = admin_tenant(&req)?;
    let bulk: BulkBody = input(req).await?;
    let mut tx = state
        .db
        .begin(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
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
