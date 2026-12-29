use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use ecom_customers::addresses;
use ecom_customers::{Customer, CustomerPatch};
use ecom_identity::customer as identity;
use ecom_kernel::Tx;
use ecom_kernel::ports::dto::NewCustomer;
use serde::Deserialize;
use serde_json::{Value, json};
use utoipa::ToSchema;
use uuid::Uuid;

use super::inventory::{Params, read, write, write_with};
use crate::error::ApiError;
use crate::state::AppState;
use crate::surfaces::store::account::{CustomerAddressBody, address_list, done, nullable};

type Reply = Result<Json<Value>, ApiError>;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CustomerBody {
    /// Required on create.
    pub email: Option<String>,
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

fn body(c: &Customer) -> Json<Value> {
    Json(json!(c))
}

#[utoipa::path(get, path = "/api/v1/admin/customers", params(("filter[search][contains]" = Option<String>, Query), ("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Customers")), tag = "admin")]
pub async fn customers_index(State(state): State<AppState>, req: Request) -> Reply {
    let params = Params::of(&req);
    let paging = params.paging()?;
    let tx = read(&state, req).await?;
    let page = ecom_customers::list(&tx, params.search(), paging.cursor, paging.limit).await;
    let (data, next) = done(tx, page).await?;
    Ok(Json(json!({
        "data": data,
        "meta": { "next_cursor": next.map(|id| id.to_string()), "has_more": next.is_some() },
    })))
}

#[utoipa::path(post, path = "/api/v1/admin/customers", request_body = CustomerBody, responses((status = 201, description = "Customer created")), tag = "admin")]
pub async fn customers_create(State(state): State<AppState>, req: Request) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, input): (Tx, CustomerBody) = write_with(&state, req).await?;
    let email = input.email.ok_or_else(|| ApiError::validation().with_field("email", "is required"))?;
    let new = NewCustomer {
        email,
        first_name: input.first_name.flatten(),
        last_name: input.last_name.flatten(),
        phone: input.phone.flatten(),
    };
    let id = state.kernel.ports.customer.register(&mut tx, new).await.map_err(ApiError::from_workflow)?;
    let created = ecom_customers::show(&tx, id).await;
    Ok((StatusCode::CREATED, body(&done(tx, created).await?)))
}

#[utoipa::path(get, path = "/api/v1/admin/customers/{id}", responses((status = 200, description = "Customer")), tag = "admin")]
pub async fn customers_show(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    let found = ecom_customers::show(&tx, id).await;
    Ok(body(&done(tx, found).await?))
}

#[utoipa::path(patch, path = "/api/v1/admin/customers/{id}", request_body = CustomerBody, responses((status = 200, description = "Customer updated")), tag = "admin")]
pub async fn customers_update(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let (mut tx, input): (Tx, CustomerBody) = write_with(&state, req).await?;
    let patch = CustomerPatch { email: input.email, first_name: input.first_name, last_name: input.last_name, phone: input.phone };
    let (updated, moved) = ecom_customers::update(&mut tx, id, patch).await.map_err(ApiError::from_workflow)?;
    if moved {
        identity::revoke_all(&tx, id, "admin_revoked").await.map_err(ApiError::from_identity)?;
    }
    done(tx, Ok(())).await?;
    Ok(body(&updated))
}

#[utoipa::path(delete, path = "/api/v1/admin/customers/{id}", responses((status = 204, description = "Customer deleted")), tag = "admin")]
pub async fn customers_destroy(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    ecom_customers::delete(&mut tx, &state.kernel.ports, id).await.map_err(ApiError::from_workflow)?;
    identity::erase(&tx, id).await.map_err(ApiError::from_identity)?;
    done(tx, Ok(())).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/api/v1/admin/customers/{id}/addresses", responses((status = 200, description = "Customer addresses")), tag = "admin")]
pub async fn customer_addresses_index(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    let list = addresses::list(&tx, id).await;
    Ok(address_list(done(tx, list).await?))
}

#[utoipa::path(post, path = "/api/v1/admin/customers/{id}/addresses", request_body = CustomerAddressBody, responses((status = 201, description = "Customer address saved")), tag = "admin")]
pub async fn customer_addresses_create(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, input): (Tx, CustomerAddressBody) = write_with(&state, req).await?;
    let created = addresses::create(&mut tx, id, input.into()).await;
    Ok((StatusCode::CREATED, Json(json!(done(tx, created).await?))))
}

#[utoipa::path(get, path = "/api/v1/admin/customers/{id}/addresses/{address_id}", responses((status = 200, description = "Customer address")), tag = "admin")]
pub async fn customer_addresses_show(State(state): State<AppState>, Path((id, address)): Path<(Uuid, Uuid)>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    let found = addresses::get_one(&tx, id, address).await;
    Ok(Json(json!(done(tx, found).await?)))
}

#[utoipa::path(patch, path = "/api/v1/admin/customers/{id}/addresses/{address_id}", request_body = CustomerAddressBody, responses((status = 200, description = "Customer address updated")), tag = "admin")]
pub async fn customer_addresses_update(State(state): State<AppState>, Path((id, address)): Path<(Uuid, Uuid)>, req: Request) -> Reply {
    let (mut tx, input): (Tx, CustomerAddressBody) = write_with(&state, req).await?;
    let updated = addresses::update(&mut tx, id, address, input.into()).await;
    Ok(Json(json!(done(tx, updated).await?)))
}

#[utoipa::path(delete, path = "/api/v1/admin/customers/{id}/addresses/{address_id}", responses((status = 204, description = "Customer address deleted")), tag = "admin")]
pub async fn customer_addresses_destroy(State(state): State<AppState>, Path((id, address)): Path<(Uuid, Uuid)>, req: Request) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    let deleted = addresses::delete(&mut tx, id, address).await;
    done(tx, deleted).await?;
    Ok(StatusCode::NO_CONTENT)
}
