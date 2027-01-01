use crate::error::ApiError;
use crate::state::AppState;
use axum::Json;
use axum::extract::{Path, State};
use ecom_stores::{AdminStorePatch, load_admin_store, patch_market, save_admin_store};
use serde::Deserialize;
use uuid::Uuid;

fn tenant(req: &axum::extract::Request) -> Result<ecom_kernel::TenantContext, ApiError> {
    super::admin_tenant(req)
}

fn store_json(store: ecom_stores::AdminStoreSettings, surcharge: Option<ecom_pricing::OrderSurcharge>) -> serde_json::Value {
    serde_json::json!({
        "name": store.name,
        "timezone": store.timezone,
        "storefront_url": store.storefront_url,
        "sender_email": store.sender_email,
        "support_email": store.support_email,
        "send_customer_emails": store.send_customer_emails,
        "reservation_hold_minutes": store.reservation_hold_minutes,
        "lock_version": store.lock_version,
        "tax_inclusive": store.tax_inclusive,
        "return_window_days": store.return_window_days,
        "order_surcharge": surcharge,
    })
}

fn market_json(market: ecom_kernel::ports::dto::MarketInfo) -> serde_json::Value {
    serde_json::json!({
        "id": market.id,
        "name": market.name,
        "currency": market.currency,
        "is_default": market.is_default,
        "tax_inclusive": market.tax_inclusive,
        "default_country_code": market.default_country_code,
        "return_window_days": market.return_window_days,
    })
}

#[utoipa::path(get, path = "/api/v1/admin/store", responses((status = 200, description = "Store settings")), tag = "admin")]
pub async fn store_show(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ctx = tenant(&req)?;
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let store = load_admin_store(&tx)
        .await
        .map_err(ApiError::from_workflow)?;
    let surcharge = ecom_pricing::order_surcharge(&tx).await.map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(store_json(store, surcharge)))
}

#[derive(Deserialize)]
struct StorePatchBody {
    name: Option<String>,
    timezone: Option<String>,
    storefront_url: Option<String>,
    sender_email: Option<String>,
    support_email: Option<String>,
    send_customer_emails: Option<bool>,
    reservation_hold_minutes: Option<i32>,
    return_window_days: Option<i32>,
    lock_version: Option<i32>,
    #[serde(default, deserialize_with = "nullable")]
    order_surcharge: Option<Option<ecom_pricing::OrderSurchargeInput>>,
}

fn nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

#[utoipa::path(patch, path = "/api/v1/admin/store", responses((status = 200, description = "Store settings saved")), tag = "admin")]
pub async fn store_update(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ctx = tenant(&req)?;
    let bytes = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?;
    let body: StorePatchBody =
        serde_json::from_value(value.clone()).map_err(|_| ApiError::validation())?;
    let lock_version = body.lock_version.ok_or_else(ApiError::validation)?;
    let mut tx = state
        .db
        .begin(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let store = save_admin_store(
        &mut tx,
        AdminStorePatch {
            name: body.name,
            timezone: body.timezone,
            storefront_url: body.storefront_url.map(Some),
            sender_email: body.sender_email.map(Some),
            support_email: body.support_email.map(Some),
            send_customer_emails: body.send_customer_emails,
            reservation_hold_minutes: body.reservation_hold_minutes,
            return_window_days: if value.get("return_window_days").is_some() {
                Some(body.return_window_days)
            } else {
                None
            },
            lock_version,
        },
    )
    .await
    .map_err(ApiError::from_workflow)?;
    let surcharge = match body.order_surcharge {
        Some(input) => ecom_pricing::set_order_surcharge(&mut tx, input).await,
        None => ecom_pricing::order_surcharge(&tx).await,
    }
    .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(store_json(store, surcharge)))
}

#[utoipa::path(get, path = "/api/v1/admin/markets", responses((status = 200, description = "Markets")), tag = "admin")]
pub async fn markets_index(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ctx = tenant(&req)?;
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let markets = state
        .kernel
        .ports
        .store
        .markets(&tx)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(serde_json::json!({
        "data": markets.into_iter().map(market_json).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
struct MarketPatchBody {
    tax_inclusive: Option<bool>,
    return_window_days: Option<i32>,
}

#[utoipa::path(patch, path = "/api/v1/admin/markets/{id}", responses((status = 200, description = "Market saved")), tag = "admin")]
pub async fn markets_update(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ctx = tenant(&req)?;
    let bytes = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?;
    let body: MarketPatchBody =
        serde_json::from_value(value.clone()).map_err(|_| ApiError::validation())?;
    let mut tx = state
        .db
        .begin(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let market = patch_market(
        &mut tx,
        id,
        body.tax_inclusive,
        if value.get("return_window_days").is_some() {
            Some(body.return_window_days)
        } else {
            None
        },
    )
    .await
    .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(market_json(market)))
}
