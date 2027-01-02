use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use ecom_kernel::ports::dto::AddressInput;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::error::ApiError;
use crate::files::private_download;
use crate::middleware::RequestAuth;
use crate::state::AppState;
use crate::surfaces::admin::marketplace::AddressBody;

#[derive(Deserialize)]
pub struct ProfileBody {
    pub name: Option<String>,
    pub legal_name: Option<String>,
    pub registration_number: Option<String>,
    pub contact_email: Option<String>,
    pub billing_email: Option<String>,
    pub about: Option<String>,
    pub logo_file_id: Option<Uuid>,
    pub square_logo_file_id: Option<Uuid>,
    pub cover_photo_file_id: Option<Uuid>,
    pub billing_address: Option<AddressBody>,
    pub returns_address: Option<AddressBody>,
    pub accept_terms: Option<bool>,
    pub lock_version: Option<i32>,
}

#[derive(Deserialize)]
pub struct SubmissionBody {
    pub note: Option<String>,
    pub reference: Option<String>,
    pub file_id: Option<Uuid>,
}

fn seller_id(req: &Request) -> Result<Uuid, ApiError> {
    req.extensions()
        .get::<RequestAuth>()
        .and_then(|auth| auth.seller_id)
        .ok_or_else(ApiError::seller_required)
}

fn tenant(req: &Request) -> Result<ecom_kernel::TenantContext, ApiError> {
    let auth = req
        .extensions()
        .get::<RequestAuth>()
        .ok_or_else(ApiError::internal)?;
    let store = auth.store_id.ok_or_else(ApiError::store_required)?;
    let actor = auth
        .user_id
        .map(|id| format!("user:{id}"))
        .unwrap_or_else(|| "seller".into());
    Ok(ecom_kernel::TenantContext::new(store, actor))
}

fn address(body: AddressBody) -> AddressInput {
    AddressInput {
        label: None,
        first_name: body.first_name,
        last_name: body.last_name,
        company: body.company,
        address1: body.address1,
        address2: body.address2,
        city: body.city,
        postal_code: body.postal_code,
        country_code: body.country_code,
        state_code: body.state_code,
        state_name: body.state_name,
        phone: body.phone,
        is_default_billing: None,
        is_default_shipping: None,
    }
}

#[utoipa::path(get, path = "/api/v1/seller/profile", responses((status = 200, description = "OK")), tag = "seller")]
pub async fn profile_show(
    State(state): State<AppState>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let seller = seller_id(&req)?;
    let ctx = tenant(&req)?;
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let data = ecom_marketplace::get(&tx, seller, false)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(json!(data)))
}

#[utoipa::path(patch, path = "/api/v1/seller/profile", responses((status = 200, description = "OK")), tag = "seller")]
pub async fn profile_update(
    State(state): State<AppState>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let seller = seller_id(&req)?;
    let ctx = tenant(&req)?;
    let bytes = axum::body::to_bytes(req.into_body(), 512 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let body: ProfileBody = serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?;
    let mut tx = state
        .db
        .begin(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let data = ecom_marketplace::update_profile(
        &mut tx,
        &state.kernel.ports,
        seller,
        ecom_marketplace::ProfileUpdate {
            name: body.name,
            legal_name: body.legal_name,
            registration_number: body.registration_number,
            contact_email: body.contact_email,
            billing_email: body.billing_email,
            about: body.about,
            logo_file_id: body.logo_file_id,
            square_logo_file_id: body.square_logo_file_id,
            cover_photo_file_id: body.cover_photo_file_id,
            billing_address: body.billing_address.map(address),
            returns_address: body.returns_address.map(address),
            accept_terms: body.accept_terms,
            lock_version: body.lock_version,
        },
    )
    .await
    .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(json!(data)))
}

#[utoipa::path(get, path = "/api/v1/seller/onboarding", responses((status = 200, description = "OK")), tag = "seller")]
pub async fn onboarding_show(
    State(state): State<AppState>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let seller = seller_id(&req)?;
    let ctx = tenant(&req)?;
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let data = ecom_marketplace::evaluate(&tx, &state.kernel.ports, seller)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(json!(data)))
}

#[utoipa::path(post, path = "/api/v1/seller/onboarding/submit_for_review", responses((status = 200, description = "OK")), tag = "seller")]
pub async fn onboarding_submit(
    State(state): State<AppState>,
    req: Request,
) -> Result<Json<Value>, ApiError> {
    let seller = seller_id(&req)?;
    let ctx = tenant(&req)?;
    drop(req);
    let mut tx = state
        .db
        .begin(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    match ecom_marketplace::submit_for_review(&mut tx, &state.kernel.ports, seller).await {
        Ok(data) => {
            tx.commit().await.map_err(|_| ApiError::internal())?;
            Ok(Json(json!(data)))
        }
        Err(err) if err.code == "requirements_incomplete" => {
            let checklist = ecom_marketplace::evaluate(&tx, &state.kernel.ports, seller)
                .await
                .map_err(ApiError::from_workflow)?;
            let _ = tx.rollback().await;
            let mut api = ApiError::from_workflow(err);
            api.details
                .insert("requirements".into(), json!(checklist.requirements));
            Err(api)
        }
        Err(err) => Err(ApiError::from_workflow(err)),
    }
}

#[utoipa::path(post, path = "/api/v1/seller/requirements/{requirement_id}/submissions", responses((status = 200, description = "OK")), tag = "seller")]
pub async fn submission_create(
    State(state): State<AppState>,
    Path(requirement): Path<Uuid>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let seller = seller_id(&req)?;
    let ctx = tenant(&req)?;
    let bytes = axum::body::to_bytes(req.into_body(), 512 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let body: SubmissionBody = if bytes.is_empty() {
        SubmissionBody {
            note: None,
            reference: None,
            file_id: None,
        }
    } else {
        serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?
    };
    let mut tx = state
        .db
        .begin(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let data = ecom_marketplace::create_submission(
        &mut tx,
        &state.kernel.ports,
        seller,
        ecom_marketplace::SubmissionInput {
            requirement_id: requirement,
            note: body.note,
            reference: body.reference,
            file_id: body.file_id,
            review_note: None,
        },
    )
    .await
    .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok((StatusCode::CREATED, Json(json!(data))))
}

#[utoipa::path(get, path = "/api/v1/seller/requirement_submissions/{id}/download", responses((status = 200, description = "OK")), tag = "seller")]
pub async fn submission_download(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<Response, ApiError> {
    let seller = seller_id(&req)?;
    let ctx = tenant(&req)?;
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let submission = ecom_marketplace::get_submission(&tx, seller, id)
        .await
        .map_err(ApiError::from_workflow)?;
    let store = tx.store_id();
    tx.commit().await.map_err(|_| ApiError::internal())?;
    let file = submission.file_id.ok_or_else(ApiError::not_found)?;
    let link = private_download(&state, store, file);
    let url = link["url"].as_str().unwrap_or("/").to_string();
    Ok((
        StatusCode::FOUND,
        [(header::LOCATION, url.clone())],
        Redirect::temporary(&url),
    )
        .into_response())
}
