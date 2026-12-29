//! Local-disk FilePort. Renditions wait; originals are enough for this slice.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use sea_orm::{ConnectionTrait, Statement};
use uuid::Uuid;

use crate::ports::dto::{FileInfo, FileMeta, WorkflowError};
use crate::ports::FilePort;
use crate::tx::{Db, Tx};
use crate::TenantContext;

const MAX_BYTES: u64 = 5 * 1024 * 1024;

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
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT id FROM files WHERE store_id = $1::uuid AND id = $2::uuid \
             AND deleted_at IS NULL AND visibility = 'public' AND status = 'ready'"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT id FROM files WHERE store_id = ? AND id = ? \
             AND deleted_at IS NULL AND visibility = 'public' AND status = 'ready'"
        }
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
        let filename = sanitize_filename(&meta.filename);
        let sql = match tx.dialect() {
            ecom_db::Dialect::Postgres => {
                "INSERT INTO files (id, store_id, visibility, storage_key, filename, content_type, \
                 byte_size, status, metadata, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, 'public', $3, $4, $5, $6, 'ready', '{}'::jsonb, now(), now())"
            }
            ecom_db::Dialect::Sqlite => {
                "INSERT INTO files (id, store_id, visibility, storage_key, filename, content_type, \
                 byte_size, status, metadata, created_at, updated_at) \
                 VALUES (?, ?, 'public', ?, ?, ?, ?, 'ready', '{}', datetime('now'), datetime('now'))"
            }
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
                    sniffed.to_string().into(),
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
            content_type: sniffed.to_string(),
            byte_size: bytes.len() as u64,
            storage_key,
        })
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
        Ok(info)
    }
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
