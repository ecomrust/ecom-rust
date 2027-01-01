use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use ecom_customers::groups;
use ecom_kernel::Tx;
use ecom_pricing::lists::PriceListInput;
use ecom_stores::catalogs::{self, CatalogInput, QuantityTerm};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::inventory::{commit, read, write, write_with};
use crate::error::ApiError;
use crate::state::AppState;

type Reply = Result<Json<Value>, ApiError>;

fn created(value: impl serde::Serialize) -> Result<(StatusCode, Json<Value>), ApiError> {
    Ok((StatusCode::CREATED, Json(json!(value))))
}

fn list_body<T: serde::Serialize>(data: Vec<T>) -> Json<Value> {
    Json(json!({ "data": data }))
}

#[derive(Deserialize)]
pub struct CatalogBody {
    pub name: Option<String>,
    pub description: Option<String>,
    #[serde(default, deserialize_with = "nullable_i32")]
    pub minimum_order_quantity: Option<Option<i32>>,
    #[serde(default, deserialize_with = "nullable_i32")]
    pub order_multiple: Option<Option<i32>>,
}

fn nullable_i32<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<i32>>, D::Error> {
    Option::<i32>::deserialize(d).map(Some)
}

#[derive(Deserialize)]
pub struct ProductIds {
    pub product_ids: Vec<Uuid>,
}

#[derive(Deserialize)]
pub struct QuantityBody {
    pub terms: Vec<QuantityTermBody>,
}

#[derive(Deserialize)]
pub struct QuantityTermBody {
    pub product_id: Option<Uuid>,
    pub variant_id: Option<Uuid>,
    pub minimum_order_quantity: Option<i32>,
    pub order_multiple: Option<i32>,
}

#[derive(Deserialize)]
pub struct AssignBody {
    pub audience_type: Option<String>,
    pub audience_id: Option<Uuid>,
    pub customer_group_id: Option<Uuid>,
    pub company_id: Option<Uuid>,
}

#[derive(Deserialize)]
pub struct PriceListBody {
    pub name: Option<String>,
    pub description: Option<String>,
}

#[derive(Deserialize)]
pub struct GroupBody {
    pub name: Option<String>,
    pub description: Option<String>,
    pub customer_ids: Option<Vec<Uuid>>,
}

#[derive(Deserialize)]
pub struct GroupBulkBody {
    #[serde(default)]
    pub ids: Vec<Uuid>,
    #[serde(default)]
    pub customer_ids: Vec<Uuid>,
    pub customer_group_ids: Vec<Uuid>,
}

impl GroupBulkBody {
    fn customer_ids(&self) -> &[Uuid] {
        if self.ids.is_empty() {
            &self.customer_ids
        } else {
            &self.ids
        }
    }
}

fn catalog_input(body: CatalogBody) -> CatalogInput {
    CatalogInput {
        name: body.name,
        description: body.description,
        minimum_order_quantity: body.minimum_order_quantity,
        order_multiple: body.order_multiple,
    }
}

#[utoipa::path(get, path = "/api/v1/admin/catalogs", responses((status = 200, description = "Catalogs")), tag = "admin")]
pub async fn catalogs_index(State(state): State<AppState>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    let data = catalogs::list(&tx).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(list_body(data))
}

#[utoipa::path(post, path = "/api/v1/admin/catalogs", responses((status = 201, description = "Catalog created")), tag = "admin")]
pub async fn catalogs_create(
    State(state): State<AppState>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, body): (Tx, CatalogBody) = write_with(&state, req).await?;
    let catalog = catalogs::create(&mut tx, catalog_input(body))
        .await
        .map_err(ApiError::from_workflow)?;
    ecom_pricing::lists::create_owned(&mut tx, catalog.id, &catalog.name)
        .await
        .map_err(ApiError::from_workflow)?;
    let catalog = catalogs::show(&tx, catalog.id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    created(catalog)
}

#[utoipa::path(get, path = "/api/v1/admin/catalogs/{id}", responses((status = 200, description = "Catalog")), tag = "admin")]
pub async fn catalogs_show(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    let catalog = catalogs::show(&tx, id).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!(catalog)))
}

#[utoipa::path(patch, path = "/api/v1/admin/catalogs/{id}", responses((status = 200, description = "Catalog updated")), tag = "admin")]
pub async fn catalogs_update(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, body): (Tx, CatalogBody) = write_with(&state, req).await?;
    let catalog = catalogs::update(&mut tx, id, catalog_input(body))
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!(catalog)))
}

#[utoipa::path(delete, path = "/api/v1/admin/catalogs/{id}", responses((status = 204, description = "Catalog deleted")), tag = "admin")]
pub async fn catalogs_destroy(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    catalogs::delete(&mut tx, id).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(post, path = "/api/v1/admin/catalogs/{id}/activate", responses((status = 200, description = "Catalog activated")), tag = "admin")]
pub async fn catalogs_activate(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let mut tx = write(&state, req).await?;
    let catalog = catalogs::set_status(&mut tx, id, "active")
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!(catalog)))
}

#[utoipa::path(post, path = "/api/v1/admin/catalogs/{id}/deactivate", responses((status = 200, description = "Catalog deactivated")), tag = "admin")]
pub async fn catalogs_deactivate(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let mut tx = write(&state, req).await?;
    let catalog = catalogs::set_status(&mut tx, id, "inactive")
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!(catalog)))
}

#[utoipa::path(post, path = "/api/v1/admin/catalogs/{id}/assign", responses((status = 201, description = "Catalog assigned")), tag = "admin")]
pub async fn catalogs_assign(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, body): (Tx, AssignBody) = write_with(&state, req).await?;
    let (audience_type, audience_id) = match (
        body.audience_type.as_deref(),
        body.audience_id,
        body.customer_group_id,
        body.company_id,
    ) {
        (_, _, Some(_), Some(_)) => {
            return Err(ApiError::validation().with_field(
                "audience_id",
                "names exactly one customer group or one company",
            ));
        }
        (Some(kind), Some(audience), None, None) => (kind.to_string(), audience),
        (None | Some("customer_group"), None, Some(group), None) => {
            ("customer_group".into(), group)
        }
        (None | Some("company"), None, None, Some(company)) => ("company".into(), company),
        _ => {
            return Err(ApiError::validation().with_field(
                "audience_id",
                "names exactly one customer group or one company",
            ));
        }
    };
    let assignment = catalogs::assign(&mut tx, id, &audience_type, audience_id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    created(assignment)
}

#[utoipa::path(delete, path = "/api/v1/admin/catalog_assignments/{id}", responses((status = 204, description = "Assignment removed")), tag = "admin")]
pub async fn catalog_assignments_destroy(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    catalogs::unassign(&mut tx, id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/api/v1/admin/catalogs/{id}/products", responses((status = 200, description = "Catalog products")), tag = "admin")]
pub async fn catalog_products_index(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let currency = super::inventory::Params::of(&req)
        .get("currency")
        .map(str::to_string);
    let tx = read(&state, req).await?;
    let data = catalogs::products(&tx, id, currency.as_deref())
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(list_body(data))
}

#[utoipa::path(post, path = "/api/v1/admin/catalogs/{id}/products", responses((status = 200, description = "Catalog products added")), tag = "admin")]
pub async fn catalog_products_create(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, body): (Tx, ProductIds) = write_with(&state, req).await?;
    let added = catalogs::add_products(&mut tx, id, &body.product_ids)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!({ "added_count": added })))
}

#[utoipa::path(delete, path = "/api/v1/admin/catalogs/{id}/products", responses((status = 200, description = "Catalog products removed")), tag = "admin")]
pub async fn catalog_products_destroy(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, body): (Tx, ProductIds) = write_with(&state, req).await?;
    let removed = catalogs::remove_products(&mut tx, id, &body.product_ids)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!({ "removed_count": removed })))
}

#[utoipa::path(get, path = "/api/v1/admin/catalogs/{id}/quantity_rules", responses((status = 200, description = "Catalog quantity rules")), tag = "admin")]
pub async fn catalog_quantity_rules_index(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let tx = read(&state, req).await?;
    let data = catalogs::quantity_rules(&tx, id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(list_body(data))
}

#[utoipa::path(put, path = "/api/v1/admin/catalogs/{id}/quantity_rules", responses((status = 200, description = "Catalog quantity rules saved")), tag = "admin")]
pub async fn catalog_quantity_rules_put(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, body): (Tx, QuantityBody) = write_with(&state, req).await?;
    let terms: Vec<QuantityTerm> = body
        .terms
        .into_iter()
        .map(|term| QuantityTerm {
            product_id: term.product_id,
            variant_id: term.variant_id,
            minimum_order_quantity: term.minimum_order_quantity,
            order_multiple: term.order_multiple,
        })
        .collect();
    let updated = catalogs::put_quantity_rules(&mut tx, id, &terms)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!({ "updated_count": updated })))
}

#[utoipa::path(get, path = "/api/v1/admin/price_lists", responses((status = 200, description = "Price lists")), tag = "admin")]
pub async fn price_lists_index(State(state): State<AppState>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    let data = ecom_pricing::lists::list(&tx)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(list_body(data))
}

#[utoipa::path(post, path = "/api/v1/admin/price_lists", responses((status = 201, description = "Price list created")), tag = "admin")]
pub async fn price_lists_create(
    State(state): State<AppState>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, body): (Tx, PriceListBody) = write_with(&state, req).await?;
    let list = ecom_pricing::lists::create(
        &mut tx,
        PriceListInput {
            name: body.name,
            description: body.description,
        },
    )
    .await
    .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    created(list)
}

#[utoipa::path(get, path = "/api/v1/admin/price_lists/{id}", responses((status = 200, description = "Price list")), tag = "admin")]
pub async fn price_lists_show(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let tx = read(&state, req).await?;
    let list = ecom_pricing::lists::show(&tx, id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!(list)))
}

#[utoipa::path(patch, path = "/api/v1/admin/price_lists/{id}", responses((status = 200, description = "Price list updated")), tag = "admin")]
pub async fn price_lists_update(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, body): (Tx, PriceListBody) = write_with(&state, req).await?;
    let list = ecom_pricing::lists::update(
        &mut tx,
        id,
        PriceListInput {
            name: body.name,
            description: body.description,
        },
    )
    .await
    .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!(list)))
}

#[utoipa::path(delete, path = "/api/v1/admin/price_lists/{id}", responses((status = 204, description = "Price list deleted")), tag = "admin")]
pub async fn price_lists_destroy(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    ecom_pricing::lists::delete(&mut tx, id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(post, path = "/api/v1/admin/price_lists/{id}/activate", responses((status = 200, description = "Price list activated")), tag = "admin")]
pub async fn price_lists_activate(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let mut tx = write(&state, req).await?;
    let list = ecom_pricing::lists::set_status(&mut tx, id, "active")
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!(list)))
}

#[utoipa::path(post, path = "/api/v1/admin/price_lists/{id}/deactivate", responses((status = 200, description = "Price list deactivated")), tag = "admin")]
pub async fn price_lists_deactivate(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let mut tx = write(&state, req).await?;
    let list = ecom_pricing::lists::set_status(&mut tx, id, "inactive")
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!(list)))
}

#[utoipa::path(get, path = "/api/v1/admin/price_lists/{id}/products", responses((status = 200, description = "Price list products")), tag = "admin")]
pub async fn price_list_products_index(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let tx = read(&state, req).await?;
    let data = ecom_pricing::lists::products(&tx, id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(list_body(data))
}

#[utoipa::path(post, path = "/api/v1/admin/price_lists/{id}/add_products", responses((status = 200, description = "Price list products added")), tag = "admin")]
pub async fn price_list_products_add(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, body): (Tx, ProductIds) = write_with(&state, req).await?;
    let added = ecom_pricing::lists::add_products(&mut tx, id, &body.product_ids)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!({ "added_count": added })))
}

#[utoipa::path(post, path = "/api/v1/admin/price_lists/{id}/remove_products", responses((status = 200, description = "Price list products removed")), tag = "admin")]
pub async fn price_list_products_remove(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, body): (Tx, ProductIds) = write_with(&state, req).await?;
    let removed = ecom_pricing::lists::remove_products(&mut tx, id, &body.product_ids)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!({ "removed_count": removed })))
}

#[utoipa::path(get, path = "/api/v1/admin/customer_groups", responses((status = 200, description = "Customer groups")), tag = "admin")]
pub async fn customer_groups_index(State(state): State<AppState>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    let data = groups::list(&tx).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(list_body(data))
}

#[utoipa::path(post, path = "/api/v1/admin/customer_groups", responses((status = 201, description = "Customer group created")), tag = "admin")]
pub async fn customer_groups_create(
    State(state): State<AppState>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, body): (Tx, GroupBody) = write_with(&state, req).await?;
    let name = body
        .name
        .ok_or_else(|| ApiError::validation().with_field("name", "is required"))?;
    let group = groups::create(
        &mut tx,
        &name,
        body.description,
        body.customer_ids.as_deref().unwrap_or(&[]),
    )
    .await
    .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    created(group)
}

#[utoipa::path(get, path = "/api/v1/admin/customer_groups/{id}", responses((status = 200, description = "Customer group")), tag = "admin")]
pub async fn customer_groups_show(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let tx = read(&state, req).await?;
    let group = groups::show(&tx, id).await.map_err(ApiError::from_workflow)?;
    let members = groups::member_ids(&tx, id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    let mut body = json!(group);
    body["customer_ids"] = json!(members);
    Ok(Json(body))
}

#[utoipa::path(patch, path = "/api/v1/admin/customer_groups/{id}", responses((status = 200, description = "Customer group updated")), tag = "admin")]
pub async fn customer_groups_update(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, body): (Tx, GroupBody) = write_with(&state, req).await?;
    let group = groups::update(&mut tx, id, body.name.as_deref(), body.description.map(Some))
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!(group)))
}

#[utoipa::path(delete, path = "/api/v1/admin/customer_groups/{id}", responses((status = 204, description = "Customer group deleted")), tag = "admin")]
pub async fn customer_groups_destroy(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    groups::delete(&mut tx, id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(post, path = "/api/v1/admin/customers/bulk_add_to_groups", responses((status = 200, description = "Customers added to groups")), tag = "admin")]
pub async fn customers_bulk_add_to_groups(State(state): State<AppState>, req: Request) -> Reply {
    let (mut tx, body): (Tx, GroupBulkBody) = write_with(&state, req).await?;
    let added = groups::bulk_add(&mut tx, body.customer_ids(), &body.customer_group_ids)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!({ "added_count": added })))
}

#[utoipa::path(post, path = "/api/v1/admin/customers/bulk_remove_from_groups", responses((status = 200, description = "Customers removed from groups")), tag = "admin")]
pub async fn customers_bulk_remove_from_groups(State(state): State<AppState>, req: Request) -> Reply {
    let (mut tx, body): (Tx, GroupBulkBody) = write_with(&state, req).await?;
    let removed = groups::bulk_remove(&mut tx, body.customer_ids(), &body.customer_group_ids)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!({ "removed_count": removed })))
}
