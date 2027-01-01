use std::sync::{Arc, Mutex};

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use ecom_kernel::Tx;
use ecom_kernel::files::{CSV_IMPORT_MAX_BYTES, CsvDraft};
use ecom_kernel::permissions::{PermissionKey, PermissionSet};
use ecom_kernel::ports::dto::WorkflowError;
use ecom_platform::csv::{self, Export, Kind, Mapping};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Digest;
use utoipa::ToSchema;
use uuid::Uuid;

use super::admin_tenant;
use super::inventory::{Params, commit, read, write, write_optional, write_with};
use crate::error::ApiError;
use crate::state::AppState;

type Reply = Result<Json<Value>, ApiError>;

fn fail(err: WorkflowError) -> ApiError {
    ApiError::from_workflow(err)
}

fn permissions(req: &Request) -> Result<PermissionSet, ApiError> {
    req.extensions()
        .get::<crate::middleware::RequestAuth>()
        .map(|auth| auth.permissions.clone())
        .ok_or_else(ApiError::internal)
}

fn kind_for(perms: &PermissionSet, raw: &str, key: fn(Kind) -> &'static str) -> Result<Kind, ApiError> {
    let kind = Kind::parse(raw).map_err(fail)?;
    if !perms.contains(&PermissionKey::from_static(key(kind))) {
        return Err(ApiError::access_denied());
    }
    Ok(kind)
}

fn list<T: serde::Serialize, C: ToString>(data: Vec<T>, next: Option<C>) -> Json<Value> {
    Json(json!({
        "data": data,
        "meta": { "next_cursor": next.as_ref().map(C::to_string), "has_more": next.is_some() },
    }))
}

async fn finish<T: serde::Serialize>(tx: Tx, out: Result<T, WorkflowError>) -> Reply {
    let out = out.map_err(fail)?;
    commit(tx).await?;
    Ok(Json(json!(out)))
}

// ---- Upload ----

/// A CSV upload streamed to disk by the request pipeline.
#[derive(Clone)]
pub(crate) struct Staged(Arc<Mutex<Option<(CsvDraft, String)>>>);

const MAX_PART_HEADERS: usize = 8 * 1024;

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let first = needle[0];
    let mut from = 0;
    while from + needle.len() <= haystack.len() {
        let at = from + haystack[from..=haystack.len() - needle.len()].iter().position(|b| *b == first)?;
        if &haystack[at..at + needle.len()] == needle {
            return Some(at);
        }
        from = at + 1;
    }
    None
}

fn param<'a>(disposition: &'a str, key: &str) -> Option<&'a str> {
    disposition.split(';').find_map(|part| {
        let (name, value) = part.trim().split_once('=')?;
        name.trim().eq_ignore_ascii_case(key).then(|| value.trim().trim_matches('"'))
    })
}

enum Stage {
    Start,
    Headers,
    Content { file: bool },
    Done,
}

/// Stream a multipart upload into a CSV draft. Returns the staged file and a digest of the body.
pub(crate) async fn stage(state: &AppState, store: Uuid, headers: &HeaderMap, body: Body, limit: usize) -> Result<(Staged, Vec<u8>), ApiError> {
    let content_type = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let boundary = param(content_type, "boundary")
        .filter(|b| !b.is_empty() && b.len() <= 200)
        .ok_or_else(|| ApiError::validation().with_field("file", "must be a multipart upload"))?;
    let declared = headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<usize>().ok());
    if declared.is_some_and(|n| n > limit) {
        return Err(ApiError::request_too_large());
    }
    let delimiter = format!("\r\n--{boundary}").into_bytes();
    let ctx = ecom_kernel::TenantContext::new(store, "staff");
    let mut draft = state.kernel.ports.file.csv_draft(&ctx, CSV_IMPORT_MAX_BYTES).map_err(fail)?;
    let mut hasher = sha2::Sha256::new();
    let mut stream = body.into_data_stream();
    // A leading CRLF lets the first boundary match the same delimiter as the rest.
    let mut buf = b"\r\n".to_vec();
    let mut stage = Stage::Start;
    let mut filename: Option<String> = None;
    let mut total = 0usize;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| ApiError::validation())?;
        total += chunk.len();
        if total > limit {
            return Err(ApiError::request_too_large());
        }
        hasher.update(&chunk);
        if matches!(stage, Stage::Done) {
            continue;
        }
        buf.extend_from_slice(&chunk);
        loop {
            match stage {
                Stage::Start => {
                    let Some(at) = find(&buf, &delimiter) else {
                        if buf.len() > MAX_PART_HEADERS {
                            return Err(ApiError::validation());
                        }
                        break;
                    };
                    buf.drain(..at + delimiter.len());
                    stage = Stage::Headers;
                }
                Stage::Headers => {
                    if buf.len() < 2 {
                        break;
                    }
                    if buf.starts_with(b"--") {
                        stage = Stage::Done;
                        break;
                    }
                    let Some(end) = find(&buf, b"\r\n\r\n") else {
                        if buf.len() > MAX_PART_HEADERS {
                            return Err(ApiError::validation());
                        }
                        break;
                    };
                    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                    buf.drain(..end + 4);
                    let line = |name: &str| {
                        head.lines().find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_string())
                        })
                    };
                    let disposition = line("content-disposition").unwrap_or_default();
                    let file = param(&disposition, "name") == Some("file");
                    if file {
                        if filename.is_some() {
                            return Err(ApiError::validation().with_field("file", "send one file"));
                        }
                        let name = param(&disposition, "filename").unwrap_or_default().trim().to_string();
                        let kind = line("content-type").unwrap_or_default().split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
                        let accepted = matches!(
                            kind.as_str(),
                            "" | "text/csv" | "text/plain" | "application/csv" | "application/vnd.ms-excel" | "application/octet-stream"
                        );
                        if !accepted || !name.to_ascii_lowercase().ends_with(".csv") {
                            return Err(fail(WorkflowError::new("invalid_csv", "upload a .csv file")));
                        }
                        filename = Some(name);
                    }
                    stage = Stage::Content { file };
                }
                Stage::Content { file } => {
                    let (take, ended) = match find(&buf, &delimiter) {
                        Some(at) => (at, true),
                        None => (buf.len().saturating_sub(delimiter.len() - 1), false),
                    };
                    if file {
                        draft.write(&buf[..take]).map_err(fail)?;
                    }
                    if !ended {
                        buf.drain(..take);
                        break;
                    }
                    buf.drain(..take + delimiter.len());
                    stage = Stage::Headers;
                }
                Stage::Done => break,
            }
        }
    }
    let filename = filename
        .filter(|_| matches!(stage, Stage::Done))
        .ok_or_else(|| ApiError::validation().with_field("file", "is required"))?;
    Ok((Staged(Arc::new(Mutex::new(Some((draft, filename))))), hasher.finalize().to_vec()))
}

#[utoipa::path(post, path = "/api/v1/admin/imports/upload", request_body(content = String, content_type = "multipart/form-data", description = "Multipart part `file` holding a CSV of up to 100 MiB"), responses((status = 201, description = "CSV uploaded")), tag = "admin")]
pub async fn imports_upload(State(state): State<AppState>, req: Request) -> Result<(StatusCode, Json<Value>), ApiError> {
    let staged = req.extensions().get::<Staged>().cloned().ok_or_else(ApiError::internal)?;
    let (draft, filename) = staged.0.lock().map_err(|_| ApiError::internal())?.take().ok_or_else(ApiError::internal)?;
    csv::check_upload(draft.path()).map_err(fail)?;
    let mut tx = write(&state, req).await?;
    let file = csv::store_upload(&mut tx, &state.kernel.ports, draft, &filename).await.map_err(fail)?;
    commit(tx).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": file.id,
            "file_id": file.id,
            "filename": file.filename,
            "content_type": file.content_type,
            "byte_size": file.byte_size,
        })),
    ))
}

// ---- Imports ----

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportBody {
    /// `products` or `customers`.
    pub kind: String,
    /// The id `POST /imports/upload` returned.
    #[schema(value_type = String)]
    pub file_id: Uuid,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MappingBody {
    pub schema_field: String,
    /// A header of the file, or null to leave the field unmapped.
    pub file_column: Option<String>,
}

#[derive(Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CompleteMappingBody {
    #[serde(default)]
    pub mappings: Vec<MappingBody>,
}

#[utoipa::path(get, path = "/api/v1/admin/imports", params(("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Imports of the kinds the caller may write")), tag = "admin")]
pub async fn imports_index(State(state): State<AppState>, req: Request) -> Reply {
    let perms = permissions(&req)?;
    let paging = Params::of(&req).paging()?;
    let tx = read(&state, req).await?;
    let (data, next) = csv::list_imports(&tx, &state.kernel.ports, &perms, paging.cursor, paging.limit).await.map_err(fail)?;
    commit(tx).await?;
    Ok(list(data, next))
}

#[utoipa::path(post, path = "/api/v1/admin/imports", request_body = ImportBody, responses((status = 201, description = "Import awaiting mapping")), tag = "admin")]
pub async fn imports_create(State(state): State<AppState>, req: Request) -> Result<(StatusCode, Json<Value>), ApiError> {
    let perms = permissions(&req)?;
    let ctx = admin_tenant(&req)?;
    let claim = req.extensions().get::<crate::idempotency::IdempotencyClaim>().map(|c| c.id);
    let bytes = axum::body::to_bytes(req.into_body(), crate::routing::DEFAULT_BODY_LIMIT).await.map_err(|_| ApiError::validation())?;
    let input: ImportBody = serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?;
    let kind = kind_for(&perms, &input.kind, Kind::write_key)?;
    let ports = &state.kernel.ports;
    let preview = csv::preview(&state.db, ports, &ctx, input.file_id).await.map_err(fail)?;
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    if let Some(claim) = claim {
        crate::idempotency::mark_committed(&tx, claim).await?;
    }
    let out = csv::create_import(&mut tx, ports, &perms, kind, preview).await;
    Ok((StatusCode::CREATED, finish(tx, out).await?))
}

#[utoipa::path(get, path = "/api/v1/admin/imports/template", params(("kind" = String, Query)), responses((status = 200, description = "Signed template URL and its expiry")), tag = "admin")]
pub async fn imports_template(State(state): State<AppState>, req: Request) -> Reply {
    let perms = permissions(&req)?;
    let ctx = admin_tenant(&req)?;
    let params = Params::of(&req);
    drop(req);
    let kind = kind_for(&perms, params.get("kind").unwrap_or_default(), Kind::write_key)?;
    let file = csv::template(&state.db, &state.kernel.ports, &ctx, &perms, kind).await.map_err(fail)?;
    Ok(Json(crate::files::private_download(&state, ctx.store_id(), file.id)))
}

#[utoipa::path(get, path = "/api/v1/admin/imports/{id}", responses((status = 200, description = "Import with mappings and counts")), tag = "admin")]
pub async fn imports_show(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let perms = permissions(&req)?;
    let tx = read(&state, req).await?;
    let out = csv::show_import(&tx, &state.kernel.ports, &perms, id).await;
    finish(tx, out).await
}

#[utoipa::path(post, path = "/api/v1/admin/imports/{id}/complete_mapping", request_body = CompleteMappingBody, responses((status = 200, description = "Import queued")), tag = "admin")]
pub async fn imports_complete_mapping(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let perms = permissions(&req)?;
    let (mut tx, input): (Tx, CompleteMappingBody) = write_optional(&state, req).await?;
    let changes = input.mappings.into_iter().map(|m| Mapping { schema_field: m.schema_field, file_column: m.file_column }).collect();
    let out = csv::complete_mapping(&mut tx, &state.kernel.ports, &perms, id, changes).await;
    finish(tx, out).await
}

#[utoipa::path(get, path = "/api/v1/admin/imports/{id}/rows", params(("filter[status][eq]" = Option<String>, Query), ("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Import rows")), tag = "admin")]
pub async fn imports_rows(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let perms = permissions(&req)?;
    let params = Params::of(&req);
    let after = match params.get("cursor") {
        Some(raw) => raw.parse::<i32>().ok().filter(|n| *n >= 0).ok_or_else(|| ApiError::validation().with_field("cursor", "is invalid"))?,
        None => 0,
    };
    let limit = match params.get("limit") {
        Some(raw) => raw.parse::<i32>().ok().filter(|n| (1..=100).contains(n)).ok_or_else(|| ApiError::validation().with_field("limit", "must be 1 to 100"))?,
        None => 25,
    };
    let tx = read(&state, req).await?;
    let (data, next) = csv::list_rows(&tx, &perms, id, params.get("filter[status][eq]"), after, limit).await.map_err(fail)?;
    commit(tx).await?;
    Ok(list(data, next))
}

#[utoipa::path(post, path = "/api/v1/admin/imports/{id}/retry_failed_rows", responses((status = 200, description = "Failed rows queued again")), tag = "admin")]
pub async fn imports_retry(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let perms = permissions(&req)?;
    let mut tx = write(&state, req).await?;
    let out = csv::retry_failed_rows(&mut tx, &state.kernel.ports, &perms, id).await;
    finish(tx, out).await
}

#[utoipa::path(delete, path = "/api/v1/admin/imports/{id}", responses((status = 204, description = "Import deleted")), tag = "admin")]
pub async fn imports_destroy(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Result<StatusCode, ApiError> {
    let perms = permissions(&req)?;
    let mut tx = write(&state, req).await?;
    let path = csv::delete_import(&mut tx, &state.kernel.ports, &perms, id).await.map_err(fail)?;
    commit(tx).await?;
    let _ = std::fs::remove_file(path);
    Ok(StatusCode::NO_CONTENT)
}

// ---- Exports ----

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ExportFilter {
    /// `search`.
    pub field: String,
    /// `contains`.
    pub op: String,
    pub value: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ExportBody {
    /// `products` or `customers`.
    pub kind: String,
    /// The current list filters.
    #[serde(default)]
    pub filters: Vec<ExportFilter>,
}

fn export_json(state: &AppState, store: Uuid, export: &Export) -> Value {
    let mut out = json!(export);
    let link = match export.file_id {
        Some(file) if export.status == "completed" => crate::files::private_download(state, store, file),
        _ => json!({"url": null, "expires_at": null}),
    };
    out["url"] = link["url"].clone();
    out["expires_at"] = link["expires_at"].clone();
    out
}

#[utoipa::path(get, path = "/api/v1/admin/exports", params(("cursor" = Option<String>, Query), ("limit" = Option<i32>, Query)), responses((status = 200, description = "Exports of the kinds the caller may read")), tag = "admin")]
pub async fn exports_index(State(state): State<AppState>, req: Request) -> Reply {
    let perms = permissions(&req)?;
    let paging = Params::of(&req).paging()?;
    let tx = read(&state, req).await?;
    let store = tx.store_id();
    let (data, next) = csv::list_exports(&tx, &state.kernel.ports, &perms, paging.cursor, paging.limit).await.map_err(fail)?;
    commit(tx).await?;
    Ok(list(data.iter().map(|e| export_json(&state, store, e)).collect(), next))
}

#[utoipa::path(post, path = "/api/v1/admin/exports", request_body = ExportBody, responses((status = 201, description = "Export queued")), tag = "admin")]
pub async fn exports_create(State(state): State<AppState>, req: Request) -> Result<(StatusCode, Json<Value>), ApiError> {
    let perms = permissions(&req)?;
    let (mut tx, input): (Tx, ExportBody) = write_with(&state, req).await?;
    let kind = kind_for(&perms, &input.kind, Kind::read_key)?;
    let search = match input.filters.as_slice() {
        [] => "",
        [f] if f.field == "search" && f.op == "contains" => f.value.as_str(),
        _ => return Err(ApiError::validation().with_field("filters", "only one search contains filter is supported")),
    };
    let store = tx.store_id();
    let export = csv::create_export(&mut tx, &perms, kind, search).await.map_err(fail)?;
    commit(tx).await?;
    Ok((StatusCode::CREATED, Json(export_json(&state, store, &export))))
}

#[utoipa::path(get, path = "/api/v1/admin/exports/{id}", responses((status = 200, description = "Export status and, once completed, its signed download URL")), tag = "admin")]
pub async fn exports_show(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Reply {
    let perms = permissions(&req)?;
    let tx = read(&state, req).await?;
    let store = tx.store_id();
    let export = csv::show_export(&tx, &state.kernel.ports, &perms, id).await.map_err(fail)?;
    commit(tx).await?;
    Ok(Json(export_json(&state, store, &export)))
}

#[utoipa::path(delete, path = "/api/v1/admin/exports/{id}", responses((status = 204, description = "Export deleted")), tag = "admin")]
pub async fn exports_destroy(State(state): State<AppState>, Path(id): Path<Uuid>, req: Request) -> Result<StatusCode, ApiError> {
    let perms = permissions(&req)?;
    let mut tx = write(&state, req).await?;
    let path = csv::delete_export(&mut tx, &state.kernel.ports, &perms, id).await.map_err(fail)?;
    commit(tx).await?;
    if let Some(path) = path {
        let _ = std::fs::remove_file(path);
    }
    Ok(StatusCode::NO_CONTENT)
}
