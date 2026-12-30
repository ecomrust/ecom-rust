use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use ecom_fulfillment::{DigitalAsset, DigitalAssetInput, DigitalLink};
use serde::Deserialize;
use serde_json::{Value, json};
use utoipa::ToSchema;
use uuid::Uuid;

use super::delivery::{commit, read, write, write_with};
use crate::error::ApiError;
use crate::purchase::{digital_link_json, list};
use crate::state::AppState;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DigitalAssetBody {
    /// Defaults to the product's default variant.
    #[schema(value_type = Option<String>)]
    pub variant_id: Option<Uuid>,
    /// The id returned by `POST /files?visibility=private`.
    #[schema(value_type = String)]
    pub file_token: Uuid,
    /// Downloads allowed per unit bought. Null is unlimited.
    pub authorized_clicks: Option<i32>,
    /// Days a link stays valid. Null never expires.
    pub authorized_days: Option<i32>,
}

fn asset_json(a: &DigitalAsset) -> Value {
    json!({
        "id": a.id,
        "variant_id": a.variant_id,
        "file_id": a.file.id,
        "filename": a.file.filename,
        "content_type": a.file.content_type,
        "byte_size": a.file.byte_size,
        "authorized_clicks": a.authorized_clicks,
        "authorized_days": a.authorized_days,
    })
}

fn link_json(state: &AppState, l: &DigitalLink) -> Value {
    let mut body = digital_link_json(state, l);
    body["issued_at"] = json!(l.issued_at);
    body["created_at"] = json!(l.created_at);
    body["updated_at"] = json!(l.updated_at);
    body
}

#[utoipa::path(get, path = "/api/v1/admin/products/{id}/digital_assets", responses((status = 200, description = "Digital assets")), tag = "admin")]
pub async fn digital_assets_index(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Result<Json<Value>, ApiError> {
    let tx = read(&state, req).await?;
    let assets = ecom_fulfillment::digital_assets(&tx, &state.kernel.ports, id).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(list(assets.iter().map(asset_json).collect())))
}

#[utoipa::path(post, path = "/api/v1/admin/products/{id}/digital_assets", request_body = DigitalAssetBody, responses((status = 201, description = "Digital asset created")), tag = "admin")]
pub async fn digital_assets_create(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Result<impl IntoResponse, ApiError> {
    let (mut tx, body) = write_with::<DigitalAssetBody>(&state, req).await?;
    let input = DigitalAssetInput {
        variant_id: body.variant_id,
        file_id: body.file_token,
        authorized_clicks: body.authorized_clicks,
        authorized_days: body.authorized_days,
    };
    let asset = ecom_fulfillment::create_digital_asset(&mut tx, &state.kernel.ports, id, input)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok((StatusCode::CREATED, Json(asset_json(&asset))))
}

#[utoipa::path(delete, path = "/api/v1/admin/products/{id}/digital_assets/{asset_id}", responses((status = 204, description = "Digital asset and its links deleted")), tag = "admin")]
pub async fn digital_assets_destroy(State(state): State<AppState>, Path((id, asset)): Path<(Uuid, Uuid)>, req: Request) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    ecom_fulfillment::delete_digital_asset(&mut tx, id, asset).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/api/v1/admin/digital_links", params(("filter[order_id][eq]" = Option<String>, Query)), responses((status = 200, description = "Digital links")), tag = "admin")]
pub async fn digital_links_index(State(state): State<AppState>, req: Request) -> Result<Json<Value>, ApiError> {
    let order = super::inventory::Params::of(&req).id("filter[order_id][eq]")?;
    let tx = read(&state, req).await?;
    let links = ecom_fulfillment::digital_links(&tx, &state.kernel.ports, order).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(list(links.iter().map(|l| link_json(&state, l)).collect())))
}

#[utoipa::path(post, path = "/api/v1/admin/digital_links/{id}/reset", responses((status = 200, description = "Digital link reset")), tag = "admin")]
pub async fn digital_links_reset(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Result<Json<Value>, ApiError> {
    let mut tx = write(&state, req).await?;
    let link = ecom_fulfillment::reset_digital_link(&mut tx, &state.kernel.ports, id).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(link_json(&state, &link)))
}
