use crate::error::ApiError;
use crate::files::public_path;
use crate::middleware::{LocaleContext, RequestAuth};
use crate::state::AppState;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use crate::query::{query_pairs, query_value};
use ecom_catalog::{
    UpdateMedia, destroy_media, list_media, media_for_file, update_media,
    UpdateOptionType, archive_product, destroy_product, draft_product, update_option_type,
    activate_product, attach_media, create_category, create_option_type, create_product,
    create_variant, destroy_variant, get_product_for, list_categories, list_option_types,
    list_products_for, update_product, update_variant, CreateProduct, CreateVariant, PriceBuyer,
    UpdateProduct,
    UpdateVariant,
};
use ecom_kernel::ports::dto::FileMeta;
use ecom_kernel::TenantContext;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Deserialize)]
pub struct ProductInput {
    pub name: String,
    pub slug: Option<String>,
    pub description: Option<String>,
    pub sku: Option<String>,
    pub price: Option<MoneyInput>,
    pub stock: Option<i32>,
    pub category_ids: Option<Vec<Uuid>>,
    pub tax_category_id: Option<Uuid>,
    pub delivery_profile_id: Option<Uuid>,
}

#[derive(Deserialize, Serialize)]
pub struct MoneyInput {
    pub amount: String,
    pub currency: Option<String>,
}

#[derive(Deserialize)]
pub struct ProductPatch {
    pub name: Option<String>,
    pub slug: Option<String>,
    pub description: Option<String>,
    pub category_ids: Option<Vec<Uuid>>,
    #[serde(default, deserialize_with = "nullable")]
    pub tax_category_id: Option<Option<Uuid>>,
    #[serde(default, deserialize_with = "nullable")]
    pub delivery_profile_id: Option<Option<Uuid>>,
}

#[derive(Deserialize)]
pub struct VariantInput {
    pub sku: Option<String>,
    pub price: Option<MoneyInput>,
    pub stock: Option<i32>,
    pub options: Option<Vec<OptionPick>>,
    #[serde(default, deserialize_with = "nullable")]
    pub tax_category_id: Option<Option<Uuid>>,
}

#[derive(Deserialize)]
pub struct OptionPick {
    pub option_type_id: Uuid,
    pub option_value_id: Uuid,
}

#[derive(Deserialize)]
pub struct OptionTypeInput {
    pub label: String,
    pub values: Option<Vec<String>>,
}

#[derive(Deserialize)]
pub struct CategoryInput {
    pub name: String,
    pub parent_id: Option<Uuid>,
}

#[derive(Deserialize)]
pub struct MediaInput {
    pub file_id: Uuid,
    pub alt: Option<String>,
}

#[derive(Serialize)]
pub struct ProductBody {
    pub id: Uuid,
    pub name: String,
    pub slug: String,
    pub description: Option<String>,
    pub status: String,
    pub default_variant_id: Option<Uuid>,
    pub category_ids: Vec<Uuid>,
    pub tax_category_id: Option<Uuid>,
    pub delivery_profile_id: Option<Uuid>,
    pub purchasable: bool,
    pub price: Option<MoneyBody>,
    pub created_at: String,
    pub updated_at: String,
    pub thumbnail_url: Option<String>,
    pub media: Vec<MediaBody>,
    pub variants: Vec<VariantBody>,
    pub extensions: serde_json::Value,
}

#[derive(Serialize)]
pub struct VariantBody {
    pub id: Uuid,
    pub sku: Option<String>,
    pub price: Option<MoneyBody>,
    pub stock: i32,
    pub available_stock: i32,
    pub in_stock: bool,
    pub purchasable: bool,
    pub option_value_ids: Vec<Uuid>,
    pub tax_category_id: Option<Uuid>,
}

#[derive(Serialize)]
pub struct MoneyBody {
    pub amount: String,
    pub currency: String,
}

#[derive(Serialize)]
pub struct MediaBody {
    pub id: Uuid,
    pub product_id: Uuid,
    pub file_id: Uuid,
    pub alt: Option<String>,
    pub position: i32,
    pub original_url: String,
}

fn media_body(media: ecom_catalog::MediaView) -> MediaBody {
    MediaBody {
        original_url: public_path(&media.storage_key),
        id: media.id,
        product_id: media.product_id,
        file_id: media.file_id,
        alt: media.alt,
        position: media.position,
    }
}

#[derive(Serialize)]
pub struct ListBody<T> {
    pub data: Vec<T>,
}

fn tenant(req: &axum::extract::Request) -> Result<TenantContext, ApiError> {
    let auth = req
        .extensions()
        .get::<RequestAuth>()
        .ok_or_else(ApiError::internal)?;
    let store_id = auth.store_id.ok_or_else(ApiError::store_required)?;
    let actor = auth
        .user_id
        .map(|id| format!("user:{id}"))
        .unwrap_or_else(|| "staff".into());
    Ok(TenantContext::new(store_id, actor))
}

fn product_body(view: ecom_catalog::ProductView) -> ProductBody {
    ProductBody {
        thumbnail_url: view.thumbnail().map(|m| public_path(&m.storage_key)),
        media: view.media.into_iter().map(media_body).collect(),
        id: view.id,
        name: view.name,
        slug: view.slug,
        description: view.description,
        status: view.status,
        default_variant_id: view.default_variant_id,
        category_ids: view.category_ids,
        tax_category_id: view.tax_category_id,
        delivery_profile_id: view.delivery_profile_id,
        purchasable: view.variants.iter().any(|v| v.price.is_some() && staff_in_stock(v)),
        price: view.price.map(money_body),
        created_at: view.created_at,
        updated_at: view.updated_at,
        variants: view.variants.into_iter().map(variant_body).collect(),
        extensions: serde_json::json!({}),
    }
}

async fn product_body_with_fields(
    tx: &ecom_kernel::Tx,
    view: ecom_catalog::ProductView,
) -> Result<ProductBody, ApiError> {
    let id = view.id;
    let mut body = product_body(view);
    body.extensions = ecom_kernel::custom_fields::load_extensions(tx, "product", id)
        .await
        .map_err(|_| ApiError::internal())?;
    Ok(body)
}

fn money_body(price: ecom_kernel::ports::dto::BasePrice) -> MoneyBody {
    MoneyBody {
        amount: price.amount,
        currency: price.currency,
    }
}

/// Staff see the default location's stock.
fn staff_in_stock(variant: &ecom_catalog::VariantView) -> bool {
    !variant.track_inventory || variant.available_stock > 0
}

fn variant_body(variant: ecom_catalog::VariantView) -> VariantBody {
    let in_stock = staff_in_stock(&variant);
    VariantBody {
        id: variant.id,
        in_stock,
        purchasable: variant.price.is_some() && in_stock,
        sku: variant.sku,
        price: variant.price.map(money_body),
        stock: variant.stock,
        available_stock: variant.available_stock,
        option_value_ids: variant.option_value_ids,
        tax_category_id: variant.tax_category_id,
    }
}

async fn read_body<T: serde::de::DeserializeOwned>(req: axum::extract::Request) -> Result<T, ApiError> {
    let bytes = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Err(ApiError::validation());
    };
    serde_json::from_value::<T>(value.clone()).map_err(|_| {
        let mut err = ApiError::validation();
        let present = |key: &str| value.get(key).filter(|v| !v.is_null());
        if present("stock").is_some_and(|v| i32::deserialize(v).is_err()) {
            err = err.with_field("stock", "must be a whole number");
        }
        if present("price").is_some_and(|v| MoneyInput::deserialize(v).is_err()) {
            err = err.with_field("price", "must have a decimal amount string");
        }
        err
    })
}

async fn begin(state: &AppState, ctx: &TenantContext) -> Result<ecom_kernel::Tx, ApiError> {
    state.db.begin(ctx).await.map_err(|_| ApiError::internal())
}

async fn commit(tx: ecom_kernel::Tx) -> Result<(), ApiError> {
    tx.commit().await.map_err(|_| ApiError::internal())
}

fn price_buyer(pairs: &[(String, String)]) -> Result<PriceBuyer, ApiError> {
    let parse = |key: &str| -> Result<Option<Uuid>, ApiError> {
        match query_value(pairs, key) {
            Some(raw) if !raw.is_empty() => Uuid::parse_str(raw)
                .map(Some)
                .map_err(|_| ApiError::validation()),
            _ => Ok(None),
        }
    };
    Ok(PriceBuyer {
        customer_id: parse("customer_id")?,
        company_id: parse("company_id")?,
    })
}

fn option_pairs(picks: Vec<OptionPick>) -> Vec<(Uuid, Uuid)> {
    picks
        .into_iter()
        .map(|pick| (pick.option_type_id, pick.option_value_id))
        .collect()
}

#[utoipa::path(get, path = "/api/v1/admin/products", params(("filter[search][contains]" = Option<String>, Query, description = "Name or SKU contains this text")), responses((status = 200, description = "Product list")), tag = "admin")]
pub async fn products_index(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<Json<ListBody<ProductBody>>, ApiError> {
    let ctx = tenant(&req)?;
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let pairs = query_pairs(&req);
    let search = query_value(&pairs, "filter[search][contains]");
    let buyer = price_buyer(&pairs)?;
    let rows = list_products_for(&tx, &state.kernel.ports, search, buyer)
        .await
        .map_err(ApiError::from_workflow)?;
    let mut data = Vec::new();
    for row in rows {
        data.push(product_body_with_fields(&tx, row).await?);
    }
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(ListBody { data }))
}

#[utoipa::path(post, path = "/api/v1/admin/products", responses((status = 201, description = "Product created")), tag = "admin")]
pub async fn products_create(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = tenant(&req)?;
    let input: ProductInput = read_body(req).await?;
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    let created = create_product(
        &mut tx,
        &state.kernel.ports,
        CreateProduct {
            name: input.name,
            slug: input.slug,
            description: input.description,
            sku: input.sku,
            price: input.price.map(|price| price.amount),
            stock: input.stock,
            category_ids: input.category_ids.unwrap_or_default(),
            tax_category_id: input.tax_category_id,
            delivery_profile_id: input.delivery_profile_id,
        },
    )
    .await
    .map_err(ApiError::from_workflow)?;
    let body = product_body_with_fields(&tx, created).await?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok((StatusCode::CREATED, Json(body)))
}

#[utoipa::path(get, path = "/api/v1/admin/products/{id}", responses((status = 200, description = "Product")), tag = "admin")]
pub async fn products_show(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: axum::extract::Request,
) -> Result<Json<ProductBody>, ApiError> {
    let ctx = tenant(&req)?;
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let buyer = price_buyer(&query_pairs(&req))?;
    let product = get_product_for(&tx, &state.kernel.ports, id, buyer)
        .await
        .map_err(ApiError::from_workflow)?;
    let body = product_body_with_fields(&tx, product).await?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(body))
}

#[utoipa::path(patch, path = "/api/v1/admin/products/{id}", responses((status = 200, description = "Product updated")), tag = "admin")]
pub async fn products_update(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: axum::extract::Request,
) -> Result<Json<ProductBody>, ApiError> {
    let ctx = tenant(&req)?;
    let bytes = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let input: ProductPatch = serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?;
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    let product = update_product(
        &mut tx,
        &state.kernel.ports,
        id,
        UpdateProduct {
            name: input.name,
            slug: input.slug,
            description: input.description,
            category_ids: input.category_ids,
            tax_category_id: input.tax_category_id,
            delivery_profile_id: input.delivery_profile_id,
        },
    )
    .await
    .map_err(ApiError::from_workflow)?;
    let body = product_body_with_fields(&tx, product).await?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(body))
}

#[utoipa::path(post, path = "/api/v1/admin/products/{id}/variants", responses((status = 201, description = "Variant created")), tag = "admin")]
pub async fn variants_create(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: axum::extract::Request,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = tenant(&req)?;
    let input: VariantInput = read_body(req).await?;
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    let variant = create_variant(
        &mut tx,
        &state.kernel.ports,
        id,
        CreateVariant {
            sku: input.sku,
            price: input.price.map(|price| price.amount),
            stock: input.stock,
            options: option_pairs(input.options.unwrap_or_default()),
            tax_category_id: input.tax_category_id.flatten(),
        },
    )
    .await
    .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok((StatusCode::CREATED, Json(variant_body(variant))))
}

#[utoipa::path(patch, path = "/api/v1/admin/products/{id}/variants/{vid}", responses((status = 200, description = "Variant updated")), tag = "admin")]
pub async fn variants_update(
    State(state): State<AppState>,
    Path((id, vid)): Path<(Uuid, Uuid)>,
    req: axum::extract::Request,
) -> Result<Json<VariantBody>, ApiError> {
    let ctx = tenant(&req)?;
    let input: VariantInput = read_body(req).await?;
    let mut tx = begin(&state, &ctx).await?;
    let patch = UpdateVariant {
        sku: input.sku,
        price: input.price.map(|price| price.amount),
        stock: input.stock,
        options: input.options.map(option_pairs),
        tax_category_id: input.tax_category_id,
    };
    let variant = update_variant(&mut tx, &state.kernel.ports, id, vid, patch)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(variant_body(variant)))
}

#[utoipa::path(delete, path = "/api/v1/admin/products/{id}/variants/{vid}", responses((status = 204, description = "Variant removed")), tag = "admin")]
pub async fn variants_destroy(
    State(state): State<AppState>,
    Path((id, vid)): Path<(Uuid, Uuid)>,
    req: axum::extract::Request,
) -> Result<StatusCode, ApiError> {
    let ctx = tenant(&req)?;
    let mut tx = begin(&state, &ctx).await?;
    destroy_variant(&mut tx, &state.kernel.ports, id, vid).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(post, path = "/api/v1/admin/products/{id}/activate", responses((status = 200, description = "Product activated")), tag = "admin")]
pub async fn products_activate(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: axum::extract::Request,
) -> Result<Json<ProductBody>, ApiError> {
    let ctx = tenant(&req)?;
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    let product = activate_product(&mut tx, &state.kernel.ports, id)
        .await
        .map_err(ApiError::from_workflow)?;
    let body = product_body_with_fields(&tx, product).await?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(body))
}

#[utoipa::path(post, path = "/api/v1/admin/products/{id}/archive", responses((status = 200, description = "Product archived")), tag = "admin")]
pub async fn products_archive(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: axum::extract::Request,
) -> Result<Json<ProductBody>, ApiError> {
    let ctx = tenant(&req)?;
    let mut tx = begin(&state, &ctx).await?;
    let product = archive_product(&mut tx, &state.kernel.ports, id).await.map_err(ApiError::from_workflow)?;
    let body = product_body_with_fields(&tx, product).await?;
    commit(tx).await?;
    Ok(Json(body))
}

#[utoipa::path(post, path = "/api/v1/admin/products/{id}/draft", responses((status = 200, description = "Product drafted")), tag = "admin")]
pub async fn products_draft(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: axum::extract::Request,
) -> Result<Json<ProductBody>, ApiError> {
    let ctx = tenant(&req)?;
    let mut tx = begin(&state, &ctx).await?;
    let product = draft_product(&mut tx, &state.kernel.ports, id).await.map_err(ApiError::from_workflow)?;
    let body = product_body_with_fields(&tx, product).await?;
    commit(tx).await?;
    Ok(Json(body))
}

#[utoipa::path(delete, path = "/api/v1/admin/products/{id}", responses((status = 204, description = "Product deleted")), tag = "admin")]
pub async fn products_destroy(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: axum::extract::Request,
) -> Result<StatusCode, ApiError> {
    let ctx = tenant(&req)?;
    let mut tx = begin(&state, &ctx).await?;
    destroy_product(&mut tx, &state.kernel.ports, id).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct OptionTypePatch {
    pub label: Option<String>,
    #[serde(alias = "values")]
    pub option_values: Option<Vec<OptionValueInput>>,
}

#[derive(Deserialize)]
pub struct OptionValueInput {
    pub id: Option<Uuid>,
    pub label: String,
}

pub(crate) fn option_type_json(row: &ecom_catalog::OptionTypeView) -> serde_json::Value {
    serde_json::json!({
        "id": row.id,
        "name": row.name,
        "label": row.label,
        "values": row.values.iter().map(|value| serde_json::json!({
            "id": value.id,
            "name": value.name,
            "label": value.label,
        })).collect::<Vec<_>>()
    })
}

#[utoipa::path(patch, path = "/api/v1/admin/option_types/{id}", responses((status = 200, description = "Option type updated")), tag = "admin")]
pub async fn option_types_update(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ctx = tenant(&req)?;
    let input: OptionTypePatch = read_body(req).await?;
    let patch = UpdateOptionType {
        label: input.label,
        option_values: input
            .option_values
            .map(|values| values.into_iter().map(|v| (v.id, v.label)).collect()),
    };
    let mut tx = begin(&state, &ctx).await?;
    let updated = update_option_type(&mut tx, id, patch).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(option_type_json(&updated)))
}

#[utoipa::path(get, path = "/api/v1/admin/option_types", responses((status = 200, description = "Option types")), tag = "admin")]
pub async fn option_types_index(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ctx = tenant(&req)?;
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let rows = list_option_types(&tx)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(serde_json::json!({ "data": rows.iter().map(option_type_json).collect::<Vec<_>>() })))
}

#[utoipa::path(post, path = "/api/v1/admin/option_types", responses((status = 201, description = "Option type created")), tag = "admin")]
pub async fn option_types_create(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = tenant(&req)?;
    let bytes = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let input: OptionTypeInput =
        serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?;
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    let created = create_option_type(&mut tx, &input.label, &input.values.unwrap_or_default())
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok((StatusCode::CREATED, Json(option_type_json(&created))))
}

#[utoipa::path(get, path = "/api/v1/admin/categories", responses((status = 200, description = "Categories")), tag = "admin")]
pub async fn categories_index(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ctx = tenant(&req)?;
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let rows = list_categories(&tx)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(serde_json::json!({ "data": rows.iter().map(|row| serde_json::json!({
        "id": row.id,
        "name": row.name,
        "permalink": row.permalink,
        "parent_id": row.parent_id,
    })).collect::<Vec<_>>() })))
}

#[utoipa::path(post, path = "/api/v1/admin/categories", responses((status = 201, description = "Category created")), tag = "admin")]
pub async fn categories_create(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = tenant(&req)?;
    let bytes = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let input: CategoryInput = serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?;
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    let created = create_category(&mut tx, &input.name, input.parent_id)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "id": created.id,
            "name": created.name,
            "permalink": created.permalink,
            "parent_id": created.parent_id,
        })),
    ))
}

#[utoipa::path(post, path = "/api/v1/admin/files", params(("visibility" = Option<String>, Query, description = "public for images up to 10 MiB, or private for a downloadable file of up to 20 MiB")), responses((status = 201, description = "File uploaded")), tag = "admin")]
pub async fn files_upload(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = tenant(&req)?;
    let content_type = req
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let pairs = crate::query::query_pairs(&req);
    let private = match crate::query::query_value(&pairs, "visibility") {
        None | Some("public") => false,
        Some("private") => true,
        Some(_) => return Err(ApiError::validation().with_field("visibility", "must be public or private")),
    };
    let limit = if private { crate::routing::PRIVATE_UPLOAD_BODY_LIMIT } else { crate::routing::UPLOAD_BODY_LIMIT };
    let bytes = axum::body::to_bytes(req.into_body(), limit)
        .await
        .map_err(|_| ApiError::request_too_large())?;
    let (filename, declared, file_bytes) = parse_multipart(&content_type, &bytes)?;
    let files = &state.kernel.ports.file;
    let meta = FileMeta {
        filename,
        content_type: declared,
    };
    let stored = if private {
        files.put_private(&ctx, &file_bytes, meta).await.map_err(ApiError::from_workflow)?
    } else {
        let stored = files.put(&ctx, &file_bytes, meta).await.map_err(ApiError::from_workflow)?;
        files.verify(&ctx, stored.id).await.map_err(ApiError::from_workflow)?;
        stored
    };
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "id": stored.id,
            "filename": stored.filename,
            "content_type": stored.content_type,
            "byte_size": stored.byte_size,
        })),
    ))
}

fn parse_multipart(content_type: &str, body: &[u8]) -> Result<(String, String, Vec<u8>), ApiError> {
    let boundary = content_type
        .split("boundary=")
        .nth(1)
        .map(|value| value.trim().trim_matches('"'))
        .filter(|value| !value.is_empty())
        .ok_or_else(ApiError::validation)?;
    let marker = format!("--{boundary}");
    // Later delimiters start on their own line, so image bytes do not split a part.
    let delimiter = format!("\r\n{marker}");
    let mut parts = Vec::new();
    let mut start = find_subslice(body, marker.as_bytes()).ok_or_else(ApiError::validation)? + marker.len();
    loop {
        if body.get(start..start + 2) == Some(b"--") {
            break;
        }
        if body.get(start..start + 2) == Some(b"\r\n") {
            start += 2;
        }
        let Some(pos) = find_subslice(&body[start..], delimiter.as_bytes()) else {
            break;
        };
        parts.push(&body[start..start + pos]);
        start += pos + delimiter.len();
    }
    for part in parts {
        let Some(split) = find_subslice(part, b"\r\n\r\n") else {
            continue;
        };
        let headers = String::from_utf8_lossy(&part[..split]);
        let data = &part[split + 4..];
        if !headers.contains("filename=") {
            continue;
        }
        let filename = headers
            .split("filename=")
            .nth(1)
            .and_then(|rest| rest.split('"').nth(1))
            .unwrap_or("upload")
            .to_string();
        let declared = headers
            .lines()
            .find(|line| line.to_ascii_lowercase().starts_with("content-type:"))
            .and_then(|line| line.split(':').nth(1))
            .map(|value| value.trim().to_string())
            .unwrap_or_else(|| "application/octet-stream".into());
        return Ok((filename, declared, data.to_vec()));
    }
    Err(ApiError::validation())
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

#[utoipa::path(post, path = "/api/v1/admin/products/{id}/media", responses((status = 201, description = "Media attached")), tag = "admin")]
pub async fn media_create(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: axum::extract::Request,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = tenant(&req)?;
    let bytes = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let input: MediaInput = serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?;
    state
        .kernel
        .ports
        .file
        .verify(&ctx, input.file_id)
        .await
        .map_err(ApiError::from_workflow)?;
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    let media = attach_media(&mut tx, &state.kernel.ports, id, input.file_id, input.alt)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok((StatusCode::CREATED, Json(media_body(media))))
}

#[utoipa::path(get, path = "/api/v1/admin/media/{id}", responses((status = 200, description = "Media")), tag = "admin")]
pub async fn media_show(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: axum::extract::Request,
) -> Result<Json<MediaBody>, ApiError> {
    let ctx = tenant(&req)?;
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let media = media_for_file(&tx, &state.kernel.ports, id)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(media_body(media)))
}

#[utoipa::path(get, path = "/api/v1/admin/products/{id}/media", responses((status = 200, description = "Product media")), tag = "admin")]
pub async fn media_index(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: axum::extract::Request,
) -> Result<Json<ListBody<MediaBody>>, ApiError> {
    let ctx = tenant(&req)?;
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    let rows = list_media(&tx, &state.kernel.ports, id).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(ListBody { data: rows.into_iter().map(media_body).collect() }))
}

#[derive(Deserialize)]
pub struct MediaPatch {
    #[serde(default, deserialize_with = "nullable")]
    pub alt: Option<Option<String>>,
    pub position: Option<i32>,
}

fn nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

#[utoipa::path(patch, path = "/api/v1/admin/products/{id}/media/{mid}", responses((status = 200, description = "Media updated")), tag = "admin")]
pub async fn media_update(
    State(state): State<AppState>,
    Path((id, mid)): Path<(Uuid, Uuid)>,
    req: axum::extract::Request,
) -> Result<Json<MediaBody>, ApiError> {
    let ctx = tenant(&req)?;
    let input: MediaPatch = read_body(req).await?;
    let mut tx = begin(&state, &ctx).await?;
    let patch = UpdateMedia { alt: input.alt, position: input.position };
    let media = update_media(&mut tx, &state.kernel.ports, id, mid, patch).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(media_body(media)))
}

#[utoipa::path(delete, path = "/api/v1/admin/products/{id}/media/{mid}", responses((status = 204, description = "Media removed")), tag = "admin")]
pub async fn media_destroy(
    State(state): State<AppState>,
    Path((id, mid)): Path<(Uuid, Uuid)>,
    req: axum::extract::Request,
) -> Result<StatusCode, ApiError> {
    let ctx = tenant(&req)?;
    let mut tx = begin(&state, &ctx).await?;
    destroy_media(&mut tx, id, mid).await.map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

// LocaleContext is read by store handlers; admin catalog writes stay on the tenant tx.
#[allow(dead_code)]
fn _locale(_: Option<LocaleContext>) {}
