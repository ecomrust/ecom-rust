use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use ecom_customers::addresses::{self, Address, AddressInput};
use ecom_customers::{Customer, CustomerPatch};
use ecom_kernel::ports::dto::WorkflowError;
use ecom_kernel::{TenantContext, Tx};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use utoipa::ToSchema;
use uuid::Uuid;

use super::{actor, cart_context};
use crate::error::ApiError;
use crate::idempotency;
use crate::query::{query_pairs, query_value};
use crate::state::AppState;

type Reply = Result<Json<Value>, ApiError>;

pub(crate) fn nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CustomerProfileBody {
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub first_name: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub last_name: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub phone: Option<Option<String>>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CustomerAddressBody {
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub label: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub first_name: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub last_name: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub company: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub address1: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub address2: Option<Option<String>>,
    pub city: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub postal_code: Option<Option<String>>,
    pub country_code: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub state_code: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub state_name: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub phone: Option<Option<String>>,
    pub is_default_billing: Option<bool>,
    pub is_default_shipping: Option<bool>,
}

impl From<CustomerAddressBody> for AddressInput {
    fn from(b: CustomerAddressBody) -> Self {
        Self {
            label: b.label,
            first_name: b.first_name,
            last_name: b.last_name,
            company: b.company,
            address1: b.address1,
            address2: b.address2,
            city: b.city,
            postal_code: b.postal_code,
            country_code: b.country_code,
            state_code: b.state_code,
            state_name: b.state_name,
            phone: b.phone,
            is_default_billing: b.is_default_billing,
            is_default_shipping: b.is_default_shipping,
        }
    }
}

fn profile(c: &Customer) -> Value {
    json!({
        "id": c.id,
        "email": c.email,
        "first_name": c.first_name,
        "last_name": c.last_name,
        "full_name": c.full_name,
        "phone": c.phone,
        "default_billing_address_id": c.default_billing_address_id,
        "default_shipping_address_id": c.default_shipping_address_id,
    })
}

pub(crate) fn address_list(list: Vec<Address>) -> Json<Value> {
    Json(crate::purchase::list(list.iter().map(|a| json!(a)).collect()))
}

pub(crate) async fn done<T>(tx: Tx, result: Result<T, WorkflowError>) -> Result<T, ApiError> {
    let value = result.map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(value)
}

pub(crate) fn id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| ApiError::not_found())
}

fn caller(req: &Request) -> Result<(TenantContext, Uuid, Option<Uuid>), ApiError> {
    let (auth, _, claim) = cart_context(req)?;
    let store = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let customer = auth.customer_id.ok_or_else(ApiError::authentication_required)?;
    Ok((TenantContext::new(store, actor(&auth)), customer, claim.map(|c| c.id)))
}

async fn read(state: &AppState, req: Request) -> Result<(Tx, Uuid), ApiError> {
    let (ctx, customer, _) = caller(&req)?;
    drop(req);
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    Ok((tx, customer))
}

async fn begin(state: &AppState, ctx: &TenantContext, claim: Option<Uuid>) -> Result<Tx, ApiError> {
    let tx = state.db.begin(ctx).await.map_err(|_| ApiError::internal())?;
    if let Some(claim) = claim {
        idempotency::mark_committed(&tx, claim).await?;
    }
    Ok(tx)
}

async fn write<T: DeserializeOwned>(state: &AppState, req: Request) -> Result<(Tx, Uuid, T), ApiError> {
    let (ctx, customer, claim) = caller(&req)?;
    let bytes = axum::body::to_bytes(req.into_body(), 64 * 1024).await.map_err(|_| ApiError::validation())?;
    let body = serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?;
    Ok((begin(state, &ctx, claim).await?, customer, body))
}

#[utoipa::path(get, path = "/api/v1/store/customers/me", responses((status = 200, description = "Signed-in customer")), tag = "store")]
pub async fn customer_me_show(State(state): State<AppState>, req: Request) -> Reply {
    let (tx, customer) = read(&state, req).await?;
    let found = ecom_customers::show(&tx, customer).await;
    Ok(Json(profile(&done(tx, found).await?)))
}

#[utoipa::path(patch, path = "/api/v1/store/customers/me", request_body = CustomerProfileBody, responses((status = 200, description = "Customer updated")), tag = "store")]
pub async fn customer_me_update(State(state): State<AppState>, req: Request) -> Reply {
    let (mut tx, customer, body): (Tx, Uuid, CustomerProfileBody) = write(&state, req).await?;
    let patch = CustomerPatch { email: None, first_name: body.first_name, last_name: body.last_name, phone: body.phone };
    let updated = ecom_customers::update(&mut tx, customer, patch).await;
    Ok(Json(profile(&done(tx, updated).await?.0)))
}

#[utoipa::path(get, path = "/api/v1/store/customers/me/addresses", responses((status = 200, description = "Saved addresses")), tag = "store")]
pub async fn customer_me_addresses_index(State(state): State<AppState>, req: Request) -> Reply {
    let (tx, customer) = read(&state, req).await?;
    let list = addresses::list(&tx, customer).await;
    Ok(address_list(done(tx, list).await?))
}

#[utoipa::path(post, path = "/api/v1/store/customers/me/addresses", request_body = CustomerAddressBody, responses((status = 201, description = "Address saved")), tag = "store")]
pub async fn customer_me_addresses_create(State(state): State<AppState>, req: Request) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, customer, body): (Tx, Uuid, CustomerAddressBody) = write(&state, req).await?;
    let created = addresses::create(&mut tx, customer, body.into()).await;
    Ok((StatusCode::CREATED, Json(json!(done(tx, created).await?))))
}

#[utoipa::path(get, path = "/api/v1/store/customers/me/addresses/{id}", responses((status = 200, description = "Saved address")), tag = "store")]
pub async fn customer_me_addresses_show(State(state): State<AppState>, Path(raw): Path<String>, req: Request) -> Reply {
    let address = id(&raw)?;
    let (tx, customer) = read(&state, req).await?;
    let found = addresses::get_one(&tx, customer, address).await;
    Ok(Json(json!(done(tx, found).await?)))
}

#[utoipa::path(patch, path = "/api/v1/store/customers/me/addresses/{id}", request_body = CustomerAddressBody, responses((status = 200, description = "Address updated")), tag = "store")]
pub async fn customer_me_addresses_update(State(state): State<AppState>, Path(raw): Path<String>, req: Request) -> Reply {
    let address = id(&raw)?;
    let (mut tx, customer, body): (Tx, Uuid, CustomerAddressBody) = write(&state, req).await?;
    let updated = addresses::update(&mut tx, customer, address, body.into()).await;
    Ok(Json(json!(done(tx, updated).await?)))
}

#[utoipa::path(delete, path = "/api/v1/store/customers/me/addresses/{id}", responses((status = 204, description = "Address deleted")), tag = "store")]
pub async fn customer_me_addresses_destroy(State(state): State<AppState>, Path(raw): Path<String>, req: Request) -> Result<StatusCode, ApiError> {
    let address = id(&raw)?;
    let (ctx, customer, claim) = caller(&req)?;
    drop(req);
    let mut tx = begin(&state, &ctx, claim).await?;
    let deleted = addresses::delete(&mut tx, customer, address).await;
    done(tx, deleted).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// An order summary with its amounts at the currency's decimals.
fn summary(order: &ecom_orders::OrderBody) -> Result<Value, ApiError> {
    let mut body = crate::purchase::order_json(order);
    let currency = ecom_types::CurrencyCode::parse(&order.currency).map_err(|_| ApiError::internal())?;
    for key in ["item_total", "delivery_total", "discount_total", "additional_tax_total", "total"] {
        let mut value = ecom_types::parse_canonical_amount(body[key].as_str().unwrap_or_default()).map_err(|_| ApiError::internal())?;
        value.rescale(currency.exponent());
        body[key] = json!(value.to_string());
    }
    Ok(body)
}

#[utoipa::path(get, path = "/api/v1/store/customers/me/orders", params(("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "The customer's orders")), tag = "store")]
pub async fn customer_me_orders_index(State(state): State<AppState>, req: Request) -> Reply {
    let pairs = query_pairs(&req);
    let param = |key| query_value(&pairs, key).map(str::trim).filter(|v| !v.is_empty());
    let cursor = param("cursor")
        .map(|raw| Uuid::parse_str(raw).map_err(|_| ApiError::validation().with_field("cursor", "is not an id")))
        .transpose()?;
    let limit = match param("limit") {
        Some(raw) => raw
            .parse::<i32>()
            .ok()
            .filter(|n| (1..=100).contains(n))
            .ok_or_else(|| ApiError::validation().with_field("limit", "must be 1 to 100"))?,
        None => 20,
    };
    let (_, locale, _) = cart_context(&req)?;
    let (tx, customer) = read(&state, req).await?;
    let page = ecom_orders::customer_orders(&tx, customer, locale.channel_id, cursor, limit).await;
    let (orders, next) = done(tx, page).await?;
    Ok(Json(json!({
        "data": orders.iter().map(summary).collect::<Result<Vec<_>, _>>()?,
        "meta": { "next_cursor": next.map(|id| id.to_string()), "has_more": next.is_some() },
    })))
}

#[utoipa::path(get, path = "/api/v1/store/customers/me/orders/{id}", responses((status = 200, description = "The customer's order")), tag = "store")]
pub async fn customer_me_orders_show(State(state): State<AppState>, Path(raw): Path<String>, req: Request) -> Reply {
    let order = id(&raw)?;
    let (_, locale, _) = cart_context(&req)?;
    let (tx, customer) = read(&state, req).await?;
    ecom_orders::authorize_shopper(&tx, order, None, Some(customer)).await.map_err(ApiError::from_workflow)?;
    let found = ecom_orders::load_order(&tx, order).await.map_err(ApiError::from_workflow)?;
    if found.channel_id != locale.channel_id {
        return Err(ApiError::not_found());
    }
    crate::purchase::store_order_detail(&state, tx, &found).await.map(Json)
}

fn balance_paging(req: &Request) -> Result<ecom_pricing::Paging, ApiError> {
    let pairs = query_pairs(req);
    let param = |key| query_value(&pairs, key).map(str::trim).filter(|v| !v.is_empty());
    let cursor = param("cursor")
        .map(|raw| Uuid::parse_str(raw).map_err(|_| ApiError::validation().with_field("cursor", "is not an id")))
        .transpose()?;
    let limit = match param("limit") {
        Some(raw) => raw
            .parse::<i32>()
            .ok()
            .filter(|n| (1..=100).contains(n))
            .ok_or_else(|| ApiError::validation().with_field("limit", "must be 1 to 100"))?,
        None => 20,
    };
    Ok(ecom_pricing::Paging { cursor, limit })
}

#[utoipa::path(get, path = "/api/v1/store/customers/me/gift_cards", params(("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "The customer's gift cards")), tag = "store")]
pub async fn customer_me_gift_cards_index(State(state): State<AppState>, req: Request) -> Reply {
    let paging = balance_paging(&req)?;
    let (tx, customer) = read(&state, req).await?;
    let page = ecom_pricing::list_gift_cards(&tx, "", Some(customer), paging).await;
    let page = done(tx, page).await?;
    let data = page
        .data
        .iter()
        .map(|g| {
            json!({
                "id": g.id, "code": g.code, "status": g.display_status, "currency": g.currency, "amount": g.amount,
                "amount_used": g.amount_used, "amount_remaining": g.amount_remaining, "expires_at": g.expires_at, "expired": g.expired,
            })
        })
        .collect();
    Ok(crate::surfaces::admin::loyalty::list(data, page.next_cursor))
}

#[utoipa::path(get, path = "/api/v1/store/customers/me/store_credits", params(("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "The customer's store credit")), tag = "store")]
pub async fn customer_me_store_credits_index(State(state): State<AppState>, req: Request) -> Reply {
    let paging = balance_paging(&req)?;
    let (tx, customer) = read(&state, req).await?;
    let page = ecom_pricing::list_store_credits(&tx, Some(customer), paging).await;
    let page = done(tx, page).await?;
    let data = page
        .data
        .iter()
        .map(|c| json!({ "id": c.id, "currency": c.currency, "amount": c.amount, "amount_used": c.amount_used, "amount_remaining": c.amount_remaining, "created_at": c.created_at }))
        .collect();
    Ok(crate::surfaces::admin::loyalty::list(data, page.next_cursor))
}
