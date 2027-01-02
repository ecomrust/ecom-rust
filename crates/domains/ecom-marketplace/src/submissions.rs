use ecom_kernel::Tx;
use ecom_kernel::ports::Ports;
use ecom_kernel::ports::dto::WorkflowError;
use serde::Serialize;
use serde_json::json;
use uuid::Uuid;

use crate::requirements::requirement;
use crate::sellers::get;
use crate::sql::{self, Res, args, exec, get as col, one};

#[derive(Clone, Debug, Serialize)]
pub struct Submission {
    pub id: Uuid,
    pub seller_id: Uuid,
    pub requirement_id: Uuid,
    pub status: String,
    pub note: Option<String>,
    pub review_note: Option<String>,
    pub reference: Option<String>,
    pub file_id: Option<Uuid>,
}

#[derive(Clone, Debug, Default)]
pub struct SubmissionInput {
    pub requirement_id: Uuid,
    pub note: Option<String>,
    pub reference: Option<String>,
    pub file_id: Option<Uuid>,
    pub review_note: Option<String>,
}

fn from_row(tx: &Tx, row: &sea_orm::QueryResult) -> Res<Submission> {
    Ok(Submission {
        id: sql::id(tx, row, "id")?,
        seller_id: sql::id(tx, row, "seller_id")?,
        requirement_id: sql::id(tx, row, "seller_requirement_id")?,
        status: col(row, "status")?,
        note: col(row, "note")?,
        review_note: col(row, "review_note")?,
        reference: col(row, "reference")?,
        file_id: sql::opt_id(tx, row, "file_id")?,
    })
}

const COLS: &str =
    "id, seller_id, seller_requirement_id, status, note, review_note, reference, file_id";

pub async fn latest_submission(
    tx: &Tx,
    seller: Uuid,
    requirement: Uuid,
) -> Res<Option<Submission>> {
    let row = one(
        tx,
        &format!(
            "SELECT {COLS} FROM seller_requirement_submissions WHERE store_id = $1 AND seller_id = $2 AND seller_requirement_id = $3 ORDER BY id DESC LIMIT 1"
        ),
        args![seller, requirement],
    )
    .await?;
    row.map(|row| from_row(tx, &row)).transpose()
}

pub async fn get_submission(tx: &Tx, seller: Uuid, id: Uuid) -> Res<Submission> {
    let row = one(
        tx,
        &format!("SELECT {COLS} FROM seller_requirement_submissions WHERE store_id = $1 AND seller_id = $2 AND id = $3"),
        args![seller, id],
    )
    .await?
    .ok_or_else(|| WorkflowError::new("not_found", "submission was not found"))?;
    from_row(tx, &row)
}

pub async fn list_submissions(tx: &Tx, seller: Uuid) -> Res<Vec<Submission>> {
    let rows = sql::all(
        tx,
        &format!("SELECT {COLS} FROM seller_requirement_submissions WHERE store_id = $1 AND seller_id = $2 ORDER BY id DESC"),
        args![seller],
    )
    .await?;
    rows.iter().map(|row| from_row(tx, row)).collect()
}

fn accepts(kind: &str) -> bool {
    matches!(kind, "attestation" | "operator_review" | "document") || kind.contains(':')
}

pub async fn create_submission(
    tx: &mut Tx,
    ports: &Ports,
    seller: Uuid,
    input: SubmissionInput,
) -> Res<Submission> {
    let req = requirement(tx, input.requirement_id).await?;
    if !req.active {
        return Err(WorkflowError::new(
            "requirement_inactive",
            "requirement is inactive",
        ));
    }
    if !accepts(&req.kind) {
        return Err(WorkflowError::new(
            "submissions_not_accepted",
            "requirement does not accept submissions",
        ));
    }
    if req.kind == "document" && input.file_id.is_none() {
        return Err(WorkflowError::new(
            "file_required",
            "document submissions need a file",
        ));
    }
    if req.kind != "document" && input.file_id.is_some() {
        return Err(WorkflowError::invalid("file_id", "is not accepted"));
    }
    let _ = get(tx, seller, false).await?;
    sql::begin_write(tx, "sellers").await?;
    if let Some(file) = input.file_id {
        let info = ports
            .file
            .get_many(tx, &[file])
            .await?
            .remove(&file)
            .ok_or_else(|| WorkflowError::new("upload_not_found", "file was not found"))?;
        if info.byte_size > 20 * 1024 * 1024 {
            return Err(WorkflowError::new("file_too_large", "file is too large"));
        }
        const TYPES: &[&str] = &[
            "application/pdf",
            "image/jpeg",
            "image/png",
            "image/heic",
            "image/webp",
            "application/msword",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ];
        if !TYPES.contains(&info.content_type.as_str()) {
            return Err(WorkflowError::new(
                "unsupported_file_type",
                "file type is not accepted for this submission",
            ));
        }
        ports.file.claim_private(tx, file).await?;
    }
    let status = if matches!(req.kind.as_str(), "attestation") || req.kind.contains(':') {
        "accepted"
    } else {
        "pending"
    };
    let id = Uuid::now_v7();
    exec(
        tx,
        "INSERT INTO seller_requirement_submissions (id, store_id, seller_id, seller_requirement_id, status, note, reference, file_id, metadata, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, $7, $8, '{}', now(), now())",
        args![id, seller, req.id, status, input.note, input.reference, input.file_id],
    )
    .await?;
    tx.emit(
        "seller_requirement_submission.created",
        &json!({ "submission_id": id, "seller_id": seller }).to_string(),
    )
    .await
    .map_err(sql::internal)?;
    get_submission(tx, seller, id).await
}

async fn review(
    tx: &mut Tx,
    seller: Uuid,
    id: Uuid,
    status: &str,
    note: Option<String>,
) -> Res<Submission> {
    sql::begin_write(tx, "sellers").await?;
    let current = get_submission(tx, seller, id).await?;
    if current.status == "waived" {
        return Err(WorkflowError::new("already_waived", "submission is waived"));
    }
    if current.status == status {
        let code = if status == "accepted" {
            "already_accepted"
        } else {
            "already_rejected"
        };
        return Err(WorkflowError::new(code, "submission is already reviewed"));
    }
    let review_note = note
        .filter(|n| !n.trim().is_empty())
        .or(current.review_note);
    exec(
        tx,
        "UPDATE seller_requirement_submissions SET status = $4, review_note = $5, reviewed_at = now(), updated_at = now() WHERE store_id = $1 AND seller_id = $2 AND id = $3",
        args![seller, id, status, review_note],
    )
    .await?;
    tx.emit(
        &format!("seller_requirement_submission.{status}"),
        &json!({ "submission_id": id, "seller_id": seller }).to_string(),
    )
    .await
    .map_err(sql::internal)?;
    get_submission(tx, seller, id).await
}

pub async fn accept_submission(
    tx: &mut Tx,
    seller: Uuid,
    id: Uuid,
    note: Option<String>,
) -> Res<Submission> {
    review(tx, seller, id, "accepted", note).await
}

pub async fn reject_submission(
    tx: &mut Tx,
    seller: Uuid,
    id: Uuid,
    note: Option<String>,
) -> Res<Submission> {
    review(tx, seller, id, "rejected", note).await
}

pub async fn waive_submission(
    tx: &mut Tx,
    seller: Uuid,
    requirement_id: Uuid,
    note: Option<String>,
) -> Res<Submission> {
    let req = requirement(tx, requirement_id).await?;
    if !req.active {
        return Err(WorkflowError::new(
            "requirement_inactive",
            "requirement is inactive",
        ));
    }
    let _ = get(tx, seller, false).await?;
    sql::begin_write(tx, "sellers").await?;
    let id = Uuid::now_v7();
    exec(
        tx,
        "INSERT INTO seller_requirement_submissions (id, store_id, seller_id, seller_requirement_id, status, review_note, reviewed_at, metadata, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, 'waived', $5, now(), '{}', now(), now())",
        args![id, seller, requirement_id, note],
    )
    .await?;
    tx.emit(
        "seller_requirement_submission.waived",
        &json!({ "submission_id": id, "seller_id": seller }).to_string(),
    )
    .await
    .map_err(sql::internal)?;
    get_submission(tx, seller, id).await
}
