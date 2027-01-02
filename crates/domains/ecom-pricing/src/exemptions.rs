//! Company tax identifiers, exemption reasons, and certificates.

use ecom_kernel::Tx;
use ecom_kernel::ports::dto::WorkflowError;
use serde::Serialize;
use uuid::Uuid;

use crate::sql::{Result, all, args, begin_write, exec, flag, get, id as read_id, one};

const DEFAULT_REASONS: &[(&str, &str)] = &[
    ("Resale", "RESALE"),
    ("Government", "GOVERNMENT"),
    ("Charitable", "CHARITABLE"),
    ("Educational", "EDUCATIONAL"),
    ("Manufacturing", "MANUFACTURING"),
    ("Agricultural", "AGRICULTURAL"),
];

#[derive(Clone, Debug, Serialize)]
pub struct TaxIdentifier {
    pub id: Uuid,
    pub company_id: Uuid,
    pub kind: String,
    pub value: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ExemptionReason {
    pub id: Uuid,
    pub name: String,
    pub code: String,
    pub active: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct ExemptionCertificate {
    pub id: Uuid,
    pub company_id: Uuid,
    pub tax_exemption_reason_id: Uuid,
    pub certificate_number: String,
    pub status: String,
}

fn invalid(field: &'static str, message: &'static str) -> WorkflowError {
    WorkflowError::invalid(field, message)
}

async fn require_legal_entity(tx: &Tx, company: Uuid) -> Result<()> {
    let row = one(
        tx,
        "SELECT kind FROM companies WHERE store_id = $1 AND id = $2",
        args![company],
    )
    .await?
    .ok_or_else(|| WorkflowError::new("not_found", "company was not found"))?;
    let kind: String = get(&row, "kind")?;
    if kind != "company" {
        return Err(WorkflowError::new(
            "must_be_legal_entity",
            "tax records attach to a legal-entity company",
        ));
    }
    Ok(())
}

fn normalize_kind(raw: &str) -> Result<String> {
    let kind = raw.trim().to_ascii_lowercase();
    if kind.is_empty()
        || kind.len() > 40
        || !kind.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        || !kind
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(invalid("kind", "is invalid"));
    }
    Ok(kind)
}

fn normalize_value(raw: &str) -> Result<String> {
    let value: String = raw.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_uppercase();
    if value.is_empty() || value.len() > 64 {
        return Err(invalid("value", "is invalid"));
    }
    Ok(value)
}

pub async fn list_tax_identifiers(tx: &Tx, company: Uuid) -> Result<Vec<TaxIdentifier>> {
    require_legal_entity(tx, company).await?;
    let rows = all(
        tx,
        "SELECT id, company_id, kind, value FROM tax_identifiers WHERE store_id = $1 AND company_id = $2 ORDER BY kind",
        args![company],
    )
    .await?;
    rows.iter()
        .map(|row| {
            Ok(TaxIdentifier {
                id: read_id(row, "id")?,
                company_id: read_id(row, "company_id")?,
                kind: get(row, "kind")?,
                value: get(row, "value")?,
            })
        })
        .collect()
}

pub async fn upsert_tax_identifier(
    tx: &mut Tx,
    company: Uuid,
    kind: &str,
    value: &str,
) -> Result<TaxIdentifier> {
    begin_write(tx).await?;
    require_legal_entity(tx, company).await?;
    let kind = normalize_kind(kind)?;
    let value = normalize_value(value)?;
    if let Some(row) = one(
        tx,
        "SELECT id FROM tax_identifiers WHERE store_id = $1 AND company_id = $2 AND kind = $3",
        args![company, kind.as_str()],
    )
    .await?
    {
        let existing = read_id(&row, "id")?;
        exec(
            tx,
            "UPDATE tax_identifiers SET value = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
            args![existing, value.as_str()],
        )
        .await?;
        return Ok(TaxIdentifier {
            id: existing,
            company_id: company,
            kind,
            value,
        });
    }
    let new_id = Uuid::now_v7();
    exec(
        tx,
        "INSERT INTO tax_identifiers (id, store_id, owner_type, company_id, kind, value, created_at, updated_at) \
         VALUES ($2, $1, 'company', $3, $4, $5, now(), now())",
        args![new_id, company, kind.as_str(), value.as_str()],
    )
    .await?;
    Ok(TaxIdentifier {
        id: new_id,
        company_id: company,
        kind,
        value,
    })
}

pub async fn delete_tax_identifier(tx: &mut Tx, company: Uuid, identifier: Uuid) -> Result<()> {
    begin_write(tx).await?;
    let n = exec(
        tx,
        "DELETE FROM tax_identifiers WHERE store_id = $1 AND id = $2 AND company_id = $3",
        args![identifier, company],
    )
    .await?;
    if n == 0 {
        return Err(WorkflowError::new("not_found", "tax identifier was not found"));
    }
    Ok(())
}

async fn seed_reasons(tx: &Tx) -> Result<()> {
    for (name, code) in DEFAULT_REASONS {
        if one(
            tx,
            "SELECT id FROM tax_exemption_reasons WHERE store_id = $1 AND code = $2",
            args![*code],
        )
        .await?
        .is_some()
        {
            continue;
        }
        exec(
            tx,
            "INSERT INTO tax_exemption_reasons (id, store_id, name, code, active, metadata, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, $5, '{}', now(), now())",
            args![Uuid::now_v7(), *name, *code, true],
        )
        .await?;
    }
    Ok(())
}

pub async fn list_reasons(tx: &Tx) -> Result<Vec<ExemptionReason>> {
    let rows = all(
        tx,
        "SELECT id, name, code, active FROM tax_exemption_reasons WHERE store_id = $1 ORDER BY code",
        vec![],
    )
    .await?;
    rows.iter()
        .map(|row| {
            Ok(ExemptionReason {
                id: read_id(row, "id")?,
                name: get(row, "name")?,
                code: get(row, "code")?,
                active: flag(row, "active")?,
            })
        })
        .collect()
}

pub async fn create_reason(tx: &mut Tx, name: &str, code: &str) -> Result<ExemptionReason> {
    begin_write(tx).await?;
    let name = name.trim();
    let code = code.trim().to_ascii_uppercase();
    if name.is_empty() || code.is_empty() {
        return Err(invalid("code", "is required"));
    }
    let id = Uuid::now_v7();
    exec(
        tx,
        "INSERT INTO tax_exemption_reasons (id, store_id, name, code, active, metadata, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, '{}', now(), now())",
        args![id, name, code.as_str(), true],
    )
    .await?;
    Ok(ExemptionReason {
        id,
        name: name.to_string(),
        code,
        active: true,
    })
}

pub async fn list_certificates(tx: &Tx, company: Uuid) -> Result<Vec<ExemptionCertificate>> {
    require_legal_entity(tx, company).await?;
    let rows = all(
        tx,
        "SELECT id, company_id, tax_exemption_reason_id, certificate_number, status \
         FROM tax_exemption_certificates WHERE store_id = $1 AND company_id = $2 ORDER BY id",
        args![company],
    )
    .await?;
    rows.iter()
        .map(|row| {
            Ok(ExemptionCertificate {
                id: read_id(row, "id")?,
                company_id: read_id(row, "company_id")?,
                tax_exemption_reason_id: read_id(row, "tax_exemption_reason_id")?,
                certificate_number: get(row, "certificate_number")?,
                status: get(row, "status")?,
            })
        })
        .collect()
}

pub async fn create_certificate(
    tx: &mut Tx,
    company: Uuid,
    reason: Uuid,
    certificate_number: &str,
) -> Result<ExemptionCertificate> {
    begin_write(tx).await?;
    require_legal_entity(tx, company).await?;
    seed_reasons(tx).await?;
    let reason_row = one(
        tx,
        "SELECT id, active FROM tax_exemption_reasons WHERE store_id = $1 AND id = $2",
        args![reason],
    )
    .await?
    .ok_or_else(|| WorkflowError::new("reason_not_offered", "exemption reason is not offered"))?;
    if !flag(&reason_row, "active")? {
        return Err(WorkflowError::new(
            "reason_not_offered",
            "exemption reason is not offered",
        ));
    }
    let number = certificate_number.trim();
    if number.is_empty() {
        return Err(invalid("certificate_number", "is required"));
    }
    let id = Uuid::now_v7();
    exec(
        tx,
        "INSERT INTO tax_exemption_certificates (id, store_id, company_id, tax_exemption_reason_id, certificate_number, status, metadata, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, 'pending', '{}', now(), now())",
        args![id, company, reason, number],
    )
    .await?;
    Ok(ExemptionCertificate {
        id,
        company_id: company,
        tax_exemption_reason_id: reason,
        certificate_number: number.to_string(),
        status: "pending".into(),
    })
}
