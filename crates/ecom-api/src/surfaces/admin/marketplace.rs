use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use ecom_kernel::Tx;
use ecom_kernel::ports::dto::AddressInput;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::inventory::{read, write, write_optional, write_with};
use crate::error::ApiError;
use crate::files::private_download;
use crate::state::AppState;

type Reply = Result<Json<Value>, ApiError>;

#[derive(Deserialize)]
pub struct SellerBody {
    pub name: Option<String>,
    pub slug: Option<String>,
    pub legal_name: Option<String>,
    pub registration_number: Option<String>,
    pub contact_email: Option<String>,
    pub billing_email: Option<String>,
    pub about: Option<String>,
    pub logo_file_id: Option<Uuid>,
    pub square_logo_file_id: Option<Uuid>,
    pub cover_photo_file_id: Option<Uuid>,
    pub tax_remittance: Option<String>,
    pub billing_address: Option<AddressBody>,
    pub returns_address: Option<AddressBody>,
    pub lock_version: Option<i32>,
}

#[derive(Deserialize)]
pub struct AddressBody {
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub company: Option<String>,
    pub address1: Option<String>,
    pub address2: Option<String>,
    pub city: String,
    pub postal_code: Option<String>,
    pub country_code: String,
    pub state_code: Option<String>,
    pub state_name: Option<String>,
    pub phone: Option<String>,
}

#[derive(Deserialize)]
pub struct InviteBody {
    pub email: String,
    pub role_id: Option<Uuid>,
}

#[derive(Deserialize, Default)]
pub struct NoteBody {
    pub note: Option<String>,
    pub reason: Option<String>,
    pub override_requirements: Option<bool>,
    pub review_note: Option<String>,
    pub requirement_id: Option<Uuid>,
}

#[derive(Deserialize)]
pub struct RequirementBody {
    pub kind: Option<String>,
    pub config: Option<Value>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub position: Option<i32>,
    pub active: Option<bool>,
    pub required: Option<bool>,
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

fn input(body: SellerBody) -> ecom_marketplace::SellerInput {
    ecom_marketplace::SellerInput {
        name: body.name,
        slug: body.slug,
        legal_name: body.legal_name,
        registration_number: body.registration_number,
        contact_email: body.contact_email,
        billing_email: body.billing_email,
        about: body.about,
        logo_file_id: body.logo_file_id,
        square_logo_file_id: body.square_logo_file_id,
        cover_photo_file_id: body.cover_photo_file_id,
        tax_remittance: body.tax_remittance,
        billing_address: body.billing_address.map(address),
        returns_address: body.returns_address.map(address),
        lock_version: body.lock_version,
    }
}

async fn commit(tx: Tx) -> Result<(), ApiError> {
    tx.commit().await.map_err(|_| ApiError::internal())
}

fn fail(err: ecom_kernel::ports::dto::WorkflowError) -> ApiError {
    ApiError::from_workflow(err)
}

#[utoipa::path(get, path = "/api/v1/admin/sellers", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn sellers_index(State(state): State<AppState>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    let data = ecom_marketplace::list(&tx).await.map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!({ "data": data })))
}

#[utoipa::path(get, path = "/api/v1/admin/sellers/{id}", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn sellers_show(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let tx = read(&state, req).await?;
    let seller = ecom_marketplace::get(&tx, id, false).await.map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!(seller)))
}

#[utoipa::path(post, path = "/api/v1/admin/sellers", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn sellers_create(
    State(state): State<AppState>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, body): (Tx, SellerBody) = write_with(&state, req).await?;
    let seller = ecom_marketplace::create(&mut tx, &state.kernel.ports, input(body))
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok((StatusCode::CREATED, Json(json!(seller))))
}

#[utoipa::path(patch, path = "/api/v1/admin/sellers/{id}", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn sellers_update(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, body): (Tx, SellerBody) = write_with(&state, req).await?;
    let seller = ecom_marketplace::update(&mut tx, &state.kernel.ports, id, input(body))
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!(seller)))
}

#[utoipa::path(delete, path = "/api/v1/admin/sellers/{id}", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn sellers_destroy(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    ecom_marketplace::delete(&mut tx, &state.kernel.ports, id)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(post, path = "/api/v1/admin/sellers/{id}/invite", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn sellers_invite(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, body): (Tx, InviteBody) = write_with(&state, req).await?;
    let (seller, token, invitation) =
        ecom_marketplace::invite(&mut tx, id, &body.email, body.role_id)
            .await
            .map_err(fail)?;
    let sealed = state
        .settings
        .secrets
        .seal(
            tx.store_id(),
            "invitations",
            "token_ciphertext",
            invitation,
            token.as_bytes(),
        )
        .map_err(|_| ApiError::internal())?;
    ecom_identity::sellers::save_invitation_ciphertext(&mut tx, invitation, sealed)
        .await
        .map_err(ApiError::from_identity)?;
    commit(tx).await?;
    let mut body = json!(seller);
    body["invitation_token"] = json!(token);
    Ok(Json(body))
}

#[utoipa::path(post, path = "/api/v1/admin/sellers/{id}/approve", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn sellers_approve(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, body): (Tx, NoteBody) = write_optional(&state, req).await?;
    match ecom_marketplace::approve(
        &mut tx,
        &state.kernel.ports,
        id,
        body.override_requirements.unwrap_or(false),
    )
    .await
    {
        Ok(seller) => {
            commit(tx).await?;
            Ok(Json(json!(seller)))
        }
        Err(err) if err.code == "requirements_incomplete" => {
            let checklist = ecom_marketplace::evaluate(&tx, &state.kernel.ports, id)
                .await
                .map_err(fail)?;
            let _ = tx.rollback().await;
            let mut api = fail(err);
            api.details
                .insert("requirements".into(), json!(checklist.requirements));
            Err(api)
        }
        Err(err) => Err(fail(err)),
    }
}

#[utoipa::path(post, path = "/api/v1/admin/sellers/{id}/reopen_onboarding", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn sellers_reopen(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, body): (Tx, NoteBody) = write_optional(&state, req).await?;
    let seller = ecom_marketplace::reopen(&mut tx, id, body.note.as_deref())
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!(seller)))
}

#[utoipa::path(post, path = "/api/v1/admin/sellers/{id}/reject", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn sellers_reject(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, body): (Tx, NoteBody) = write_optional(&state, req).await?;
    let seller =
        ecom_marketplace::reject(&mut tx, id, body.reason.as_deref().or(body.note.as_deref()))
            .await
            .map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!(seller)))
}

#[utoipa::path(post, path = "/api/v1/admin/sellers/{id}/suspend", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn sellers_suspend(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, body): (Tx, NoteBody) = write_optional(&state, req).await?;
    let seller =
        ecom_marketplace::suspend(&mut tx, id, body.reason.as_deref().or(body.note.as_deref()))
            .await
            .map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!(seller)))
}

#[utoipa::path(get, path = "/api/v1/admin/sellers/{seller_id}/onboarding", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn sellers_onboarding(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let tx = read(&state, req).await?;
    let data = ecom_marketplace::evaluate(&tx, &state.kernel.ports, id)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!(data)))
}

#[utoipa::path(get, path = "/api/v1/admin/sellers/{seller_id}/requirement_submissions", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn submissions_index(
    State(state): State<AppState>,
    Path(seller): Path<Uuid>,
    req: Request,
) -> Reply {
    let tx = read(&state, req).await?;
    let data = ecom_marketplace::list_submissions(&tx, seller)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!({ "data": data })))
}

#[utoipa::path(get, path = "/api/v1/admin/sellers/{seller_id}/requirement_submissions/{id}", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn submissions_show(
    State(state): State<AppState>,
    Path((seller, id)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Reply {
    let tx = read(&state, req).await?;
    let data = ecom_marketplace::get_submission(&tx, seller, id)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!(data)))
}

#[utoipa::path(post, path = "/api/v1/admin/sellers/{seller_id}/requirement_submissions", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn submissions_waive(
    State(state): State<AppState>,
    Path(seller): Path<Uuid>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, body): (Tx, NoteBody) = write_with(&state, req).await?;
    let requirement = body
        .requirement_id
        .ok_or_else(|| ApiError::validation().with_field("requirement_id", "is required"))?;
    let data = ecom_marketplace::waive_submission(&mut tx, seller, requirement, body.review_note)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok((StatusCode::CREATED, Json(json!(data))))
}

#[utoipa::path(post, path = "/api/v1/admin/sellers/{seller_id}/requirement_submissions/{id}/accept", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn submissions_accept(
    State(state): State<AppState>,
    Path((seller, id)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Reply {
    let (mut tx, body): (Tx, NoteBody) = write_optional(&state, req).await?;
    let data = ecom_marketplace::accept_submission(&mut tx, seller, id, body.review_note)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!(data)))
}

#[utoipa::path(post, path = "/api/v1/admin/sellers/{seller_id}/requirement_submissions/{id}/reject", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn submissions_reject(
    State(state): State<AppState>,
    Path((seller, id)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Reply {
    let (mut tx, body): (Tx, NoteBody) = write_optional(&state, req).await?;
    let data = ecom_marketplace::reject_submission(&mut tx, seller, id, body.review_note)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!(data)))
}

#[utoipa::path(get, path = "/api/v1/admin/sellers/{seller_id}/requirement_submissions/{id}/download", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn submissions_download(
    State(state): State<AppState>,
    Path((seller, id)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Result<Response, ApiError> {
    let tx = read(&state, req).await?;
    let submission = ecom_marketplace::get_submission(&tx, seller, id)
        .await
        .map_err(fail)?;
    let store = tx.store_id();
    commit(tx).await?;
    let file = submission.file_id.ok_or_else(ApiError::not_found)?;
    let link = private_download(&state, store, file);
    let url = link["url"].as_str().unwrap_or("/");
    Ok((
        StatusCode::FOUND,
        [(header::LOCATION, url.to_string())],
        Redirect::temporary(url),
    )
        .into_response())
}

#[utoipa::path(get, path = "/api/v1/admin/sellers/{seller_id}/team", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn team_index(
    State(state): State<AppState>,
    Path(seller): Path<Uuid>,
    req: Request,
) -> Reply {
    let tx = read(&state, req).await?;
    let data = ecom_identity::sellers::list_seller_members(&tx, seller)
        .await
        .map_err(ApiError::from_identity)?;
    commit(tx).await?;
    Ok(Json(json!({ "data": data.iter().map(|m| json!({
        "id": m.user_id,
        "email": m.email,
        "first_name": m.first_name,
        "last_name": m.last_name,
        "role_id": m.role_id,
        "role_name": m.role_name,
    })).collect::<Vec<_>>() })))
}

#[utoipa::path(delete, path = "/api/v1/admin/sellers/{seller_id}/team/{id}", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn team_destroy(
    State(state): State<AppState>,
    Path((seller, id)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    ecom_identity::sellers::remove_seller_member(&mut tx, seller, id)
        .await
        .map_err(ApiError::from_identity)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/api/v1/admin/sellers/{seller_id}/roles", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn roles_index(
    State(state): State<AppState>,
    Path(seller): Path<Uuid>,
    req: Request,
) -> Reply {
    let tx = read(&state, req).await?;
    let data = ecom_identity::sellers::list_seller_roles(&tx, seller)
        .await
        .map_err(ApiError::from_identity)?;
    commit(tx).await?;
    Ok(Json(json!({ "data": data.iter().map(|r| json!({
        "id": r.id, "name": r.name, "is_owner": r.is_owner
    })).collect::<Vec<_>>() })))
}

#[utoipa::path(get, path = "/api/v1/admin/sellers/{seller_id}/invitations", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn invitations_index(
    State(state): State<AppState>,
    Path(seller): Path<Uuid>,
    req: Request,
) -> Reply {
    let tx = read(&state, req).await?;
    let data = ecom_identity::sellers::list_seller_invitations(&tx, seller)
        .await
        .map_err(ApiError::from_identity)?;
    commit(tx).await?;
    Ok(Json(json!({ "data": data.iter().map(|i| json!({
        "id": i.id, "email": i.email, "role_id": i.role_id, "status": i.status, "send_count": i.send_count
    })).collect::<Vec<_>>() })))
}

#[utoipa::path(post, path = "/api/v1/admin/sellers/{seller_id}/invitations/{id}/resend", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn invitations_resend(
    State(state): State<AppState>,
    Path((seller, id)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Reply {
    let mut tx = write(&state, req).await?;
    let invitation = ecom_identity::sellers::resend_seller_invitation(&mut tx, seller, id)
        .await
        .map_err(ApiError::from_identity)?;
    let sealed = state
        .settings
        .secrets
        .seal(
            tx.store_id(),
            "invitations",
            "token_ciphertext",
            invitation.id,
            invitation.token.as_bytes(),
        )
        .map_err(|_| ApiError::internal())?;
    ecom_identity::sellers::save_invitation_ciphertext(&mut tx, invitation.id, sealed)
        .await
        .map_err(ApiError::from_identity)?;
    commit(tx).await?;
    Ok(Json(json!({
        "id": invitation.id,
        "email": invitation.email,
        "role_id": invitation.role_id,
        "token": invitation.token,
    })))
}

#[utoipa::path(get, path = "/api/v1/admin/sellers/{seller_id}/invitations/{id}/acceptance_link", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn invitations_acceptance_link(
    State(state): State<AppState>,
    Path((seller, id)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Reply {
    let tx = read(&state, req).await?;
    let store = tx.store_id();
    let sealed = ecom_identity::sellers::invitation_ciphertext(&tx, seller, id)
        .await
        .map_err(ApiError::from_identity)?;
    commit(tx).await?;
    let token = state
        .settings
        .secrets
        .open(store, "invitations", "token_ciphertext", id, &sealed)
        .map_err(|_| ApiError::internal())?;
    let token = String::from_utf8(token).map_err(|_| ApiError::internal())?;
    let base = state.settings.public_url.trim_end_matches('/');
    let acceptance_url = if base.is_empty() {
        format!("/seller/invitations/accept?token={token}")
    } else {
        format!("{base}/seller/invitations/accept?token={token}")
    };
    Ok(Json(json!({ "acceptance_url": acceptance_url })))
}

#[utoipa::path(delete, path = "/api/v1/admin/sellers/{seller_id}/invitations/{id}", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn invitations_destroy(
    State(state): State<AppState>,
    Path((seller, id)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    ecom_identity::sellers::revoke_seller_invitation(&mut tx, seller, id)
        .await
        .map_err(ApiError::from_identity)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/api/v1/admin/seller_requirements", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn requirements_index(State(state): State<AppState>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    let data = ecom_marketplace::list_requirements(&tx)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!({ "data": data })))
}

#[utoipa::path(get, path = "/api/v1/admin/seller_requirements/{id}", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn requirements_show(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let tx = read(&state, req).await?;
    let data = ecom_marketplace::requirement(&tx, id).await.map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!(data)))
}

#[utoipa::path(get, path = "/api/v1/admin/seller_requirements/types", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn requirements_types(State(state): State<AppState>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    commit(tx).await?;
    Ok(Json(json!({ "data": [
        {"kind":"accept_terms","allow_multiple":false,"accepts_submissions":false,"reviewed_by_operator":false,"requires_file":false},
        {"kind":"complete_profile","allow_multiple":false,"accepts_submissions":false,"reviewed_by_operator":false,"requires_file":false},
        {"kind":"billing_address","allow_multiple":false,"accepts_submissions":false,"reviewed_by_operator":false,"requires_file":false},
        {"kind":"returns_address","allow_multiple":false,"accepts_submissions":false,"reviewed_by_operator":false,"requires_file":false},
        {"kind":"delivery_method","allow_multiple":false,"accepts_submissions":false,"reviewed_by_operator":false,"requires_file":false},
        {"kind":"package_type","allow_multiple":false,"accepts_submissions":false,"reviewed_by_operator":false,"requires_file":false},
        {"kind":"minimum_products","allow_multiple":false,"accepts_submissions":false,"reviewed_by_operator":false,"requires_file":false},
        {"kind":"payout_account","allow_multiple":false,"accepts_submissions":false,"reviewed_by_operator":false,"requires_file":false},
        {"kind":"required_custom_fields","allow_multiple":false,"accepts_submissions":false,"reviewed_by_operator":false,"requires_file":false},
        {"kind":"policy","allow_multiple":true,"accepts_submissions":false,"reviewed_by_operator":false,"requires_file":false},
        {"kind":"attestation","allow_multiple":true,"accepts_submissions":true,"reviewed_by_operator":false,"requires_file":false},
        {"kind":"operator_review","allow_multiple":true,"accepts_submissions":true,"reviewed_by_operator":true,"requires_file":false},
        {"kind":"document","allow_multiple":true,"accepts_submissions":true,"reviewed_by_operator":true,"requires_file":true}
    ]})))
}

#[utoipa::path(post, path = "/api/v1/admin/seller_requirements", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn requirements_create(
    State(state): State<AppState>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, body): (Tx, RequirementBody) = write_with(&state, req).await?;
    let data = ecom_marketplace::create_requirement(
        &mut tx,
        ecom_marketplace::RequirementInput {
            kind: body.kind,
            config: body.config,
            name: body.name,
            description: body.description,
            position: body.position,
            active: body.active,
            required: body.required,
        },
    )
    .await
    .map_err(fail)?;
    commit(tx).await?;
    Ok((StatusCode::CREATED, Json(json!(data))))
}

#[utoipa::path(patch, path = "/api/v1/admin/seller_requirements/{id}", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn requirements_update(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, body): (Tx, RequirementBody) = write_with(&state, req).await?;
    let data = ecom_marketplace::update_requirement(
        &mut tx,
        id,
        ecom_marketplace::RequirementInput {
            kind: body.kind,
            config: body.config,
            name: body.name,
            description: body.description,
            position: body.position,
            active: body.active,
            required: body.required,
        },
    )
    .await
    .map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!(data)))
}

#[utoipa::path(delete, path = "/api/v1/admin/seller_requirements/{id}", responses((status = 200, description = "OK")), tag = "admin")]
pub async fn requirements_destroy(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let mut tx = write(&state, req).await?;
    ecom_marketplace::delete_requirement(&mut tx, id)
        .await
        .map_err(fail)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}
