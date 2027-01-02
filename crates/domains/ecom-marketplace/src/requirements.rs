use ecom_kernel::Tx;
use ecom_kernel::ports::dto::WorkflowError;
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::sql::{self, Res, args, exec, get, one};

const UNIQUE: &[&str] = &[
    "accept_terms",
    "complete_profile",
    "billing_address",
    "returns_address",
    "delivery_method",
    "package_type",
    "minimum_products",
    "payout_account",
    "required_custom_fields",
];

const REPEATABLE: &[&str] = &["policy", "attestation", "operator_review", "document"];

const DEFAULTS: &[(&str, &str)] = &[
    ("accept_terms", "{}"),
    (
        "complete_profile",
        r#"{"require_about":true,"require_logo":true,"require_cover_photo":false,"require_contact_email":false}"#,
    ),
    ("billing_address", "{}"),
    ("returns_address", "{}"),
    ("delivery_method", "{}"),
    ("package_type", "{}"),
    ("minimum_products", r#"{"minimum_count":1}"#),
];

#[derive(Clone, Debug, Serialize)]
pub struct Requirement {
    pub id: Uuid,
    pub kind: String,
    pub config: Value,
    pub name: Option<String>,
    pub description: Option<String>,
    pub position: i32,
    pub active: bool,
    pub required: bool,
}

#[derive(Clone, Debug, Default)]
pub struct RequirementInput {
    pub kind: Option<String>,
    pub config: Option<Value>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub position: Option<i32>,
    pub active: Option<bool>,
    pub required: Option<bool>,
}

fn from_row(tx: &Tx, row: &sea_orm::QueryResult) -> Res<Requirement> {
    let raw = sql::textish(row, "config")?.unwrap_or_else(|| "{}".into());
    Ok(Requirement {
        id: sql::id(tx, row, "id")?,
        kind: get(row, "kind")?,
        config: serde_json::from_str(&raw).unwrap_or(json!({})),
        name: get(row, "name")?,
        description: get(row, "description")?,
        position: get(row, "position")?,
        active: sql::flag(row, "active")?,
        required: sql::flag(row, "required")?,
    })
}

const COLS: &str = "id, kind, config, name, description, position, active, required";

pub async fn list_requirements(tx: &Tx) -> Res<Vec<Requirement>> {
    let rows = sql::all(
        tx,
        &format!(
            "SELECT {COLS} FROM seller_requirements WHERE store_id = $1 ORDER BY position, id"
        ),
        vec![],
    )
    .await?;
    rows.iter().map(|row| from_row(tx, row)).collect()
}

pub async fn requirement(tx: &Tx, id: Uuid) -> Res<Requirement> {
    let row = one(
        tx,
        &format!("SELECT {COLS} FROM seller_requirements WHERE store_id = $1 AND id = $2"),
        args![id],
    )
    .await?
    .ok_or_else(|| WorkflowError::new("not_found", "requirement was not found"))?;
    from_row(tx, &row)
}

fn known(kind: &str) -> bool {
    UNIQUE.contains(&kind) || REPEATABLE.contains(&kind) || kind.contains(':')
}

pub async fn create_requirement(tx: &mut Tx, input: RequirementInput) -> Res<Requirement> {
    sql::begin_write(tx, "seller_requirements").await?;
    let kind = input
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .ok_or_else(|| WorkflowError::invalid("kind", "is required"))?;
    if !known(kind) {
        return Err(WorkflowError::new(
            "unknown_requirement_kind",
            "requirement kind is unknown",
        ));
    }
    if REPEATABLE.contains(&kind) && input.name.as_deref().unwrap_or("").trim().is_empty() {
        return Err(WorkflowError::invalid("name", "is required"));
    }
    if UNIQUE.contains(&kind) {
        let existing = one(
            tx,
            "SELECT id FROM seller_requirements WHERE store_id = $1 AND kind = $2",
            args![kind],
        )
        .await?;
        if existing.is_some() {
            return Err(WorkflowError::new(
                "duplicate_requirement",
                "requirement already exists",
            ));
        }
    }
    let position = match input.position {
        Some(position) => position,
        None => {
            let row = one(
                tx,
                "SELECT COALESCE(MAX(position), -1) AS position FROM seller_requirements WHERE store_id = $1",
                vec![],
            )
            .await?;
            row.map(|row| get::<i32>(&row, "position"))
                .transpose()?
                .unwrap_or(-1)
                + 1
        }
    };
    let id = Uuid::now_v7();
    let config = input.config.unwrap_or(json!({}));
    exec(
        tx,
        "INSERT INTO seller_requirements (id, store_id, kind, config, name, description, position, active, required, metadata, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, $7, $8, $9, '{}', now(), now())",
        args![
            id,
            kind,
            &config,
            input.name,
            input.description,
            position,
            input.active.unwrap_or(true),
            input.required.unwrap_or(true),
        ],
    )
    .await?;
    tx.emit(
        "seller_requirement.created",
        &json!({ "requirement_id": id }).to_string(),
    )
    .await
    .map_err(sql::internal)?;
    requirement(tx, id).await
}

pub async fn update_requirement(
    tx: &mut Tx,
    id: Uuid,
    input: RequirementInput,
) -> Res<Requirement> {
    sql::begin_write(tx, "seller_requirements").await?;
    let current = requirement(tx, id).await?;
    exec(
        tx,
        "UPDATE seller_requirements SET config = $3, name = $4, description = $5, position = $6, active = $7, required = $8, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![
            id,
            input.config.unwrap_or(current.config),
            input.name.or(current.name),
            input.description.or(current.description),
            input.position.unwrap_or(current.position),
            input.active.unwrap_or(current.active),
            input.required.unwrap_or(current.required),
        ],
    )
    .await?;
    tx.emit(
        "seller_requirement.updated",
        &json!({ "requirement_id": id }).to_string(),
    )
    .await
    .map_err(sql::internal)?;
    requirement(tx, id).await
}

pub async fn delete_requirement(tx: &mut Tx, id: Uuid) -> Res<()> {
    sql::begin_write(tx, "seller_requirements").await?;
    let _ = requirement(tx, id).await?;
    exec(
        tx,
        "DELETE FROM seller_requirement_submissions WHERE store_id = $1 AND seller_requirement_id = $2",
        args![id],
    )
    .await?;
    exec(
        tx,
        "DELETE FROM seller_requirement_custom_fields WHERE store_id = $1 AND seller_requirement_id = $2",
        args![id],
    )
    .await?;
    exec(
        tx,
        "DELETE FROM seller_requirements WHERE store_id = $1 AND id = $2",
        args![id],
    )
    .await?;
    tx.emit(
        "seller_requirement.deleted",
        &json!({ "requirement_id": id }).to_string(),
    )
    .await
    .map_err(sql::internal)?;
    Ok(())
}

/// Seed the seven default requirements and a disabled 0% marketplace-default rate.
pub async fn ensure_defaults(tx: &mut Tx) -> Res<()> {
    sql::begin_write(tx, "seller_requirements").await?;
    for (index, (kind, config)) in DEFAULTS.iter().enumerate() {
        let existing = one(
            tx,
            "SELECT id FROM seller_requirements WHERE store_id = $1 AND kind = $2",
            args![*kind],
        )
        .await?;
        if existing.is_some() {
            continue;
        }
        let config: Value = serde_json::from_str(config).unwrap_or(json!({}));
        exec(
            tx,
            "INSERT INTO seller_requirements (id, store_id, kind, config, position, active, required, metadata, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, $5, $6, $7, '{}', now(), now())",
            args![Uuid::now_v7(), *kind, &config, index as i32, true, true],
        )
        .await?;
    }
    let rate = one(
        tx,
        "SELECT id FROM commission_rates WHERE store_id = $1 AND code = $2 AND deleted_at IS NULL",
        args!["marketplace-default"],
    )
    .await?;
    // Package types live in fulfillment; the seeder writes the store default directly
    // so a store created before this job still has a completable package_type step.
    let package = one(
        tx,
        "SELECT id FROM package_types WHERE store_id = $1 AND seller_id IS NULL AND is_default = $2",
        args![true],
    )
    .await?;
    if package.is_none() {
        exec(
            tx,
            "INSERT INTO package_types (id, store_id, name, kind, length, width, height, dimensions_unit, weight, weight_unit, is_default, metadata, created_at, updated_at) \
             VALUES ($2, $1, 'Default', 'box', 10, 10, 10, 'cm', 1, 'kg', $3, '{}', now(), now())",
            args![Uuid::now_v7(), true],
        )
        .await?;
    }
    if rate.is_none() {
        let position = one(
            tx,
            "SELECT COALESCE(MAX(position), -1) AS position FROM commission_rates WHERE store_id = $1 AND deleted_at IS NULL",
            vec![],
        )
        .await?
        .map(|row| get::<i32>(&row, "position"))
        .transpose()?
        .unwrap_or(-1)
            + 1;
        exec(
            tx,
            "INSERT INTO commission_rates (id, store_id, name, code, enabled, position, kind, value, tax_inclusive, include_shipping, metadata, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, $5, $6, 'percentage', 0, $7, $8, '{}', now(), now())",
            args![
                Uuid::now_v7(),
                "Marketplace default",
                "marketplace-default",
                false,
                position,
                false,
                false,
            ],
        )
        .await?;
    }
    Ok(())
}
