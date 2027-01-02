//! Local-disk FilePort. Renditions wait; originals are enough for this slice.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use sea_orm::{ConnectionTrait, Statement};
use uuid::Uuid;

use crate::ports::dto::{FileInfo, FileMeta, WorkflowError};
use crate::ports::FilePort;
use crate::tx::{Db, Tx};
use crate::TenantContext;

const MAX_BYTES: u64 = 10 * 1024 * 1024;
/// The largest private file an upload accepts.
pub const PRIVATE_MAX_BYTES: u64 = 20 * 1024 * 1024;
/// Digital assets stay at the previous private cap.
pub const DIGITAL_MAX_BYTES: u64 = 6 * 1024 * 1024;
/// Seconds a signed private file URL stays valid.
pub const PRIVATE_URL_TTL: i64 = 300;
/// The largest CSV an import upload accepts.
pub const CSV_IMPORT_MAX_BYTES: u64 = 100 * 1024 * 1024;
/// The largest CSV an export writes.
pub const CSV_EXPORT_MAX_BYTES: u64 = 5 * 1024 * 1024 * 1024;

/// A CSV being written to disk. Dropping it before it is stored removes it.
pub struct CsvDraft {
    path: PathBuf,
    file: Option<std::fs::File>,
    size: u64,
    limit: u64,
    keep: bool,
}

impl CsvDraft {
    fn create(path: PathBuf, limit: u64) -> Result<Self, WorkflowError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(io_err)?;
        }
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).map_err(io_err)?;
        Ok(Self { path, file: Some(file), size: 0, limit, keep: false })
    }

    /// Continue writing a draft left by an earlier run of the same work.
    fn reopen(path: PathBuf, limit: u64) -> Result<Self, WorkflowError> {
        let file = std::fs::OpenOptions::new().append(true).open(&path).map_err(io_err)?;
        let size = file.metadata().map_err(io_err)?.len();
        Ok(Self { path, file: Some(file), size, limit, keep: false })
    }

    /// Leave the draft on disk when it is dropped, so later work can continue it.
    pub fn keep(&mut self) {
        self.keep = true;
    }

    /// Drop everything written past `bytes`, and keep appending from there.
    pub fn truncate(&mut self, bytes: u64) -> Result<(), WorkflowError> {
        let file = self.file.as_mut().ok_or_else(|| WorkflowError::new("internal_error", "draft is closed"))?;
        file.set_len(bytes).map_err(io_err)?;
        self.size = bytes;
        Ok(())
    }

    /// Flush what was written, so a kept draft holds every byte written so far.
    pub fn sync(&mut self) -> Result<(), WorkflowError> {
        match self.file.as_mut() {
            Some(file) => file.sync_all().map_err(io_err),
            None => Ok(()),
        }
    }

    pub fn write(&mut self, bytes: &[u8]) -> Result<(), WorkflowError> {
        self.size += bytes.len() as u64;
        if self.size > self.limit {
            return Err(WorkflowError::new("file_too_large", "file is too large"));
        }
        let file = self.file.as_mut().ok_or_else(|| WorkflowError::new("internal_error", "draft is closed"))?;
        std::io::Write::write_all(file, bytes).map_err(io_err)
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for CsvDraft {
    fn drop(&mut self) {
        self.file = None;
        if !self.keep {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn io_err(err: std::io::Error) -> WorkflowError {
    WorkflowError::new("internal_error", err.to_string())
}

/// What a stored CSV file is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CsvUse {
    Import,
    Export,
    Template,
}

impl CsvUse {
    fn tag(self) -> &'static str {
        match self {
            CsvUse::Import => "import",
            CsvUse::Export => "export",
            CsvUse::Template => "template",
        }
    }

    pub fn of(storage_key: &str) -> Option<Self> {
        if !is_csv(storage_key) {
            return None;
        }
        let tag = storage_key.rsplit('/').next()?.split('-').next()?;
        [CsvUse::Import, CsvUse::Export, CsvUse::Template].into_iter().find(|u| u.tag() == tag)
    }
}

/// CSV files live under their own key segment, apart from downloadable media.
fn is_csv(storage_key: &str) -> bool {
    storage_key.split('/').nth(1) == Some("csv")
}

#[derive(Clone)]
pub struct LocalFiles {
    db: Db,
    root: PathBuf,
}

impl LocalFiles {
    pub fn new(db: Db, root: impl Into<PathBuf>) -> Self {
        Self {
            db,
            root: root.into(),
        }
    }

    fn path_for(&self, storage_key: &str) -> PathBuf {
        self.root.join(storage_key)
    }

    async fn store(
        &self,
        tenant: &TenantContext,
        bytes: &[u8],
        filename: &str,
        content_type: &str,
        visibility: &'static str,
    ) -> Result<FileInfo, WorkflowError> {
        let id = Uuid::now_v7();
        let now = chrono_stamp();
        let storage_key = format!("{}/{}/{}", tenant.store_id(), &now[..7], id);
        let path = self.path_for(&storage_key);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        }
        std::fs::write(&path, bytes).map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;

        let tx = self
            .db
            .begin(tenant)
            .await
            .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        let filename = sanitize_filename(filename);
        let sql = match tx.dialect() {
            ecom_db::Dialect::Postgres => format!(
                "INSERT INTO files (id, store_id, visibility, storage_key, filename, content_type, \
                 byte_size, status, metadata, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, '{visibility}', $3, $4, $5, $6, 'ready', '{{}}'::jsonb, now(), now())"
            ),
            ecom_db::Dialect::Sqlite => format!(
                "INSERT INTO files (id, store_id, visibility, storage_key, filename, content_type, \
                 byte_size, status, metadata, created_at, updated_at) \
                 VALUES (?, ?, '{visibility}', ?, ?, ?, ?, 'ready', '{{}}', datetime('now'), datetime('now'))"
            ),
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                sql,
                [
                    uuid_val(tx.dialect(), id),
                    uuid_val(tx.dialect(), tenant.store_id()),
                    storage_key.clone().into(),
                    filename.clone().into(),
                    content_type.to_string().into(),
                    (bytes.len() as i64).into(),
                ],
            ))
            .await
            .map_err(db_err)?;
        tx.commit()
            .await
            .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        Ok(FileInfo {
            id,
            filename,
            content_type: content_type.to_string(),
            byte_size: bytes.len() as u64,
            storage_key,
        })
    }
}

fn sniff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn backend(dialect: ecom_db::Dialect) -> sea_orm::DatabaseBackend {
    match dialect {
        ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
    }
}

fn uuid_val(dialect: ecom_db::Dialect, id: Uuid) -> sea_orm::Value {
    match dialect {
        ecom_db::Dialect::Postgres => id.to_string().into(),
        ecom_db::Dialect::Sqlite => id.as_bytes().to_vec().into(),
    }
}

fn parse_uuid(dialect: ecom_db::Dialect, row: &sea_orm::QueryResult, col: &str) -> Result<Uuid, WorkflowError> {
    match dialect {
        ecom_db::Dialect::Postgres => {
            if let Ok(id) = row.try_get::<Uuid>("", col) {
                return Ok(id);
            }
            let raw: String = row.try_get("", col).map_err(db_err)?;
            Uuid::parse_str(&raw).map_err(|e| WorkflowError::new("internal_error", e.to_string()))
        }
        ecom_db::Dialect::Sqlite => {
            let raw: Vec<u8> = row.try_get("", col).map_err(db_err)?;
            Uuid::from_slice(&raw).map_err(|e| WorkflowError::new("internal_error", e.to_string()))
        }
    }
}

fn db_err(err: sea_orm::DbErr) -> WorkflowError {
    WorkflowError::new("internal_error", err.to_string())
}

fn file_from_row(dialect: ecom_db::Dialect, row: &sea_orm::QueryResult) -> Result<(FileInfo, String, String), WorkflowError> {
    let id = parse_uuid(dialect, row, "id")?;
    let filename: String = row.try_get("", "filename").map_err(db_err)?;
    let content_type: String = row.try_get("", "content_type").map_err(db_err)?;
    let byte_size: i64 = row.try_get("", "byte_size").map_err(db_err)?;
    let storage_key: String = row.try_get("", "storage_key").map_err(db_err)?;
    let status: String = row.try_get("", "status").map_err(db_err)?;
    Ok((
        FileInfo {
            id,
            filename,
            content_type,
            byte_size: byte_size as u64,
            storage_key: storage_key.clone(),
        },
        storage_key,
        status,
    ))
}

async fn load_file(tx: &Tx, id: Uuid) -> Result<(FileInfo, String, String), WorkflowError> {
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT id, filename, content_type, byte_size, storage_key, status \
             FROM files WHERE store_id = $1::uuid AND id = $2::uuid AND deleted_at IS NULL"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT id, filename, content_type, byte_size, storage_key, status \
             FROM files WHERE store_id = ? AND id = ? AND deleted_at IS NULL"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [uuid_val(tx.dialect(), tx.store_id()), uuid_val(tx.dialect(), id)],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("not_found", "file was not found"))?;
    file_from_row(tx.dialect(), &row)
}

const IMAGE_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

async fn public_ready(tx: &Tx, id: Uuid) -> Result<bool, WorkflowError> {
    ready_as(tx, id, "public").await
}

async fn ready_as(tx: &Tx, id: Uuid, visibility: &'static str) -> Result<bool, WorkflowError> {
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => format!(
            "SELECT id FROM files WHERE store_id = $1::uuid AND id = $2::uuid \
             AND deleted_at IS NULL AND visibility = '{visibility}' AND status = 'ready'"
        ),
        ecom_db::Dialect::Sqlite => format!(
            "SELECT id FROM files WHERE store_id = ? AND id = ? \
             AND deleted_at IS NULL AND visibility = '{visibility}' AND status = 'ready'"
        ),
    };
    let values = [uuid_val(tx.dialect(), tx.store_id()), uuid_val(tx.dialect(), id)];
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(backend(tx.dialect()), sql, values))
        .await
        .map_err(db_err)?;
    Ok(row.is_some())
}

#[async_trait::async_trait]
impl FilePort for LocalFiles {
    async fn put(
        &self,
        tenant: &TenantContext,
        bytes: &[u8],
        meta: FileMeta,
    ) -> Result<FileInfo, WorkflowError> {
        if bytes.len() as u64 > MAX_BYTES {
            return Err(WorkflowError::new("file_too_large", "file is too large"));
        }
        let sniffed = sniff(bytes).ok_or_else(|| {
            WorkflowError::new("unsupported_file_type", "file type is not an accepted image")
        })?;
        if !meta.content_type.is_empty()
            && meta.content_type != sniffed
            && meta.content_type != "application/octet-stream"
        {
            return Err(WorkflowError::new(
                "unsupported_file_type",
                "declared content type does not match the file bytes",
            ));
        }
        self.store(tenant, bytes, &meta.filename, sniffed, "public").await
    }

    async fn put_private(
        &self,
        tenant: &TenantContext,
        bytes: &[u8],
        meta: FileMeta,
    ) -> Result<FileInfo, WorkflowError> {
        if bytes.len() as u64 > PRIVATE_MAX_BYTES {
            return Err(WorkflowError::new("file_too_large", "file is too large"));
        }
        if bytes.is_empty() {
            return Err(WorkflowError::new("validation_error", "file is empty"));
        }
        let content_type = private_type(&meta.content_type)?;
        self.store(tenant, bytes, &meta.filename, &content_type, "private").await
    }

    async fn claim_private(&self, tx: &mut Tx, id: Uuid) -> Result<FileInfo, WorkflowError> {
        let (info, _, status) = load_file(tx, id).await.map_err(|err| match err.code {
            "not_found" => WorkflowError::new("upload_not_found", "file was not found"),
            _ => err,
        })?;
        if status != "ready" {
            return Err(WorkflowError::new("validation_error", "file is not ready"));
        }
        if is_csv(&info.storage_key) {
            return Err(WorkflowError::new("upload_not_found", "file was not found"));
        }
        if !ready_as(tx, id, "private").await? {
            return Err(WorkflowError::new("attachment_must_be_private", "file is not private"));
        }
        attach(tx, id).await?;
        Ok(info)
    }

    async fn open_private(&self, tenant: &TenantContext, id: Uuid) -> Result<(FileInfo, Vec<u8>), WorkflowError> {
        let missing = || WorkflowError::new("not_found", "file was not found");
        let tx = self
            .db
            .begin_read(tenant)
            .await
            .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        if !ready_as(&tx, id, "private").await? {
            return Err(missing());
        }
        let (info, stored, _) = load_file(&tx, id).await?;
        tx.rollback()
            .await
            .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        if is_csv(&stored) {
            return Err(missing());
        }
        let bytes = std::fs::read(self.path_for(&stored)).map_err(|_| missing())?;
        if bytes.len() as u64 != info.byte_size {
            return Err(missing());
        }
        Ok((info, bytes))
    }

    fn csv_draft(&self, tenant: &TenantContext, limit: u64) -> Result<CsvDraft, WorkflowError> {
        let key = format!("{}/csv/{}.part", tenant.store_id(), Uuid::now_v7());
        CsvDraft::create(self.path_for(&key), limit)
    }

    fn csv_draft_named(&self, tenant: &TenantContext, name: &str, limit: u64) -> Result<CsvDraft, WorkflowError> {
        let path = self.path_for(&format!("{}/csv/{name}.part", tenant.store_id()));
        if path.exists() { CsvDraft::reopen(path, limit) } else { CsvDraft::create(path, limit) }
    }

    fn csv_draft_path(&self, tenant: &TenantContext, name: &str) -> PathBuf {
        self.path_for(&format!("{}/csv/{name}.part", tenant.store_id()))
    }

    async fn abandoned_csv(&self, tx: &Tx, before: i64) -> Result<Vec<Uuid>, WorkflowError> {
        let dialect = tx.dialect();
        let sql = match dialect {
            ecom_db::Dialect::Postgres => {
                "SELECT id FROM files WHERE store_id = $1::uuid AND storage_key LIKE $2 AND attached_at IS NULL \
                 AND deleted_at IS NULL AND created_at < to_timestamp($3::bigint) ORDER BY id LIMIT 500"
            }
            ecom_db::Dialect::Sqlite => {
                "SELECT id FROM files WHERE store_id = ? AND storage_key LIKE ? AND attached_at IS NULL \
                 AND deleted_at IS NULL AND created_at < datetime(?, 'unixepoch') ORDER BY id LIMIT 500"
            }
        };
        let prefix = format!("{}/csv/import-%", tx.store_id());
        let rows = tx
            .conn()
            .query_all_raw(Statement::from_sql_and_values(
                backend(dialect),
                sql,
                [
                    uuid_val(dialect, tx.store_id()),
                    prefix.into(),
                    match dialect {
                        ecom_db::Dialect::Postgres => before.to_string().into(),
                        ecom_db::Dialect::Sqlite => before.into(),
                    },
                ],
            ))
            .await
            .map_err(db_err)?;
        rows.iter().map(|row| parse_uuid(dialect, row, "id")).collect()
    }

    async fn put_csv(&self, tx: &mut Tx, mut draft: CsvDraft, filename: &str, purpose: CsvUse) -> Result<FileInfo, WorkflowError> {
        if draft.size == 0 {
            return Err(WorkflowError::new("invalid_csv", "file is empty"));
        }
        let id = Uuid::now_v7();
        let storage_key = format!("{}/csv/{}-{id}", tx.store_id(), purpose.tag());
        let filename = sanitize_filename(filename);
        let dialect = tx.dialect();
        let sql = match dialect {
            ecom_db::Dialect::Postgres => {
                "INSERT INTO files (id, store_id, visibility, storage_key, filename, content_type, \
                 byte_size, status, metadata, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, 'private', $3, $4, 'text/csv', $5, 'ready', '{}'::jsonb, now(), now())"
            }
            ecom_db::Dialect::Sqlite => {
                "INSERT INTO files (id, store_id, visibility, storage_key, filename, content_type, \
                 byte_size, status, metadata, created_at, updated_at) \
                 VALUES (?, ?, 'private', ?, ?, 'text/csv', ?, 'ready', '{}', datetime('now'), datetime('now'))"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(dialect),
                sql,
                [
                    uuid_val(dialect, id),
                    uuid_val(dialect, tx.store_id()),
                    storage_key.clone().into(),
                    filename.clone().into(),
                    (draft.size as i64).into(),
                ],
            ))
            .await
            .map_err(db_err)?;
        draft.file = None;
        std::fs::rename(&draft.path, self.path_for(&storage_key)).map_err(io_err)?;
        Ok(FileInfo { id, filename, content_type: "text/csv".into(), byte_size: draft.size, storage_key })
    }

    async fn csv_file(&self, tx: &Tx, id: Uuid) -> Result<(FileInfo, PathBuf), WorkflowError> {
        let (info, stored, status) = load_file(tx, id).await?;
        if status != "ready" || !is_csv(&stored) || !ready_as(tx, id, "private").await? {
            return Err(WorkflowError::new("not_found", "file was not found"));
        }
        Ok((info, self.path_for(&stored)))
    }

    async fn csv_template(&self, tx: &Tx, filename: &str) -> Result<Option<FileInfo>, WorkflowError> {
        let dialect = tx.dialect();
        let sql = match dialect {
            ecom_db::Dialect::Postgres => {
                "SELECT id, filename, content_type, byte_size, storage_key, status FROM files \
                 WHERE store_id = $1::uuid AND filename = $2 AND storage_key LIKE $3 AND deleted_at IS NULL LIMIT 1"
            }
            ecom_db::Dialect::Sqlite => {
                "SELECT id, filename, content_type, byte_size, storage_key, status FROM files \
                 WHERE store_id = ? AND filename = ? AND storage_key LIKE ? AND deleted_at IS NULL LIMIT 1"
            }
        };
        let prefix = format!("{}/csv/template-%", tx.store_id());
        let row = tx
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                backend(dialect),
                sql,
                [uuid_val(dialect, tx.store_id()), sanitize_filename(filename).into(), prefix.into()],
            ))
            .await
            .map_err(db_err)?;
        row.map(|row| file_from_row(dialect, &row).map(|(info, _, _)| info)).transpose()
    }

    async fn claim_csv(&self, tx: &mut Tx, id: Uuid) -> Result<FileInfo, WorkflowError> {
        let (info, _) = self.csv_file(tx, id).await?;
        attach(tx, id).await?;
        Ok(info)
    }

    async fn remove(&self, tx: &mut Tx, id: Uuid) -> Result<PathBuf, WorkflowError> {
        let (_, storage_key, _) = load_file(tx, id).await?;
        let dialect = tx.dialect();
        let sql = match dialect {
            ecom_db::Dialect::Postgres => {
                "UPDATE files SET deleted_at = now(), updated_at = now() WHERE store_id = $1::uuid AND id = $2::uuid AND deleted_at IS NULL"
            }
            ecom_db::Dialect::Sqlite => {
                "UPDATE files SET deleted_at = datetime('now'), updated_at = datetime('now') WHERE store_id = ? AND id = ? AND deleted_at IS NULL"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(dialect),
                sql,
                [uuid_val(dialect, tx.store_id()), uuid_val(dialect, id)],
            ))
            .await
            .map_err(db_err)?;
        Ok(self.path_for(&storage_key))
    }

    async fn remove_csv(&self, tx: &mut Tx, id: Uuid) -> Result<PathBuf, WorkflowError> {
        let (_, path) = self.csv_file(tx, id).await?;
        let dialect = tx.dialect();
        let sql = match dialect {
            ecom_db::Dialect::Postgres => {
                "UPDATE files SET deleted_at = now(), updated_at = now() WHERE store_id = $1::uuid AND id = $2::uuid"
            }
            ecom_db::Dialect::Sqlite => {
                "UPDATE files SET deleted_at = datetime('now'), updated_at = datetime('now') WHERE store_id = ? AND id = ?"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(dialect),
                sql,
                [uuid_val(dialect, tx.store_id()), uuid_val(dialect, id)],
            ))
            .await
            .map_err(db_err)?;
        Ok(path)
    }

    async fn get_many(&self, tx: &Tx, ids: &[Uuid]) -> Result<HashMap<Uuid, FileInfo>, WorkflowError> {
        let dialect = tx.dialect();
        let param = |n: usize| match dialect {
            ecom_db::Dialect::Postgres => format!("${n}::uuid"),
            ecom_db::Dialect::Sqlite => format!("?{n}"),
        };
        let mut out = HashMap::new();
        for chunk in ids.chunks(500) {
            let list = (2..chunk.len() + 2).map(param).collect::<Vec<_>>().join(", ");
            let sql = format!(
                "SELECT id, filename, content_type, byte_size, storage_key, status \
                 FROM files WHERE store_id = {} AND id IN ({list}) AND deleted_at IS NULL",
                param(1)
            );
            let values: Vec<sea_orm::Value> = std::iter::once(tx.store_id())
                .chain(chunk.iter().copied())
                .map(|id| uuid_val(dialect, id))
                .collect();
            let rows = tx
                .conn()
                .query_all_raw(Statement::from_sql_and_values(backend(dialect), sql, values))
                .await
                .map_err(db_err)?;
            for row in rows {
                let (info, _, _) = file_from_row(dialect, &row)?;
                out.insert(info.id, info);
            }
        }
        Ok(out)
    }

    async fn open_public(&self, storage_key: &str) -> Result<(FileInfo, Vec<u8>), WorkflowError> {
        let missing = || WorkflowError::new("not_found", "file was not found");
        let segments: Vec<&str> = storage_key.split('/').collect();
        let [store, month, file] = segments[..] else {
            return Err(missing());
        };
        let canonical = |raw: &str| Uuid::parse_str(raw).ok().filter(|id| id.to_string() == raw);
        let (Some(store), Some(file)) = (canonical(store), canonical(file)) else {
            return Err(missing());
        };
        let month_ok = month.len() == 7
            && month
                .bytes()
                .enumerate()
                .all(|(i, b)| if i == 4 { b == b'-' } else { b.is_ascii_digit() });
        if !month_ok {
            return Err(missing());
        }
        let tx = self
            .db
            .begin_read(&TenantContext::new(store, "public:files"))
            .await
            .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        let public = public_ready(&tx, file).await?;
        let (info, stored, _) = load_file(&tx, file).await?;
        tx.rollback()
            .await
            .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        if !public || stored != storage_key || !IMAGE_TYPES.contains(&info.content_type.as_str()) {
            return Err(missing());
        }
        let bytes = std::fs::read(self.path_for(&stored)).map_err(|_| missing())?;
        if sniff(&bytes) != Some(info.content_type.as_str()) {
            return Err(missing());
        }
        Ok((info, bytes))
    }

    async fn verify(&self, tenant: &TenantContext, id: Uuid) -> Result<FileInfo, WorkflowError> {
        let tx = self
            .db
            .begin_read(tenant)
            .await
            .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        let (info, storage_key, status) = load_file(&tx, id).await?;
        tx.rollback()
            .await
            .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        if is_csv(&storage_key) {
            return Err(WorkflowError::new("not_found", "file was not found"));
        }
        if status != "ready" {
            return Err(WorkflowError::new("validation_error", "file is not ready"));
        }
        let path = self.path_for(&storage_key);
        let bytes = std::fs::read(&path)
            .map_err(|_| WorkflowError::new("not_found", "file bytes were not found"))?;
        if bytes.len() as u64 != info.byte_size || bytes.len() as u64 > MAX_BYTES {
            return Err(WorkflowError::new("validation_error", "file size does not match"));
        }
        let sniffed = sniff(&bytes).ok_or_else(|| {
            WorkflowError::new("unsupported_file_type", "file type is not an accepted image")
        })?;
        if sniffed != info.content_type {
            return Err(WorkflowError::new(
                "unsupported_file_type",
                "stored content type does not match the file bytes",
            ));
        }
        Ok(info)
    }

    async fn claim(&self, tx: &mut Tx, id: Uuid) -> Result<FileInfo, WorkflowError> {
        let (info, _, status) = load_file(tx, id).await?;
        if status != "ready" {
            return Err(WorkflowError::new("validation_error", "file is not ready"));
        }
        if !public_ready(tx, id).await? {
            return Err(WorkflowError::new("validation_error", "file is not public"));
        }
        attach(tx, id).await?;
        Ok(info)
    }
}

async fn attach(tx: &Tx, id: Uuid) -> Result<(), WorkflowError> {
        let sql = match tx.dialect() {
            ecom_db::Dialect::Postgres => {
                "UPDATE files SET attached_at = COALESCE(attached_at, now()), updated_at = now() \
                 WHERE store_id = $1::uuid AND id = $2::uuid AND deleted_at IS NULL"
            }
            ecom_db::Dialect::Sqlite => {
                "UPDATE files SET attached_at = COALESCE(attached_at, datetime('now')), \
                 updated_at = datetime('now') WHERE store_id = ? AND id = ? AND deleted_at IS NULL"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                sql,
                [uuid_val(tx.dialect(), tx.store_id()), uuid_val(tx.dialect(), id)],
            ))
            .await
            .map_err(db_err)?;
        Ok(())
}

fn sanitize_filename(name: &str) -> String {
    let trimmed = name.trim();
    let base = Path::new(trimmed)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("upload");
    let cleaned: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    if cleaned.is_empty() {
        "upload".into()
    } else {
        cleaned
    }
}

fn chrono_stamp() -> String {
    // Storage key only needs a year/month prefix; the file id keeps keys unique.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = secs / 86400;
    let year = 1970 + (days / 365);
    format!("{year:04}-01")
}

/// A declared media type, lowercased and without parameters.
fn private_type(raw: &str) -> Result<String, WorkflowError> {
    let value = raw.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    if value.is_empty() {
        return Ok("application/octet-stream".into());
    }
    let token = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b))
    };
    match value.split_once('/') {
        Some((kind, sub)) if value.len() <= 127 && token(kind) && token(sub) => Ok(value),
        _ => Err(WorkflowError::new("unsupported_file_type", "content type is invalid")),
    }
}

/// HMAC-SHA256 of `parts` under `key`, each part length-prefixed.
pub fn mac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    use hmac::Mac;
    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(key).expect("hmac key");
    for part in parts {
        mac.update(&(part.len() as u64).to_le_bytes());
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether two strings are equal, in time that depends only on their length.
pub fn same(left: &str, right: &str) -> bool {
    left.len() == right.len()
        && left.bytes().zip(right.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

/// `secs` since the epoch as an RFC 3339 UTC timestamp.
pub fn rfc3339(secs: i64) -> String {
    let at = sea_orm::prelude::TimeDateTimeWithTimeZone::from_unix_timestamp(secs)
        .unwrap_or(sea_orm::prelude::TimeDateTimeWithTimeZone::UNIX_EPOCH);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second()
    )
}

/// A token that opens private file `file` of `store` until `expires`.
pub fn private_token(key: &[u8], store: Uuid, file: Uuid, expires: i64) -> String {
    let body = format!("{}.{}.{expires}", store.simple(), file.simple());
    let sig = hex(&mac(key, &[b"ecom:private-file", body.as_bytes()]));
    format!("{body}.{sig}")
}

/// The store and file a live, untampered token opens.
pub fn open_token(key: &[u8], token: &str, now: i64) -> Option<(Uuid, Uuid)> {
    let (body, sig) = token.rsplit_once('.')?;
    if !same(sig, &hex(&mac(key, &[b"ecom:private-file", body.as_bytes()]))) {
        return None;
    }
    let mut parts = body.split('.');
    let store = Uuid::parse_str(parts.next()?).ok()?;
    let file = Uuid::parse_str(parts.next()?).ok()?;
    let expires: i64 = parts.next()?.parse().ok()?;
    (now < expires).then_some((store, file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_tokens_expire_and_resist_tampering() {
        let (store, file) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let token = private_token(b"key", store, file, 100);
        assert_eq!(open_token(b"key", &token, 99), Some((store, file)));
        assert_eq!(open_token(b"key", &token, 100), None);
        assert_eq!(open_token(b"other", &token, 99), None);
        assert_eq!(open_token(b"key", &token.replace(".100.", ".200."), 99), None);
        assert_eq!(rfc3339(1_688_096_058), "2023-06-30T03:34:18Z");
    }
}
