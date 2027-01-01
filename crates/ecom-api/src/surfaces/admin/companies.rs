use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use ecom_kernel::Tx;
use serde::Deserialize;
use serde_json::{Value, json};
use utoipa::ToSchema;
use uuid::Uuid;

use super::inventory::{read, write_with};
use crate::error::ApiError;
use crate::state::AppState;

type Reply = Result<Json<Value>, ApiError>;

#[derive(Deserialize, ToSchema)]
pub struct CompanyBody {
    pub name: Option<String>,
    pub kind: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    pub parent_id: Option<Option<Uuid>>,
    pub po_number_required: Option<bool>,
}

fn nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Deserialize, ToSchema)]
pub struct MemberBody {
    #[schema(value_type = Option<String>)]
    pub customer_id: Option<Uuid>,
    pub email: Option<String>,
    pub role: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct RoleBody {
    pub role: String,
}

#[derive(Deserialize, ToSchema)]
pub struct TaxIdentifierBody {
    pub kind: String,
    pub value: String,
}

#[derive(Deserialize, ToSchema)]
pub struct ReasonBody {
    pub name: String,
    pub code: String,
}

#[derive(Deserialize, ToSchema)]
pub struct CertificateBody {
    #[schema(value_type = String)]
    pub tax_exemption_reason_id: Uuid,
    pub certificate_number: String,
}

async fn commit(tx: Tx) -> Result<(), ApiError> {
    tx.commit().await.map_err(|_| ApiError::internal())
}

fn created(value: impl serde::Serialize) -> Result<(StatusCode, Json<Value>), ApiError> {
    Ok((StatusCode::CREATED, Json(json!(value))))
}

#[utoipa::path(get, path = "/api/v1/admin/companies", responses((status = 200, description = "Companies")), tag = "admin")]
pub async fn companies_index(State(state): State<AppState>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    let data = ecom_customers::companies::list(&tx)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!({ "data": data })))
}

#[utoipa::path(post, path = "/api/v1/admin/companies", request_body = CompanyBody, responses((status = 201, description = "Company created")), tag = "admin")]
pub async fn companies_create(
    State(state): State<AppState>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, input): (Tx, CompanyBody) = write_with(&state, req).await?;
    let name = input
        .name
        .ok_or_else(|| ApiError::validation().with_field("name", "is required"))?;
    let company = ecom_customers::companies::create(
        &mut tx,
        &name,
        input.kind.as_deref(),
        input.parent_id.flatten(),
        input.po_number_required.unwrap_or(false),
    )
    .await
    .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    created(company)
}

#[utoipa::path(get, path = "/api/v1/admin/companies/{id}", responses((status = 200, description = "Company")), tag = "admin")]
pub async fn companies_show(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    let company = ecom_customers::companies::show(&tx, id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!(company)))
}

#[utoipa::path(patch, path = "/api/v1/admin/companies/{id}", request_body = CompanyBody, responses((status = 200, description = "Company updated")), tag = "admin")]
pub async fn companies_update(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let (mut tx, input): (Tx, CompanyBody) = write_with(&state, req).await?;
    let company = ecom_customers::companies::update(
        &mut tx,
        id,
        input.name.as_deref(),
        input.kind.as_deref(),
        input.parent_id,
        input.po_number_required,
    )
    .await
    .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!(company)))
}

#[utoipa::path(delete, path = "/api/v1/admin/companies/{id}", responses((status = 204, description = "Company deleted")), tag = "admin")]
pub async fn companies_destroy(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let mut tx = super::inventory::write(&state, req).await?;
    ecom_customers::companies::delete(&mut tx, &state.kernel.ports, id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/api/v1/admin/companies/{id}/members", responses((status = 200, description = "Company members")), tag = "admin")]
pub async fn members_index(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    let data = ecom_customers::companies::list_members(&tx, id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!({ "data": data })))
}

#[utoipa::path(post, path = "/api/v1/admin/companies/{id}/members", request_body = MemberBody, responses((status = 201, description = "Member or invitation")), tag = "admin")]
pub async fn members_create(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, input): (Tx, MemberBody) = write_with(&state, req).await?;
    let outcome = ecom_customers::companies::add_member(
        &mut tx,
        id,
        input.customer_id,
        input.email.as_deref(),
        input.role.as_deref(),
    )
    .await
    .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    match outcome {
        Ok(member) => created(json!({ "member": member })),
        Err(invitation) => created(json!({ "invitation": invitation })),
    }
}

#[utoipa::path(patch, path = "/api/v1/admin/companies/{id}/members/{member_id}", request_body = RoleBody, responses((status = 200, description = "Member role changed")), tag = "admin")]
pub async fn members_update(
    State(state): State<AppState>,
    Path((id, member_id)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Reply {
    let (mut tx, input): (Tx, RoleBody) = write_with(&state, req).await?;
    let member = ecom_customers::companies::change_member_role(&mut tx, id, member_id, &input.role)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!(member)))
}

#[utoipa::path(delete, path = "/api/v1/admin/companies/{id}/members/{member_id}", responses((status = 204, description = "Member removed")), tag = "admin")]
pub async fn members_destroy(
    State(state): State<AppState>,
    Path((id, member_id)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let mut tx = super::inventory::write(&state, req).await?;
    ecom_customers::companies::remove_member(&mut tx, id, member_id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/api/v1/admin/companies/{id}/invitations", responses((status = 200, description = "Company invitations")), tag = "admin")]
pub async fn invitations_index(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let tx = read(&state, req).await?;
    let data = ecom_customers::companies::list_invitations(&tx, id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!({ "data": data })))
}

#[utoipa::path(post, path = "/api/v1/admin/companies/{id}/invitations/{invitation_id}/resend", responses((status = 200, description = "Invitation resent")), tag = "admin")]
pub async fn invitations_resend(
    State(state): State<AppState>,
    Path((id, invitation_id)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Reply {
    let mut tx = super::inventory::write(&state, req).await?;
    let invitation = ecom_customers::companies::resend_invitation(&mut tx, id, invitation_id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!(invitation)))
}

#[utoipa::path(delete, path = "/api/v1/admin/companies/{id}/invitations/{invitation_id}", responses((status = 204, description = "Invitation revoked")), tag = "admin")]
pub async fn invitations_destroy(
    State(state): State<AppState>,
    Path((id, invitation_id)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let mut tx = super::inventory::write(&state, req).await?;
    ecom_customers::companies::revoke_invitation(&mut tx, id, invitation_id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/api/v1/admin/companies/{id}/tax_identifiers", responses((status = 200, description = "Company tax identifiers")), tag = "admin")]
pub async fn tax_identifiers_index(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let tx = read(&state, req).await?;
    let data = ecom_pricing::list_tax_identifiers(&tx, id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!({ "data": data })))
}

#[utoipa::path(post, path = "/api/v1/admin/companies/{id}/tax_identifiers", request_body = TaxIdentifierBody, responses((status = 201, description = "Tax identifier saved")), tag = "admin")]
pub async fn tax_identifiers_create(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, input): (Tx, TaxIdentifierBody) = write_with(&state, req).await?;
    let row = ecom_pricing::upsert_tax_identifier(&mut tx, id, &input.kind, &input.value)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    created(row)
}

#[utoipa::path(delete, path = "/api/v1/admin/companies/{id}/tax_identifiers/{identifier_id}", responses((status = 204, description = "Tax identifier deleted")), tag = "admin")]
pub async fn tax_identifiers_destroy(
    State(state): State<AppState>,
    Path((id, identifier_id)): Path<(Uuid, Uuid)>,
    req: Request,
) -> Result<StatusCode, ApiError> {
    let mut tx = super::inventory::write(&state, req).await?;
    ecom_pricing::delete_tax_identifier(&mut tx, id, identifier_id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/api/v1/admin/tax_exemption_reasons", responses((status = 200, description = "Exemption reasons")), tag = "admin")]
pub async fn reasons_index(State(state): State<AppState>, req: Request) -> Reply {
    let tx = read(&state, req).await?;
    let data = ecom_pricing::list_reasons(&tx)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!({ "data": data })))
}

#[utoipa::path(post, path = "/api/v1/admin/tax_exemption_reasons", request_body = ReasonBody, responses((status = 201, description = "Exemption reason created")), tag = "admin")]
pub async fn reasons_create(
    State(state): State<AppState>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, input): (Tx, ReasonBody) = write_with(&state, req).await?;
    let row = ecom_pricing::create_reason(&mut tx, &input.name, &input.code)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    created(row)
}

#[utoipa::path(get, path = "/api/v1/admin/companies/{id}/tax_exemption_certificates", responses((status = 200, description = "Exemption certificates")), tag = "admin")]
pub async fn certificates_index(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Reply {
    let tx = read(&state, req).await?;
    let data = ecom_pricing::list_certificates(&tx, id)
        .await
        .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    Ok(Json(json!({ "data": data })))
}

#[utoipa::path(post, path = "/api/v1/admin/companies/{id}/tax_exemption_certificates", request_body = CertificateBody, responses((status = 201, description = "Certificate created")), tag = "admin")]
pub async fn certificates_create(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    req: Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (mut tx, input): (Tx, CertificateBody) = write_with(&state, req).await?;
    let row = ecom_pricing::create_certificate(
        &mut tx,
        id,
        input.tax_exemption_reason_id,
        &input.certificate_number,
    )
    .await
    .map_err(ApiError::from_workflow)?;
    commit(tx).await?;
    created(row)
}
