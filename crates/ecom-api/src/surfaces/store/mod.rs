use crate::error::ApiError;
use crate::idempotency::{self, IdempotencyClaim};
use crate::middleware::{LocaleContext, RequestAuth};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use ecom_kernel::TenantContext;
use rand::RngCore;
use sea_orm::{ConnectionTrait, Statement};
use serde::Serialize;
use sha2::{Digest, Sha256};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct StoreSkeleton {
    pub ok: bool,
    pub channel: String,
}

#[derive(Serialize)]
pub struct CartCreated {
    pub id: Uuid,
    pub token: String,
}

#[utoipa::path(
    get,
    path = "/api/v1/store",
    responses((status = 200, description = "Store skeleton", body = StoreSkeleton)),
    tag = "store"
)]
pub async fn store_get(req: axum::extract::Request) -> Json<StoreSkeleton> {
    let channel = req
        .extensions()
        .get::<LocaleContext>()
        .map(|locale| locale.channel_code.clone())
        .unwrap_or_default();
    Json(StoreSkeleton { ok: true, channel })
}

pub async fn cart_create(
    State(state): State<crate::state::AppState>,
    req: axum::extract::Request,
) -> Result<impl IntoResponse, ApiError> {
    let auth = req
        .extensions()
        .get::<RequestAuth>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let locale = req
        .extensions()
        .get::<LocaleContext>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let claim = req.extensions().get::<IdempotencyClaim>().cloned();
    let store_id = auth
        .store_id
        .ok_or_else(ApiError::authentication_required)?;
    let api_key_id = auth.api_key_id.ok_or_else(ApiError::invalid_api_key)?;
    let ctx = TenantContext::new(store_id, format!("api_key:{api_key_id}"));
    let tx = state
        .db
        .begin(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    if let Some(claim) = &claim {
        idempotency::mark_committed(&tx, claim.id).await?;
    }
    let id = Uuid::now_v7();
    let mut raw = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    let token = raw.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let token_hash = Sha256::digest(token.as_bytes()).to_vec();
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO carts (id, store_id, channel_id, market_id, token_hash, metadata, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, $5, '{}'::jsonb, now(), now())"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO carts (id, store_id, channel_id, market_id, token_hash, metadata, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, '{}', datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), store_id),
                uuid_val(tx.dialect(), locale.channel_id),
                uuid_val(tx.dialect(), locale.market_id),
                token_hash.into(),
            ],
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok((StatusCode::CREATED, Json(CartCreated { id, token })))
}

#[utoipa::path(
    get,
    path = "/api/v1/store/products/{id_or_slug}",
    responses((status = 200, description = "Published product")),
    tag = "store"
)]
pub async fn product_show(
    State(state): State<crate::state::AppState>,
    Path(id_or_slug): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let auth = req
        .extensions()
        .get::<crate::middleware::RequestAuth>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let locale = req
        .extensions()
        .get::<LocaleContext>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, "storefront");
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let product = ecom_catalog::store_product(&tx, &state.kernel.ports, locale.channel_id, &id_or_slug)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    let price = product
        .variants
        .iter()
        .find_map(|variant| variant.price.clone());
    Ok(Json(serde_json::json!({
        "id": product.id,
        "name": product.name,
        "slug": product.slug,
        "description": product.description,
        "purchasable": product.purchasable,
        "default_variant_id": product.default_variant_id,
        "price": price.map(|price| serde_json::json!({
            "amount": price.amount,
            "currency": price.currency,
        })),
    })))
}

fn store_product_json(product: &ecom_catalog::ProductView) -> serde_json::Value {
    let price = product
        .variants
        .iter()
        .find_map(|variant| variant.price.clone());
    serde_json::json!({
        "id": product.id,
        "name": product.name,
        "slug": product.slug,
        "description": product.description,
        "purchasable": product.purchasable,
        "default_variant_id": product.default_variant_id,
        "price": price.map(|price| serde_json::json!({
            "amount": price.amount,
            "currency": price.currency,
        })),
    })
}

fn query_pairs(req: &axum::extract::Request) -> Vec<(String, String)> {
    req.uri()
        .query()
        .map(|query| {
            url_decode_pairs(query)
        })
        .unwrap_or_default()
}

fn url_decode_pairs(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            (percent_decode(key), percent_decode(value))
        })
        .collect()
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = &raw[i + 1..i + 3];
                if let Ok(value) = u8::from_str_radix(hex, 16) {
                    out.push(value);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_value<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

fn request_scope(req: &axum::extract::Request) -> Result<(Uuid, Uuid), ApiError> {
    let auth = req
        .extensions()
        .get::<RequestAuth>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let locale = req
        .extensions()
        .get::<LocaleContext>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    Ok((store_id, locale.channel_id))
}

async fn store_scope(
    state: &crate::state::AppState,
    store_id: Uuid,
    channel: Uuid,
) -> Result<ecom_kernel::Tx, ApiError> {
    let ctx = TenantContext::new(store_id, "storefront");
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let _ = channel;
    Ok(tx)
}

fn list_body(page: ecom_catalog::StoreProductPage) -> serde_json::Value {
    serde_json::json!({
        "data": page.products.iter().map(store_product_json).collect::<Vec<_>>(),
        "meta": {
            "next_cursor": page.next_cursor.map(|id| id.to_string()),
            "has_more": page.has_more,
            "total_count": page.total_count,
        }
    })
}

async fn list_query(
    state: &crate::state::AppState,
    store_id: Uuid,
    pairs: &[(String, String)],
) -> Result<ecom_catalog::StoreListQuery, ApiError> {
    let cursor = match query_value(pairs, "cursor") {
        Some(raw) if !raw.is_empty() => {
            Some(Uuid::parse_str(raw).map_err(|_| ApiError::validation())?)
        }
        _ => None,
    };
    let category_id = match query_value(pairs, "filter[category_id][in]") {
        Some(raw) if !raw.is_empty() => Some(
            Uuid::parse_str(raw.split(',').next().unwrap_or(raw))
                .map_err(|_| ApiError::validation())?,
        ),
        _ => None,
    };
    let product_ids = if let Some(search) = query_value(pairs, "filter[search][contains]") {
        let tenant = TenantContext::new(store_id, "storefront");
        let page = state
            .kernel
            .ports
            .search
            .database_search(
                &tenant,
                &ecom_kernel::ports::dto::SearchRequest {
                    query: search.to_string(),
                },
            )
            .await
            .map_err(ApiError::from_workflow)?;
        Some(page.product_ids)
    } else {
        None
    };
    Ok(ecom_catalog::StoreListQuery {
        cursor,
        category_id,
        product_ids,
    })
}

#[utoipa::path(
    get,
    path = "/api/v1/store/products",
    responses((status = 200, description = "Published products")),
    tag = "store"
)]
pub async fn products_index(
    State(state): State<crate::state::AppState>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let pairs = query_pairs(&req);
    let (store_id, channel) = request_scope(&req)?;
    let query = list_query(&state, store_id, &pairs).await?;
    let tx = store_scope(&state, store_id, channel).await?;
    let page = ecom_catalog::store_products(&tx, &state.kernel.ports, channel, query)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(list_body(page)))
}

#[utoipa::path(
    get,
    path = "/api/v1/store/products/filters",
    responses((status = 200, description = "Product filters")),
    tag = "store"
)]
pub async fn products_filters(
    State(state): State<crate::state::AppState>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let pairs = query_pairs(&req);
    let (store_id, channel) = request_scope(&req)?;
    let query = list_query(&state, store_id, &pairs).await?;
    let tx = store_scope(&state, store_id, channel).await?;
    let page = ecom_catalog::store_products(&tx, &state.kernel.ports, channel, query)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(serde_json::json!({
        "filters": [],
        "sort_options": ["name"],
        "default_sort": "name",
        "total_count": page.total_count,
    })))
}

#[utoipa::path(
    get,
    path = "/api/v1/store/categories",
    responses((status = 200, description = "Published categories")),
    tag = "store"
)]
pub async fn categories_index(
    State(state): State<crate::state::AppState>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (store_id, channel) = request_scope(&req)?;
    let tx = store_scope(&state, store_id, channel).await?;
    let categories = ecom_catalog::store_categories(&tx, channel)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(serde_json::json!({
        "data": categories.iter().map(|category| serde_json::json!({
            "id": category.id,
            "name": category.name,
            "permalink": category.permalink,
            "parent_id": category.parent_id,
        })).collect::<Vec<_>>(),
        "meta": { "next_cursor": null, "has_more": false }
    })))
}

#[utoipa::path(
    get,
    path = "/api/v1/store/categories/{id_or_permalink}",
    responses((status = 200, description = "Published category")),
    tag = "store"
)]
pub async fn category_show(
    State(state): State<crate::state::AppState>,
    Path(id_or_permalink): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (store_id, channel) = request_scope(&req)?;
    let tx = store_scope(&state, store_id, channel).await?;
    let category = ecom_catalog::store_category(&tx, channel, &id_or_permalink)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(serde_json::json!({
        "id": category.id,
        "name": category.name,
        "permalink": category.permalink,
        "parent_id": category.parent_id,
    })))
}

pub async fn cart_touch(
    Path(id): Path<String>,
    req: axum::extract::Request,
) -> Result<impl IntoResponse, ApiError> {
    let token =
        idempotency::cart_token(req.headers()).ok_or_else(ApiError::idempotency_unsupported)?;
    let _ = (id, token);
    Ok(Json(serde_json::json!({ "ok": true })))
}

fn backend(dialect: ecom_db::Dialect) -> sea_orm::DatabaseBackend {
    match dialect {
        ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
    }
}

fn uuid_val(dialect: ecom_db::Dialect, id: Uuid) -> sea_orm::Value {
    match dialect {
        ecom_db::Dialect::Postgres => id.to_string().into(),
        ecom_db::Dialect::Sqlite => id.as_bytes().to_vec().into(),
    }
}
