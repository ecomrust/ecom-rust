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
