use ecom_kernel::Tx;
use ecom_kernel::ports::Ports;
use ecom_kernel::ports::dto::{AddressInput, AddressOwner, WorkflowError};
use serde::Serialize;
use serde_json::json;
use uuid::Uuid;

use crate::onboarding::{blocking, evaluate};
use crate::requirements::ensure_defaults;
use crate::sql::{self, Res, args, exec, one};

#[derive(Clone, Debug, Serialize)]
pub struct Seller {
    pub id: Uuid,
    pub name: String,
    pub slug: String,
    pub status: String,
    pub status_note: Option<String>,
    pub legal_name: Option<String>,
    pub registration_number: Option<String>,
    pub contact_email: Option<String>,
    pub billing_email: Option<String>,
    pub about: Option<String>,
    pub billing_address_id: Option<Uuid>,
    pub logo_file_id: Option<Uuid>,
    pub square_logo_file_id: Option<Uuid>,
    pub cover_photo_file_id: Option<Uuid>,
    pub terms_accepted_at: Option<String>,
    pub holiday_mode_until: Option<String>,
    pub tax_remittance: String,
    pub lock_version: i32,
}

#[derive(Clone, Debug, Default)]
pub struct SellerInput {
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
    pub billing_address: Option<AddressInput>,
    pub returns_address: Option<AddressInput>,
    pub lock_version: Option<i32>,
}

#[derive(Clone, Debug, Default)]
pub struct ProfileUpdate {
    pub name: Option<String>,
    pub legal_name: Option<String>,
    pub registration_number: Option<String>,
    pub contact_email: Option<String>,
    pub billing_email: Option<String>,
    pub about: Option<String>,
    pub logo_file_id: Option<Uuid>,
    pub square_logo_file_id: Option<Uuid>,
    pub cover_photo_file_id: Option<Uuid>,
    pub billing_address: Option<AddressInput>,
    pub returns_address: Option<AddressInput>,
    pub accept_terms: Option<bool>,
    pub lock_version: Option<i32>,
}

fn missing() -> WorkflowError {
    WorkflowError::new("not_found", "seller was not found")
}

fn slugify(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "seller".into()
    } else {
        trimmed.chars().take(255).collect()
    }
}

fn text(field: &'static str, raw: Option<&str>, max: usize) -> Res<Option<String>> {
    let Some(raw) = raw else { return Ok(None) };
    let value = raw.trim();
    if value.chars().count() > max || value.chars().any(char::is_control) {
        return Err(WorkflowError::invalid(
            field,
            format!("must be at most {max} characters"),
        ));
    }
    Ok((!value.is_empty()).then(|| value.to_string()))
}

async fn emit(tx: &mut Tx, action: &str, id: Uuid) -> Res<()> {
    tx.emit(
        &format!("seller.{action}"),
        &json!({ "seller_id": id }).to_string(),
    )
    .await
    .map_err(sql::internal)?;
    Ok(())
}

fn seller_from(tx: &Tx, row: &sea_orm::QueryResult) -> Res<Seller> {
    Ok(Seller {
        id: sql::id(tx, row, "id")?,
        name: sql::get(row, "name")?,
        slug: sql::get(row, "slug")?,
        status: sql::get(row, "status")?,
        status_note: sql::get(row, "status_note")?,
        legal_name: sql::get(row, "legal_name")?,
        registration_number: sql::get(row, "registration_number")?,
        contact_email: sql::get(row, "contact_email")?,
        billing_email: sql::get(row, "billing_email")?,
        about: sql::get(row, "about")?,
        billing_address_id: sql::opt_id(tx, row, "billing_address_id")?,
        logo_file_id: sql::opt_id(tx, row, "logo_file_id")?,
        square_logo_file_id: sql::opt_id(tx, row, "square_logo_file_id")?,
        cover_photo_file_id: sql::opt_id(tx, row, "cover_photo_file_id")?,
        terms_accepted_at: sql::textish(row, "terms_accepted_at")?,
        holiday_mode_until: sql::textish(row, "holiday_mode_until")?,
        tax_remittance: sql::get(row, "tax_remittance")?,
        lock_version: sql::get(row, "lock_version")?,
    })
}

const COLS: &str = "id, name, slug, status, status_note, legal_name, registration_number, contact_email, billing_email, about, billing_address_id, logo_file_id, square_logo_file_id, cover_photo_file_id, terms_accepted_at, holiday_mode_until, tax_remittance, lock_version";

pub async fn get(tx: &Tx, id: Uuid, include_deleted: bool) -> Res<Seller> {
    let sql = if include_deleted {
        format!("SELECT {COLS} FROM sellers WHERE store_id = $1 AND id = $2")
    } else {
        format!("SELECT {COLS} FROM sellers WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL")
    };
    let row = one(tx, &sql, args![id]).await?.ok_or_else(missing)?;
    seller_from(tx, &row)
}

pub async fn list(tx: &Tx) -> Res<Vec<Seller>> {
    let rows = sql::all(
        tx,
        &format!("SELECT {COLS} FROM sellers WHERE store_id = $1 AND deleted_at IS NULL ORDER BY created_at DESC, id DESC"),
        vec![],
    )
    .await?;
    rows.iter().map(|row| seller_from(tx, row)).collect()
}

async fn lock(tx: &Tx, id: Uuid) -> Res<Seller> {
    sql::begin_write(tx, "sellers").await?;
    let row = one(
        tx,
        &format!("SELECT {COLS} FROM sellers WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL FOR UPDATE"),
        args![id],
    )
    .await?
    .ok_or_else(missing)?;
    seller_from(tx, &row)
}

async fn unique_slug(tx: &Tx, desired: &str, except: Option<Uuid>) -> Res<String> {
    let mut slug = desired.to_string();
    let mut n = 2;
    loop {
        let row = one(
            tx,
            "SELECT id FROM sellers WHERE store_id = $1 AND slug = $2 AND deleted_at IS NULL",
            args![slug.as_str()],
        )
        .await?;
        let taken = row
            .map(|row| sql::id(tx, &row, "id"))
            .transpose()?
            .is_some_and(|id| except != Some(id));
        if !taken {
            return Ok(slug);
        }
        if except.is_some() && n == 2 && desired == slug {
            return Err(WorkflowError::new("slug_taken", "slug is already used"));
        }
        slug = format!("{desired}-{n}");
        n += 1;
    }
}

async fn claim_image(tx: &mut Tx, ports: &Ports, id: Option<Uuid>) -> Res<()> {
    if let Some(id) = id {
        ports.file.verify(&tx.ctx().clone(), id).await?;
        ports.file.claim(tx, id).await?;
    }
    Ok(())
}

pub async fn create(tx: &mut Tx, ports: &Ports, input: SellerInput) -> Res<Seller> {
    let name = text("name", input.name.as_deref(), 255)?
        .ok_or_else(|| WorkflowError::invalid("name", "is required"))?;
    let slug = unique_slug(
        tx,
        &input
            .slug
            .as_deref()
            .map(slugify)
            .unwrap_or_else(|| slugify(&name)),
        None,
    )
    .await?;
    let id = Uuid::now_v7();
    let remittance = input.tax_remittance.as_deref().unwrap_or("seller");
    if remittance != "seller" && remittance != "platform" {
        return Err(WorkflowError::invalid(
            "tax_remittance",
            "must be seller or platform",
        ));
    }
    exec(
        tx,
        "INSERT INTO sellers (id, store_id, name, slug, status, legal_name, registration_number, contact_email, billing_email, about, logo_file_id, square_logo_file_id, cover_photo_file_id, tax_remittance, holiday_ended_announced, payout_account_state, lock_version, metadata, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, 'pending', $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, 'not_started', 0, '{}', now(), now())",
        args![
            id,
            name.as_str(),
            slug.as_str(),
            text("legal_name", input.legal_name.as_deref(), 255)?,
            text("registration_number", input.registration_number.as_deref(), 255)?,
            email("contact_email", input.contact_email.as_deref())?,
            email("billing_email", input.billing_email.as_deref())?,
            text("about", input.about.as_deref(), 10_000)?,
            input.logo_file_id,
            input.square_logo_file_id,
            input.cover_photo_file_id,
            remittance,
            true,
        ],
    )
    .await?;
    ecom_identity::sellers::seed_seller_roles(tx, id)
        .await
        .map_err(|err| WorkflowError::new(err.code, err.message))?;
    ensure_defaults(tx).await?;
    let location = ports
        .inventory
        .ensure_default_location(tx, Some(id), &name)
        .await?;
    ports
        .fulfillment
        .ensure_default_package(tx, Some(id))
        .await?;
    if let Some(address) = input.billing_address {
        let address_id = ports
            .customer
            .save_address(tx, AddressOwner::Seller(id), address)
            .await?;
        exec(
            tx,
            "UPDATE sellers SET billing_address_id = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
            args![id, address_id],
        )
        .await?;
    }
    if let Some(address) = input.returns_address {
        write_returns_address(tx, ports, location, &address).await?;
    }
    claim_image(tx, ports, input.logo_file_id).await?;
    claim_image(tx, ports, input.square_logo_file_id).await?;
    claim_image(tx, ports, input.cover_photo_file_id).await?;
    emit(tx, "created", id).await?;
    get(tx, id, false).await
}

fn email(field: &'static str, raw: Option<&str>) -> Res<Option<String>> {
    let Some(value) = text(field, raw, 254)? else {
        return Ok(None);
    };
    let value = value.to_ascii_lowercase();
    if !value.contains('@') {
        return Err(WorkflowError::invalid(field, "is invalid"));
    }
    Ok(Some(value))
}

pub async fn update(tx: &mut Tx, ports: &Ports, id: Uuid, input: SellerInput) -> Res<Seller> {
    let current = lock(tx, id).await?;
    if let Some(version) = input.lock_version
        && version != current.lock_version
    {
        return Err(WorkflowError::new("stale_object", "seller was updated"));
    }
    apply_fields(tx, ports, id, &current, &input, false).await?;
    emit(tx, "updated", id).await?;
    get(tx, id, false).await
}

pub async fn update_profile(
    tx: &mut Tx,
    ports: &Ports,
    id: Uuid,
    input: ProfileUpdate,
) -> Res<Seller> {
    let current = lock(tx, id).await?;
    if let Some(version) = input.lock_version
        && version != current.lock_version
    {
        return Err(WorkflowError::new("stale_object", "seller was updated"));
    }
    let patch = SellerInput {
        name: input.name,
        legal_name: input.legal_name,
        registration_number: input.registration_number,
        contact_email: input.contact_email,
        billing_email: input.billing_email,
        about: input.about,
        logo_file_id: input.logo_file_id,
        square_logo_file_id: input.square_logo_file_id,
        cover_photo_file_id: input.cover_photo_file_id,
        billing_address: input.billing_address,
        returns_address: input.returns_address,
        ..SellerInput::default()
    };
    apply_fields(
        tx,
        ports,
        id,
        &current,
        &patch,
        input.accept_terms == Some(true),
    )
    .await?;
    emit(tx, "updated", id).await?;
    get(tx, id, false).await
}

async fn apply_fields(
    tx: &mut Tx,
    ports: &Ports,
    id: Uuid,
    current: &Seller,
    input: &SellerInput,
    accept_terms: bool,
) -> Res<()> {
    let name = match &input.name {
        Some(name) => text("name", Some(name), 255)?
            .ok_or_else(|| WorkflowError::invalid("name", "is required"))?,
        None => current.name.clone(),
    };
    let slug = match &input.slug {
        Some(slug) => unique_slug(tx, &slugify(slug), Some(id)).await?,
        None => current.slug.clone(),
    };
    exec(
        tx,
        "UPDATE sellers SET name = $3, slug = $4, legal_name = $5, registration_number = $6, contact_email = $7, billing_email = $8, about = $9, logo_file_id = $10, square_logo_file_id = $11, cover_photo_file_id = $12, tax_remittance = $13, terms_accepted_at = CASE WHEN $14 THEN now() ELSE terms_accepted_at END, lock_version = lock_version + 1, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![
            id,
            name,
            slug,
            input.legal_name.clone().or(current.legal_name.clone()),
            input.registration_number.clone().or(current.registration_number.clone()),
            match &input.contact_email {
                Some(v) => email("contact_email", Some(v))?,
                None => current.contact_email.clone(),
            },
            match &input.billing_email {
                Some(v) => email("billing_email", Some(v))?,
                None => current.billing_email.clone(),
            },
            input.about.clone().or(current.about.clone()),
            input.logo_file_id.or(current.logo_file_id),
            input.square_logo_file_id.or(current.square_logo_file_id),
            input.cover_photo_file_id.or(current.cover_photo_file_id),
            input.tax_remittance.clone().unwrap_or(current.tax_remittance.clone()),
            accept_terms,
        ],
    )
    .await?;
    if let Some(address) = input.billing_address.clone() {
        let address_id = ports
            .customer
            .save_address(tx, AddressOwner::Seller(id), address)
            .await?;
        exec(
            tx,
            "UPDATE sellers SET billing_address_id = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
            args![id, address_id],
        )
        .await?;
    }
    if let Some(address) = input.returns_address.clone() {
        let location = ports
            .inventory
            .ensure_default_location(tx, Some(id), &current.name)
            .await?;
        write_returns_address(tx, ports, location, &address).await?;
    }
    claim_image(tx, ports, input.logo_file_id).await?;
    Ok(())
}

async fn write_returns_address(
    tx: &mut Tx,
    ports: &Ports,
    location: Uuid,
    address: &AddressInput,
) -> Res<()> {
    ports
        .inventory
        .set_location_address(
            tx,
            location,
            &ecom_kernel::ports::dto::LocationAddress {
                company: address.company.clone(),
                address1: address.address1.clone(),
                address2: address.address2.clone(),
                city: Some(address.city.clone()),
                state_code: address.state_code.clone(),
                state_name: address.state_name.clone(),
                postal_code: address.postal_code.clone(),
                country_code: Some(address.country_code.clone()),
                phone: address.phone.clone(),
            },
        )
        .await
}

pub async fn invite(
    tx: &mut Tx,
    id: Uuid,
    email: &str,
    role_id: Option<Uuid>,
) -> Res<(Seller, String, Uuid)> {
    let current = lock(tx, id).await?;
    if current.status != "pending" && current.status != "invited" {
        return Err(WorkflowError::new(
            "not_invitable",
            "seller cannot be invited",
        ));
    }
    let role = match role_id {
        Some(role) => role,
        None => ecom_identity::sellers::seller_owner_role(tx, id)
            .await
            .map_err(|err| WorkflowError::new(err.code, err.message))?,
    };
    let invitation = ecom_identity::sellers::invite_seller_member(tx, id, email, role)
        .await
        .map_err(|err| WorkflowError::new(err.code, err.message))?;
    exec(
        tx,
        "UPDATE sellers SET status = 'invited', stage = NULL, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id],
    )
    .await?;
    emit(tx, "invited", id).await?;
    Ok((get(tx, id, false).await?, invitation.token, invitation.id))
}

pub async fn start_onboarding(tx: &mut Tx, id: Uuid) -> Res<()> {
    let current = match lock(tx, id).await {
        Ok(seller) => seller,
        Err(err) if err.code == "not_found" => return Ok(()),
        Err(err) => return Err(err),
    };
    if current.status != "pending" && current.status != "invited" {
        return Ok(());
    }
    exec(
        tx,
        "UPDATE sellers SET status = 'onboarding', stage = NULL, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id],
    )
    .await?;
    emit(tx, "onboarding_started", id).await
}

pub async fn submit_for_review(tx: &mut Tx, ports: &Ports, id: Uuid) -> Res<crate::Onboarding> {
    let current = lock(tx, id).await?;
    match current.status.as_str() {
        "ready_for_review" => {
            return Err(WorkflowError::new(
                "already_submitted",
                "seller is already submitted",
            ));
        }
        "approved" => {
            return Err(WorkflowError::new(
                "already_approved",
                "seller is already approved",
            ));
        }
        "onboarding" => {}
        _ => {
            return Err(WorkflowError::new(
                "not_submittable",
                "seller cannot be submitted",
            ));
        }
    }
    let checklist = evaluate(tx, ports, id).await?;
    if checklist.total == 0 || blocking(&checklist) {
        return Err(WorkflowError::new(
            "requirements_incomplete",
            "onboarding requirements are incomplete",
        ));
    }
    exec(
        tx,
        "UPDATE sellers SET status = 'ready_for_review', status_note = NULL, stage = NULL, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id],
    )
    .await?;
    emit(tx, "submitted_for_review", id).await?;
    let store = ecom_stores::load_admin_store(tx).await?;
    if store.marketplace.auto_approve_sellers {
        approve(tx, ports, id, false).await?;
    }
    evaluate(tx, ports, id).await
}

pub async fn approve(
    tx: &mut Tx,
    ports: &Ports,
    id: Uuid,
    override_requirements: bool,
) -> Res<Seller> {
    let current = lock(tx, id).await?;
    if current.status == "approved" {
        return Err(WorkflowError::new(
            "already_approved",
            "seller is already approved",
        ));
    }
    let reinstating = current.status == "suspended";
    let allowed = matches!(
        current.status.as_str(),
        "onboarding" | "ready_for_review" | "rejected" | "suspended"
    ) || (override_requirements
        && matches!(current.status.as_str(), "pending" | "invited"));
    if !allowed {
        return Err(WorkflowError::new(
            "not_approvable",
            "seller cannot be approved",
        ));
    }
    if !reinstating {
        let checklist = evaluate(tx, ports, id).await?;
        if (checklist.total == 0 || blocking(&checklist)) && !override_requirements {
            return Err(WorkflowError::new(
                "requirements_incomplete",
                "onboarding requirements are incomplete",
            ));
        }
    }
    exec(
        tx,
        "UPDATE sellers SET status = 'approved', approved_at = now(), holiday_mode_until = NULL, status_note = NULL, stage = NULL, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id],
    )
    .await?;
    emit(tx, "approved", id).await?;
    get(tx, id, false).await
}

pub async fn reopen(tx: &mut Tx, id: Uuid, note: Option<&str>) -> Res<Seller> {
    let current = lock(tx, id).await?;
    if current.status != "ready_for_review" {
        return Err(WorkflowError::new(
            "not_reopenable",
            "seller cannot be reopened",
        ));
    }
    exec(
        tx,
        "UPDATE sellers SET status = 'onboarding', status_note = $3, stage = NULL, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id, text("note", note, 2000)?],
    )
    .await?;
    emit(tx, "onboarding_reopened", id).await?;
    get(tx, id, false).await
}

pub async fn reject(tx: &mut Tx, id: Uuid, reason: Option<&str>) -> Res<Seller> {
    let current = lock(tx, id).await?;
    if current.status == "rejected" {
        return Err(WorkflowError::new(
            "already_rejected",
            "seller is already rejected",
        ));
    }
    if current.status == "approved" {
        return Err(WorkflowError::new(
            "cannot_reject_approved",
            "approved seller cannot be rejected",
        ));
    }
    if !matches!(
        current.status.as_str(),
        "pending" | "invited" | "onboarding" | "ready_for_review"
    ) {
        return Err(WorkflowError::new(
            "not_rejectable",
            "seller cannot be rejected",
        ));
    }
    exec(
        tx,
        "UPDATE sellers SET status = 'rejected', status_note = $3, stage = NULL, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id, text("reason", reason, 2000)?],
    )
    .await?;
    emit(tx, "rejected", id).await?;
    get(tx, id, false).await
}

pub async fn suspend(tx: &mut Tx, id: Uuid, reason: Option<&str>) -> Res<Seller> {
    let current = lock(tx, id).await?;
    if current.status == "suspended" {
        return Err(WorkflowError::new(
            "already_suspended",
            "seller is already suspended",
        ));
    }
    if !matches!(
        current.status.as_str(),
        "approved" | "onboarding" | "ready_for_review"
    ) {
        return Err(WorkflowError::new(
            "not_suspendable",
            "seller cannot be suspended",
        ));
    }
    exec(
        tx,
        "UPDATE sellers SET status = 'suspended', status_note = $3, stage = NULL, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id, text("reason", reason, 2000)?],
    )
    .await?;
    emit(tx, "suspended", id).await?;
    get(tx, id, false).await
}

pub async fn delete(tx: &mut Tx, ports: &Ports, id: Uuid) -> Res<()> {
    ports.catalog_domain.release_seller(tx, id).await?;
    let _ = lock(tx, id).await?;
    let inflight = one(
        tx,
        "SELECT id FROM seller_payouts WHERE store_id = $1 AND seller_id = $2 AND status IN ('processing', 'unresolved')",
        args![id],
    )
    .await?;
    if inflight.is_some() {
        return Err(WorkflowError::new(
            "payout_in_flight",
            "seller has a payout in flight",
        ));
    }
    ports.inventory.release_seller(tx, id).await?;
    ecom_identity::sellers::remove_seller_access(tx, id)
        .await
        .map_err(|err| WorkflowError::new(err.code, err.message))?;
    let files = sql::all(
        tx,
        "SELECT file_id FROM seller_requirement_submissions WHERE store_id = $1 AND seller_id = $2 AND file_id IS NOT NULL",
        args![id],
    )
    .await?;
    let mut paths = Vec::new();
    for row in files {
        if let Some(file) = sql::opt_id(tx, &row, "file_id")? {
            paths.push(ports.file.remove(tx, file).await?);
        }
    }
    exec(
        tx,
        "DELETE FROM seller_requirement_submissions WHERE store_id = $1 AND seller_id = $2",
        args![id],
    )
    .await?;
    exec(
        tx,
        "UPDATE sellers SET deleted_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id],
    )
    .await?;
    emit(tx, "deleted", id).await?;
    for path in paths {
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}
