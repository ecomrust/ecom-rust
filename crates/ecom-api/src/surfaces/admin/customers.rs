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

fn body(c: &Customer, held: &std::collections::HashSet<Uuid>) -> Value {
    let mut out = json!(c);
    out["can_be_deleted"] = json!(!held.contains(&c.id));
    out
}

async fn one(state: &AppState, tx: Tx, c: Customer) -> Reply {
    let held = ecom_customers::undeletable(&tx, &state.kernel.ports, &[c.id]).await;
    Ok(Json(body(&c, &done(tx, held).await?)))
}

#[utoipa::path(get, path = "/api/v1/admin/customers", params(("filter[search][contains]" = Option<String>, Query), ("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Customers")), tag = "admin")]
pub async fn customers_index(State(state): State<AppState>, req: Request) -> Reply {
    let params = Params::of(&req);
    let paging = params.paging()?;
    let tx = read(&state, req).await?;
    let group = params.id("filter[customer_group_id][eq]")?;
    let (data, next) = ecom_customers::list(&tx, params.search(), paging.cursor, paging.limit, group)
        .await
        .map_err(ApiError::from_workflow)?;
    let ids: Vec<Uuid> = data.iter().map(|c| c.id).collect();
    let held = ecom_customers::undeletable(&tx, &state.kernel.ports, &ids).await;
    let held = done(tx, held).await?;
    Ok(Json(json!({
        "data": data.iter().map(|c| body(c, &held)).collect::<Vec<_>>(),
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
    let created = ecom_customers::show(&tx, id).await.map_err(ApiError::from_workflow)?;
    Ok((StatusCode::CREATED, one(&state, tx, created).await?))
}

#[utoipa::path(get, path = "/api/v1/admin/customers/{id}", responses((status = 200, description = "Customer")), tag = "admin")]
pub async fn customers_show(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    let found = ecom_customers::show(&tx, id).await.map_err(ApiError::from_workflow)?;
    one(&state, tx, found).await
}

#[utoipa::path(patch, path = "/api/v1/admin/customers/{id}", request_body = CustomerBody, responses((status = 200, description = "Customer updated")), tag = "admin")]
pub async fn customers_update(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let (mut tx, input): (Tx, CustomerBody) = write_with(&state, req).await?;
    let patch = CustomerPatch { email: input.email, first_name: input.first_name, last_name: input.last_name, phone: input.phone };
    let (updated, moved) = ecom_customers::update(&mut tx, id, patch).await.map_err(ApiError::from_workflow)?;
    if moved {
        identity::revoke_all(&tx, id, "admin_revoked").await.map_err(ApiError::from_identity)?;
    }
    one(&state, tx, updated).await
}

#[utoipa::path(delete, path = "/api/v1/admin/customers/{id}", responses((status = 204, description = "Customer deleted")), tag = "admin")]
pub async fn customers_destroy(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Result<StatusCode, ApiError> {
    let ctx = super::admin_tenant(&req)?;
    let claim = req.extensions().get::<crate::idempotency::IdempotencyClaim>().map(|c| c.id);
    drop(req);
    let mut attempts = 0;
    loop {
        attempts += 1;
        let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
        if let Some(claim) = claim {
            crate::idempotency::mark_committed(&tx, claim).await?;
        }
        match ecom_customers::delete(&mut tx, &state.kernel.ports, id).await {
            Err(err) if err.code == "conflict" && attempts < 3 => {
                tx.rollback().await.map_err(|_| ApiError::internal())?;
                continue;
            }
            result => result.map_err(ApiError::from_workflow)?,
        }
        identity::erase(&tx, id).await.map_err(ApiError::from_identity)?;
        done(tx, Ok(())).await?;
        return Ok(StatusCode::NO_CONTENT);
    }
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

#[utoipa::path(get, path = "/api/v1/admin/customers/{id}/store_credits", params(("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Customer store credits")), tag = "admin")]
pub async fn customer_store_credits_index(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let paging = Params::of(&req).paging()?;
    let tx = read(&state, req).await?;
    ecom_customers::show(&tx, id).await.map_err(ApiError::from_workflow)?;
    let page = ecom_pricing::list_store_credits(&tx, Some(id), super::loyalty::paging(paging.cursor, paging.limit))
        .await
        .map_err(ApiError::from_workflow)?;
    super::loyalty::credits(tx, page).await
}
