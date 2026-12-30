//! CSV imports and exports of products and customers.

use std::collections::HashSet;
use std::io::{BufReader, Read};
use std::path::Path;
use std::time::{Duration, Instant};

use ecom_kernel::files::{CSV_EXPORT_MAX_BYTES, CsvDraft, CsvUse};
use ecom_kernel::permissions::{PermissionKey, PermissionSet};
use ecom_kernel::ports::Ports;
use ecom_kernel::ports::dto::{CsvRow, FileInfo, WorkflowError};
use ecom_kernel::{Db, TenantContext, Tx};
use sea_orm::QueryResult;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::sql::{self, Arg, Res, all, args, exec, get, internal, one};

pub const PROCESS: &str = "imports.process";
pub const GENERATE: &str = "exports.generate";

const MAX_COLUMNS: usize = 500;
const MAX_HEADER: u64 = 64 * 1024;
const MAX_RECORD: u64 = 1024 * 1024;
const MAX_ROWS: i32 = 500_000;
/// Key on a stored row whose cell count differs from the header. The count is a number; a file column of this name is a string.
const SHORT_ROW: &str = "_cells";
const LOAD_BATCH: usize = 200;
/// How long one job works before handing the rest to a new job, well inside the job timeout.
const SLICE: Duration = Duration::from_secs(60);
const STALLED: i64 = 3600;
const MAX_RECOVERIES: i32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Products,
    Customers,
}

impl Kind {
    pub const ALL: [Kind; 2] = [Kind::Products, Kind::Customers];

    pub fn parse(raw: &str) -> Res<Self> {
        match raw.trim() {
            "products" => Ok(Kind::Products),
            "customers" => Ok(Kind::Customers),
            _ => Err(WorkflowError::invalid("kind", "must be products or customers")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Products => "products",
            Kind::Customers => "customers",
        }
    }

    pub fn columns(self) -> &'static [&'static str] {
        match self {
            Kind::Products => &[
                "slug", "sku", "name", "price", "status", "description", "inventory_count",
                "stock_location", "tax_category", "category1", "option1_name", "option1_value",
            ],
            Kind::Customers => &[
                "email", "first_name", "last_name", "phone", "address1", "address2", "city",
                "state_code", "postal_code", "country_code",
            ],
        }
    }

    pub fn required(self) -> &'static [&'static str] {
        match self {
            // Slug, sku, and name are only needed by rows that create a product, so each row checks them.
            Kind::Products => &["price"],
            Kind::Customers => &["email"],
        }
    }

    pub fn write_key(self) -> &'static str {
        match self {
            Kind::Products => "write_products",
            Kind::Customers => "write_customers",
        }
    }

    pub fn read_key(self) -> &'static str {
        match self {
            Kind::Products => "read_products",
            Kind::Customers => "read_customers",
        }
    }

    fn item(self) -> &'static str {
        match self {
            Kind::Products => "product",
            Kind::Customers => "customer",
        }
    }
}

fn holds(perms: &PermissionSet, key: &'static str) -> bool {
    perms.contains(&PermissionKey::from_static(key))
}

fn require(perms: &PermissionSet, key: &'static str) -> Res<()> {
    if holds(perms, key) { Ok(()) } else { Err(WorkflowError::new("access_denied", "missing permission")) }
}

/// The kinds `perms` may use, as a SQL list of fixed names.
fn allowed(perms: &PermissionSet, key: fn(Kind) -> &'static str) -> String {
    let kinds: Vec<String> = Kind::ALL.into_iter().filter(|k| holds(perms, key(*k))).map(|k| format!("'{}'", k.as_str())).collect();
    if kinds.is_empty() { "''".into() } else { kinds.join(", ") }
}

fn invalid(message: impl Into<String>) -> WorkflowError {
    WorkflowError::new("invalid_csv", message)
}

fn missing(what: &str) -> WorkflowError {
    WorkflowError::new("not_found", format!("{what} was not found"))
}

fn creator(tx: &Tx) -> (&'static str, Option<Uuid>) {
    match tx.ctx().actor().strip_prefix("user:").and_then(|u| u.parse().ok()) {
        Some(id) => ("user", Some(id)),
        None => ("staff", None),
    }
}

async fn emit(tx: &mut Tx, name: &str, payload: Value) -> Res<()> {
    tx.emit(name, &payload.to_string()).await.map_err(internal)?;
    Ok(())
}

async fn enqueue(tx: &mut Tx, name: &str, payload: Value) -> Res<()> {
    tx.enqueue(name, &payload.to_string()).await.map_err(internal)?;
    Ok(())
}

fn from_json<T: serde::de::DeserializeOwned>(value: Value) -> Res<T> {
    serde_json::from_value(value).map_err(internal)
}

// ---- Parsing ----

/// Stops a reader that has gone past `limit` bytes without finishing a record.
struct Bounded<R> {
    inner: R,
    read: u64,
    limit: u64,
}

impl<R: Read> Read for Bounded<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.read > self.limit {
            return Err(std::io::Error::other("record is too long"));
        }
        let n = self.inner.read(buf)?;
        self.read += n as u64;
        Ok(n)
    }
}

struct Parser {
    reader: ::csv::Reader<Bounded<BufReader<std::fs::File>>>,
    headers: Vec<String>,
}

fn cell(raw: &str) -> Res<String> {
    if raw.contains('\0') {
        return Err(invalid("the file contains a NUL character"));
    }
    Ok(raw.to_string())
}

impl Parser {
    fn open(path: &Path) -> Res<Self> {
        // Rows with the wrong cell count are read and fail on their own.
        Self::build(path, true)
    }

    fn build(path: &Path, flexible: bool) -> Res<Self> {
        if unclosed_quote(path)? {
            return Err(invalid("a quoted field is not closed"));
        }
        let file = std::fs::File::open(path).map_err(|_| missing("file"))?;
        let source = Bounded { inner: BufReader::new(file), read: 0, limit: MAX_HEADER + 64 * 1024 };
        let mut reader = ::csv::ReaderBuilder::new().flexible(flexible).buffer_capacity(8 * 1024).from_reader(source);
        let record = reader.headers().map_err(|e| invalid(e.to_string()))?.clone();
        if reader.position().byte() > MAX_HEADER {
            return Err(invalid("the header row is too long"));
        }
        if record.is_empty() {
            return Err(invalid("the file has no header row"));
        }
        if record.len() > MAX_COLUMNS {
            return Err(invalid("the file has more than 500 columns"));
        }
        let mut seen = HashSet::new();
        let mut headers = Vec::with_capacity(record.len());
        for raw in &record {
            let name = cell(raw.trim_start_matches('\u{feff}').trim())?;
            if name.is_empty() {
                return Err(invalid("a column header is blank"));
            }
            if !seen.insert(name.clone()) {
                return Err(invalid(format!("the column {name} appears twice")));
            }
            headers.push(name);
        }
        Ok(Self { reader, headers })
    }

    fn next(&mut self) -> Res<Option<Map<String, Value>>> {
        let start = self.reader.position().byte();
        self.reader.get_mut().limit = start + MAX_RECORD + 64 * 1024;
        let mut record = ::csv::StringRecord::new();
        if !self.reader.read_record(&mut record).map_err(|e| invalid(e.to_string()))? {
            return Ok(None);
        }
        if self.reader.position().byte() - start > MAX_RECORD {
            return Err(invalid("a row is too long"));
        }
        let mut out = Map::new();
        for (header, value) in self.headers.iter().zip(&record) {
            out.insert(header.clone(), Value::String(cell(value)?));
        }
        if record.len() != self.headers.len() {
            // A row with the wrong number of cells is kept, and processing fails only that row.
            out.insert(SHORT_ROW.into(), Value::from(record.len()));
        }
        Ok(Some(out))
    }
}

/// Whether the file ends while a quoted field is still open, which would swallow later rows.
fn unclosed_quote(path: &Path) -> Res<bool> {
    let mut file = BufReader::new(std::fs::File::open(path).map_err(|_| missing("file"))?);
    let (mut quoted, mut field_start, mut after_quote) = (false, true, false);
    let mut head = [0u8; 3];
    let mut filled = 0;
    while filled < head.len() {
        let n = file.read(&mut head[filled..]).map_err(internal)?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    // The CSV reader drops a leading UTF-8 BOM, so a quote right after it still opens a field.
    let start = if filled == 3 && head == [0xEF, 0xBB, 0xBF] { &[][..] } else { &head[..filled] };
    let mut buf = [0u8; 64 * 1024];
    let mut pending = start;
    loop {
        for &b in pending {
            if quoted {
                if after_quote && b != b'"' {
                    quoted = false;
                    after_quote = false;
                } else {
                    after_quote = b == b'"' && !after_quote;
                    continue;
                }
            }
            match b {
                b'"' if field_start => {
                    quoted = true;
                    field_start = false;
                }
                b',' | b'\n' | b'\r' => field_start = true,
                _ => field_start = false,
            }
        }
        let n = file.read(&mut buf).map_err(internal)?;
        if n == 0 {
            // A closing quote with no following delimiter still ends the field.
            return Ok(quoted && !after_quote);
        }
        pending = &buf[..n];
    }
}

/// Rows an import processes at most.
pub const MAX_IMPORT_ROWS: i32 = MAX_ROWS;

/// Check that an uploaded file is readable and has no more rows than an import processes.
pub fn check_upload(path: &Path) -> Res<()> {
    // Uneven rows are left for processing to fail; only the row count is checked here.
    let mut parser = Parser::build(path, true)?;
    let mut rows = 0;
    while parser.next()?.is_some() {
        rows += 1;
        if rows > MAX_ROWS {
            return Err(invalid("the file has more than 500000 rows"));
        }
    }
    Ok(())
}

/// The header and first row of an uploaded CSV, read outside any transaction.
pub struct Preview {
    file_id: Uuid,
    headers: Vec<String>,
    sample: Map<String, Value>,
}

pub async fn preview(db: &Db, ports: &Ports, tenant: &TenantContext, file_id: Uuid) -> Res<Preview> {
    let tx = db.begin_read(tenant).await.map_err(internal)?;
    let found = ports.file.csv_file(&tx, file_id).await;
    sql::commit(tx).await?;
    let (info, path) = found.map_err(|err| if err.code == "not_found" { upload_missing() } else { err })?;
    if CsvUse::of(&info.storage_key) != Some(CsvUse::Import) {
        return Err(upload_missing());
    }
    let mut parser = Parser::open(&path)?;
    let mut sample = parser.next()?.unwrap_or_default();
    hide_short_row(&mut sample);
    Ok(Preview { file_id, headers: parser.headers, sample })
}

/// Drop the short-row marker from a row shown to staff. A real `_cells` column stays.
fn hide_short_row(row: &mut Map<String, Value>) {
    if row.get(SHORT_ROW).is_some_and(Value::is_number) {
        row.remove(SHORT_ROW);
    }
}

fn upload_missing() -> WorkflowError {
    WorkflowError::new("upload_not_found", "uploaded CSV was not found")
}

/// Store an uploaded CSV for a later import.
pub async fn store_upload(tx: &mut Tx, ports: &Ports, draft: CsvDraft, filename: &str) -> Res<FileInfo> {
    ports.file.put_csv(tx, draft, filename, CsvUse::Import).await
}

// ---- Imports ----

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mapping {
    pub schema_field: String,
    pub file_column: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SchemaField {
    pub name: &'static str,
    pub required: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Import {
    pub id: Uuid,
    pub number: String,
    pub kind: String,
    pub status: String,
    pub file_id: Uuid,
    pub original_filename: Option<String>,
    pub original_byte_size: Option<u64>,
    pub rows_count: i32,
    pub completed_rows_count: i32,
    pub failed_rows_count: i32,
    pub error_message: Option<String>,
    pub schema_fields: Vec<SchemaField>,
    pub csv_headers: Vec<String>,
    pub sample_row: Value,
    pub mappings: Vec<Mapping>,
    pub created_at: String,
    pub updated_at: String,
    pub completed_at: Option<String>,
    #[serde(skip)]
    run: i32,
    #[serde(skip)]
    rows_loaded: bool,
}

fn import_select(tx: &Tx) -> String {
    format!(
        "SELECT id, number, kind, status, file_id, headers::text AS headers, sample_row::text AS sample_row, \
         mappings::text AS mappings, rows_count, completed_rows_count, failed_rows_count, run, rows_loaded, \
         error_message, {}, {}, {} FROM imports WHERE store_id = $1",
        sql::stamp(tx, "created_at"),
        sql::stamp(tx, "updated_at"),
        sql::stamp(tx, "completed_at"),
    )
}

fn read_import(tx: &Tx, row: &QueryResult) -> Res<Import> {
    let kind = Kind::parse(&get::<String>(row, "kind")?)?;
    Ok(Import {
        id: sql::id(tx, row, "id")?,
        number: get(row, "number")?,
        kind: kind.as_str().into(),
        status: get(row, "status")?,
        file_id: sql::id(tx, row, "file_id")?,
        original_filename: None,
        original_byte_size: None,
        rows_count: get(row, "rows_count")?,
        completed_rows_count: get(row, "completed_rows_count")?,
        failed_rows_count: get(row, "failed_rows_count")?,
        error_message: get(row, "error_message")?,
        schema_fields: kind.columns().iter().map(|name| SchemaField { name, required: kind.required().contains(name) }).collect(),
        csv_headers: from_json(sql::json(row, "headers")?)?,
        sample_row: sql::json(row, "sample_row")?,
        mappings: from_json(sql::json(row, "mappings")?)?,
        created_at: get(row, "created_at")?,
        updated_at: get(row, "updated_at")?,
        completed_at: get(row, "completed_at")?,
        run: get(row, "run")?,
        rows_loaded: get::<i32>(row, "rows_loaded")? != 0,
    })
}

async fn load_import(tx: &Tx, id: Uuid, lock: bool) -> Res<Import> {
    let suffix = if lock { " FOR UPDATE" } else { "" };
    let row = one(tx, &format!("{} AND id = $2{suffix}", import_select(tx)), args![id]).await?.ok_or_else(|| missing("import"))?;
    read_import(tx, &row)
}

async fn named(tx: &Tx, ports: &Ports, mut imports: Vec<Import>) -> Res<Vec<Import>> {
    let ids: Vec<Uuid> = imports.iter().map(|i| i.file_id).collect();
    let files = ports.file.get_many(tx, &ids).await?;
    for import in &mut imports {
        if let Some(file) = files.get(&import.file_id) {
            import.original_filename = Some(file.filename.clone());
            import.original_byte_size = Some(file.byte_size);
        }
    }
    Ok(imports)
}

async fn shown(tx: &Tx, ports: &Ports, id: Uuid) -> Res<Import> {
    let import = load_import(tx, id, false).await?;
    Ok(named(tx, ports, vec![import]).await?.remove(0))
}

async fn held(tx: &Tx, perms: &PermissionSet, id: Uuid) -> Res<Import> {
    sql::begin_write(tx, "imports").await?;
    let import = load_import(tx, id, true).await?;
    require(perms, Kind::parse(&import.kind)?.write_key())?;
    Ok(import)
}

fn normalized(name: &str) -> String {
    name.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("_")
}

pub async fn create_import(tx: &mut Tx, ports: &Ports, perms: &PermissionSet, kind: Kind, preview: Preview) -> Res<Import> {
    require(perms, kind.write_key())?;
    sql::begin_write(tx, "imports").await?;
    let number = tx.next_number("import", "IMP").await.map_err(internal)?;
    ports.file.claim_csv(tx, preview.file_id).await.map_err(|err| if err.code == "not_found" { upload_missing() } else { err })?;
    let mut used = HashSet::new();
    let mappings: Vec<Mapping> = kind
        .columns()
        .iter()
        .map(|field| {
            let guess = preview.headers.iter().find(|h| normalized(h) == *field && !used.contains(*h)).cloned();
            used.extend(guess.clone());
            Mapping { schema_field: field.to_string(), file_column: guess }
        })
        .collect();
    let id = Uuid::now_v7();
    let (by, by_id) = creator(tx);
    let inserted = exec(
        tx,
        "INSERT INTO imports (id, store_id, number, kind, status, file_id, headers, sample_row, mappings, \
         created_by_type, created_by_id, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, 'mapping', $5, $6, $7, $8, $9, $10, now(), now()) \
         ON CONFLICT (store_id, file_id) DO NOTHING",
        args![id, number, kind.as_str(), preview.file_id, &json!(preview.headers), &Value::Object(preview.sample), &json!(mappings), by, by_id],
    )
    .await?;
    if inserted == 0 {
        return Err(WorkflowError::invalid("file_id", "is already used by another import"));
    }
    emit(tx, "import.created", json!({"import_id": id})).await?;
    shown(tx, ports, id).await
}

pub async fn list_imports(tx: &Tx, ports: &Ports, perms: &PermissionSet, cursor: Option<Uuid>, limit: i32) -> Res<(Vec<Import>, Option<Uuid>)> {
    let mut select = format!("{} AND kind IN ({})", import_select(tx), allowed(perms, Kind::write_key));
    let mut binds = Vec::new();
    if let Some(cursor) = cursor {
        select.push_str(" AND id < $2");
        binds.push(Arg::from(cursor));
    }
    select.push_str(&format!(" ORDER BY id DESC LIMIT {}", limit + 1));
    let mut data = all(tx, &select, binds).await?.iter().map(|r| read_import(tx, r)).collect::<Res<Vec<_>>>()?;
    let more = data.len() > limit as usize;
    data.truncate(limit as usize);
    let next = if more { data.last().map(|i| i.id) } else { None };
    Ok((named(tx, ports, data).await?, next))
}

pub async fn show_import(tx: &Tx, ports: &Ports, perms: &PermissionSet, id: Uuid) -> Res<Import> {
    let import = shown(tx, ports, id).await?;
    require(perms, Kind::parse(&import.kind)?.write_key())?;
    Ok(import)
}

pub async fn complete_mapping(tx: &mut Tx, ports: &Ports, perms: &PermissionSet, id: Uuid, changes: Vec<Mapping>) -> Res<Import> {
    let import = held(tx, perms, id).await?;
    if import.status != "mapping" {
        return Err(WorkflowError::new("import_not_mapping", "this import has already started"));
    }
    let kind = Kind::parse(&import.kind)?;
    let mut mappings = import.mappings;
    let mut changed = HashSet::new();
    for change in changes {
        let field = change.schema_field.trim();
        let slot = mappings
            .iter_mut()
            .find(|m| m.schema_field == field)
            .ok_or_else(|| WorkflowError::invalid("mappings", format!("{field} is not a field of this import")))?;
        if !changed.insert(field.to_string()) {
            return Err(WorkflowError::invalid("mappings", format!("{field} is mapped twice")));
        }
        slot.file_column = change.file_column.map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
    }
    let mut used = HashSet::new();
    for column in mappings.iter().filter_map(|m| m.file_column.as_ref()) {
        if !import.csv_headers.contains(column) {
            return Err(WorkflowError::new("unknown_column", format!("{column} is not a column of the file")));
        }
        if !used.insert(column) {
            return Err(WorkflowError::new("duplicate_column", format!("{column} is used more than once")));
        }
    }
    let absent: Vec<&str> = kind
        .required()
        .iter()
        .copied()
        .filter(|f| !mappings.iter().any(|m| m.schema_field == *f && m.file_column.is_some()))
        .collect();
    if !absent.is_empty() {
        return Err(WorkflowError::new("missing_required_fields", absent.join(",")));
    }
    let run = import.run + 1;
    exec(
        tx,
        "UPDATE imports SET status = 'completed_mapping', mappings = $3, run = $4, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id, &json!(mappings), run],
    )
    .await?;
    enqueue(tx, PROCESS, json!({"import_id": id, "run": run})).await?;
    shown(tx, ports, id).await
}

pub async fn retry_failed_rows(tx: &mut Tx, ports: &Ports, perms: &PermissionSet, id: Uuid) -> Res<Import> {
    let import = held(tx, perms, id).await?;
    if matches!(import.status.as_str(), "completed_mapping" | "processing") {
        return Err(in_progress());
    }
    if import.status != "completed" {
        return Err(WorkflowError::new("import_not_completed", "this import has not finished"));
    }
    let reset = exec(
        tx,
        "UPDATE import_rows SET status = 'pending', errors = NULL, updated_at = now() WHERE store_id = $1 AND import_id = $2 AND status = 'failed'",
        args![id],
    )
    .await?;
    if reset == 0 {
        return Err(WorkflowError::new("no_failed_rows", "this import has no failed rows"));
    }
    let run = import.run + 1;
    exec(
        tx,
        "UPDATE imports SET status = 'processing', run = $3, failed_rows_count = 0, recoveries = 0, completed_at = NULL, updated_at = now() \
         WHERE store_id = $1 AND id = $2",
        args![id, run],
    )
    .await?;
    enqueue(tx, PROCESS, json!({"import_id": id, "run": run})).await?;
    shown(tx, ports, id).await
}

fn in_progress() -> WorkflowError {
    WorkflowError::new("import_in_progress", "this import is still running")
}

/// Delete an import and its rows. Returns the file to unlink after commit.
pub async fn delete_import(tx: &mut Tx, ports: &Ports, perms: &PermissionSet, id: Uuid) -> Res<std::path::PathBuf> {
    let import = held(tx, perms, id).await?;
    if matches!(import.status.as_str(), "completed_mapping" | "processing") {
        return Err(in_progress());
    }
    exec(tx, "DELETE FROM import_rows WHERE store_id = $1 AND import_id = $2", args![id]).await?;
    exec(tx, "DELETE FROM imports WHERE store_id = $1 AND id = $2", args![id]).await?;
    let path = ports.file.remove_csv(tx, import.file_id).await?;
    emit(tx, "import.deleted", json!({"import_id": id})).await?;
    Ok(path)
}

#[derive(Clone, Debug, Serialize)]
pub struct ImportRow {
    pub id: Uuid,
    pub row_number: i32,
    pub status: String,
    pub data: Value,
    pub item_type: Option<String>,
    pub item_id: Option<Uuid>,
    pub errors: Option<Value>,
}

/// Rows in file order after row number `after`.
pub async fn list_rows(tx: &Tx, perms: &PermissionSet, id: Uuid, status: Option<&str>, after: i32, limit: i32) -> Res<(Vec<ImportRow>, Option<i32>)> {
    let import = load_import(tx, id, false).await?;
    require(perms, Kind::parse(&import.kind)?.write_key())?;
    let mut select = String::from(
        "SELECT id, row_number, status, data::text AS data, item_type, item_id, errors::text AS errors \
         FROM import_rows WHERE store_id = $1 AND import_id = $2 AND row_number > $3",
    );
    let mut binds = args![id, after];
    if let Some(status) = status {
        if !["pending", "completed", "failed"].contains(&status) {
            return Err(WorkflowError::invalid("filter[status][eq]", "must be pending, completed, or failed"));
        }
        select.push_str(" AND status = $4");
        binds.push(status.into());
    }
    select.push_str(&format!(" ORDER BY row_number LIMIT {}", limit + 1));
    let mut data = all(tx, &select, binds)
        .await?
        .iter()
        .map(|r| {
            Ok(ImportRow {
                id: sql::id(tx, r, "id")?,
                row_number: get(r, "row_number")?,
                status: get(r, "status")?,
                data: {
                    let mut data = sql::json(r, "data")?;
                    if let Some(map) = data.as_object_mut() {
                        hide_short_row(map);
                    }
                    data
                },
                item_type: get(r, "item_type")?,
                item_id: sql::opt_id(tx, r, "item_id")?,
                errors: get::<Option<String>>(r, "errors")?.map(|e| serde_json::from_str(&e).map_err(internal)).transpose()?,
            })
        })
        .collect::<Res<Vec<_>>>()?;
    let more = data.len() > limit as usize;
    data.truncate(limit as usize);
    let next = if more { data.last().map(|r| r.row_number) } else { None };
    Ok((data, next))
}

// ---- Processing ----

/// The import when `run` is still its live run.
async fn live(tx: &Tx, id: Uuid, run: i32) -> Res<Option<Import>> {
    match load_import(tx, id, true).await {
        Ok(i) if i.run == run && matches!(i.status.as_str(), "completed_mapping" | "processing") => Ok(Some(i)),
        Ok(_) => Ok(None),
        Err(err) if err.code == "not_found" => Ok(None),
        Err(err) => Err(err),
    }
}

async fn fail_import(tx: &mut Tx, id: Uuid, message: &str) -> Res<()> {
    exec(
        tx,
        "UPDATE imports SET status = 'failed', error_message = $3, completed_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id, sql::stored(message, 1000)],
    )
    .await?;
    emit(tx, "import.failed", json!({"import_id": id})).await
}

/// Work on one import run. Safe to replay: finished rows are never applied again.
pub async fn process(db: &Db, ports: &Ports, tenant: &TenantContext, id: Uuid, run: i32) -> Res<()> {
    let started = Instant::now();
    let mut tx = sql::write(db, tenant, "imports").await?;
    let Some(import) = live(&tx, id, run).await? else { return sql::commit(tx).await };
    let path = match ports.file.csv_file(&tx, import.file_id).await {
        Ok((_, path)) => path,
        Err(err) if err.code == "not_found" => {
            fail_import(&mut tx, id, "The uploaded file is missing.").await?;
            return sql::commit(tx).await;
        }
        Err(err) => return Err(err),
    };
    exec(&tx, "UPDATE imports SET status = 'processing', updated_at = now() WHERE store_id = $1 AND id = $2", args![id]).await?;
    sql::commit(tx).await?;

    if !import.rows_loaded {
        match load_rows(db, tenant, &import, &path, started).await {
            Ok(true) => {}
            Ok(false) => return Ok(()),
            Err(err) if err.code == "invalid_csv" || err.code == "not_found" => {
                let mut tx = sql::write(db, tenant, "imports").await?;
                if live(&tx, id, run).await?.is_some() {
                    fail_import(&mut tx, id, &err.message).await?;
                }
                return sql::commit(tx).await;
            }
            Err(err) => return Err(err),
        }
    }

    let kind = Kind::parse(&import.kind)?;
    let columns: Vec<(String, String)> = import.mappings.iter().filter_map(|m| Some((m.schema_field.clone(), m.file_column.clone()?))).collect();
    loop {
        let tx = db.begin_read(tenant).await.map_err(internal)?;
        let pending = all(
            &tx,
            "SELECT id FROM import_rows WHERE store_id = $1 AND import_id = $2 AND status = 'pending' ORDER BY row_number LIMIT 100",
            args![id],
        )
        .await?
        .iter()
        .map(|r| sql::id(&tx, r, "id"))
        .collect::<Res<Vec<_>>>()?;
        sql::commit(tx).await?;
        if pending.is_empty() {
            break;
        }
        for row in pending {
            if !apply(db, ports, tenant, kind, &columns, id, run, row).await? {
                return Ok(());
            }
            if started.elapsed() > SLICE {
                return hand_over(db, tenant, id, run).await;
            }
        }
    }

    let mut tx = sql::write(db, tenant, "imports").await?;
    if let Some(import) = live(&tx, id, run).await? {
        let left = one(&tx, "SELECT id FROM import_rows WHERE store_id = $1 AND import_id = $2 AND status = 'pending' LIMIT 1", args![id]).await?;
        if left.is_none() {
            exec(&tx, "UPDATE imports SET status = 'completed', completed_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2", args![id]).await?;
            emit(
                &mut tx,
                "import.completed",
                json!({"import_id": id, "completed_rows_count": import.completed_rows_count, "failed_rows_count": import.failed_rows_count}),
            )
            .await?;
        }
    }
    sql::commit(tx).await
}

async fn hand_over(db: &Db, tenant: &TenantContext, id: Uuid, run: i32) -> Res<()> {
    let mut tx = sql::write(db, tenant, "imports").await?;
    if live(&tx, id, run).await?.is_some() {
        enqueue(&mut tx, PROCESS, json!({"import_id": id, "run": run})).await?;
    }
    sql::commit(tx).await
}

/// Copy the file's rows into `import_rows`. False when this job should stop.
async fn load_rows(db: &Db, tenant: &TenantContext, import: &Import, path: &Path, started: Instant) -> Res<bool> {
    let (id, run) = (import.id, import.run);
    let mut parser = Parser::open(path)?;
    let mut number = 0i32;
    loop {
        let mut batch = Vec::with_capacity(LOAD_BATCH);
        let mut done = false;
        while batch.len() < LOAD_BATCH {
            let Some(data) = parser.next()? else {
                done = true;
                break;
            };
            number += 1;
            if number > MAX_ROWS {
                return Err(invalid("the file has more than 500000 rows"));
            }
            if number > import.rows_count {
                batch.push((number, Value::Object(data)));
            }
        }
        let mut tx = sql::write(db, tenant, "imports").await?;
        let Some(current) = live(&tx, id, run).await? else {
            sql::commit(tx).await?;
            return Ok(false);
        };
        if current.rows_loaded {
            sql::commit(tx).await?;
            return Ok(true);
        }
        for (n, data) in batch {
            exec(
                &tx,
                "INSERT INTO import_rows (id, store_id, import_id, row_number, data, created_at, updated_at) \
                 VALUES ($2, $1, $3, $4, $5, now(), now()) ON CONFLICT (store_id, import_id, row_number) DO NOTHING",
                args![Uuid::now_v7(), id, n, &data],
            )
            .await?;
        }
        exec(
            &tx,
            "UPDATE imports SET rows_count = $3, rows_loaded = $4, updated_at = now() WHERE store_id = $1 AND id = $2",
            args![id, number.max(current.rows_count), i32::from(done)],
        )
        .await?;
        if !done && started.elapsed() > SLICE {
            enqueue(&mut tx, PROCESS, json!({"import_id": id, "run": run})).await?;
            sql::commit(tx).await?;
            return Ok(false);
        }
        sql::commit(tx).await?;
        if done {
            return Ok(true);
        }
    }
}

fn mapped(columns: &[(String, String)], data: &Value) -> CsvRow {
    let mut row = CsvRow::default();
    for (field, column) in columns {
        let value = unescape(data[column].as_str().unwrap_or_default()).trim();
        if !value.is_empty() {
            row.fields.insert(field.clone(), value.to_string());
        }
    }
    row
}

/// Apply one pending row in its own transaction. False when the run is over.
#[allow(clippy::too_many_arguments)]
async fn apply(db: &Db, ports: &Ports, tenant: &TenantContext, kind: Kind, columns: &[(String, String)], id: Uuid, run: i32, row: Uuid) -> Res<bool> {
    const PENDING: &str = "SELECT data::text AS data FROM import_rows WHERE store_id = $1 AND id = $2 AND status = 'pending' FOR UPDATE";
    let mut tx = sql::write(db, tenant, "imports").await?;
    if live(&tx, id, run).await?.is_none() {
        sql::commit(tx).await?;
        return Ok(false);
    }
    let Some(found) = one(&tx, PENDING, args![row]).await? else {
        sql::commit(tx).await?;
        return Ok(true);
    };
    let data = sql::json(&found, "data")?;
    let input = mapped(columns, &data);
    let written = match data[SHORT_ROW].as_u64() {
        Some(cells) => Err(WorkflowError::new("invalid_row", format!("row has {cells} cells"))),
        None => match kind {
        Kind::Products => ports.catalog_domain.import_product(&mut tx, ports, input).await,
        Kind::Customers => ports.customer.import_customer(&mut tx, input).await,
        },
    };
    let counter = match written {
        Ok(item) => {
            exec(
                &tx,
                "UPDATE import_rows SET status = 'completed', item_type = $3, item_id = $4, errors = NULL, updated_at = now() WHERE store_id = $1 AND id = $2",
                args![row, kind.item(), item],
            )
            .await?;
            "completed_rows_count"
        }
        // A save failure is not the row's fault: return it so the job retries the row later.
        Err(err) if err.code == "internal_error" || err.code == "port_unimplemented" => {
            tx.rollback().await.map_err(internal)?;
            return Err(err);
        }
        Err(err) => {
            tx.rollback().await.map_err(internal)?;
            tx = sql::write(db, tenant, "imports").await?;
            if live(&tx, id, run).await?.is_none() {
                sql::commit(tx).await?;
                return Ok(false);
            }
            if one(&tx, PENDING, args![row]).await?.is_none() {
                sql::commit(tx).await?;
                return Ok(true);
            }
            let message = sql::stored(&err.message, 500);
            let field = err.field.or(match err.code {
                "invalid_price" => Some("price"),
                "invalid_stock" => Some("inventory_count"),
                "invalid_name" => Some("name"),
                "sku_taken" => Some("sku"),
                "slug_taken" => Some("slug"),
                _ => None,
            });
            let errors = json!({"code": err.code, "message": message, "field": field});
            exec(&tx, "UPDATE import_rows SET status = 'failed', errors = $3, updated_at = now() WHERE store_id = $1 AND id = $2", args![row, &errors]).await?;
            "failed_rows_count"
        }
    };
    exec(&tx, &format!("UPDATE imports SET {counter} = {counter} + 1, updated_at = now() WHERE store_id = $1 AND id = $2"), args![id]).await?;
    sql::commit(tx).await?;
    Ok(true)
}

// ---- Writing ----

const RISKY: [char; 7] = ['=', '+', '-', '@', '\t', '\r', '\n'];

/// Keep spreadsheets from reading a cell as a formula.
pub fn escape(value: &str) -> String {
    if value.starts_with(RISKY) || value.trim_start().starts_with(['=', '+', '-', '@']) {
        format!("'{value}")
    } else {
        value.to_string()
    }
}

/// Undo `escape`, so an exported file imports unchanged.
fn unescape(value: &str) -> &str {
    match value.strip_prefix('\'') {
        Some(rest) if escape(rest).len() != rest.len() => rest,
        _ => value,
    }
}

fn writer() -> ::csv::Writer<Vec<u8>> {
    ::csv::WriterBuilder::new().terminator(::csv::Terminator::CRLF).from_writer(Vec::new())
}

fn drain(out: &mut ::csv::Writer<Vec<u8>>, draft: &mut CsvDraft) -> Res<()> {
    let full = std::mem::replace(out, writer());
    draft.write(&full.into_inner().map_err(internal)?)
}

/// The stored template of `kind`, written on first use.
pub async fn template(db: &Db, ports: &Ports, tenant: &TenantContext, perms: &PermissionSet, kind: Kind) -> Res<FileInfo> {
    require(perms, kind.write_key())?;
    let name = format!("{}-template.csv", kind.as_str());
    let tx = db.begin_read(tenant).await.map_err(internal)?;
    let found = ports.file.csv_template(&tx, &name).await?;
    sql::commit(tx).await?;
    if let Some(found) = found {
        return Ok(found);
    }
    let mut draft = ports.file.csv_draft(tenant, 64 * 1024)?;
    let mut out = writer();
    out.write_record(kind.columns()).map_err(internal)?;
    drain(&mut out, &mut draft)?;
    let mut tx = sql::write(db, tenant, "files").await?;
    if tx.dialect() == ecom_db::Dialect::Postgres {
        exec(&tx, "SELECT pg_advisory_xact_lock(hashtextextended('csv-template:' || $1::text, 0))", vec![]).await?;
    }
    let file = match ports.file.csv_template(&tx, &name).await? {
        Some(found) => found,
        None => {
            let file = ports.file.put_csv(&mut tx, draft, &name, CsvUse::Template).await?;
            ports.file.claim_csv(&mut tx, file.id).await?
        }
    };
    sql::commit(tx).await?;
    Ok(file)
}

// ---- Exports ----

#[derive(Clone, Debug, Serialize)]
pub struct Export {
    pub id: Uuid,
    pub number: String,
    pub kind: String,
    pub format: String,
    pub status: String,
    pub rows_count: i32,
    pub filename: Option<String>,
    pub byte_size: Option<u64>,
    pub error_message: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub completed_at: Option<String>,
    #[serde(skip)]
    pub file_id: Option<Uuid>,
    #[serde(skip)]
    search: String,
}

fn export_select(tx: &Tx) -> String {
    format!(
        "SELECT id, number, kind, format, status, selection::text AS selection, file_id, rows_count, error_message, {}, {}, {} \
         FROM exports WHERE store_id = $1",
        sql::stamp(tx, "created_at"),
        sql::stamp(tx, "updated_at"),
        sql::stamp(tx, "completed_at"),
    )
}

fn read_export(tx: &Tx, row: &QueryResult) -> Res<Export> {
    Ok(Export {
        id: sql::id(tx, row, "id")?,
        number: get(row, "number")?,
        kind: get(row, "kind")?,
        format: get(row, "format")?,
        status: get(row, "status")?,
        rows_count: get(row, "rows_count")?,
        filename: None,
        byte_size: None,
        error_message: get(row, "error_message")?,
        created_at: get(row, "created_at")?,
        updated_at: get(row, "updated_at")?,
        completed_at: get(row, "completed_at")?,
        file_id: sql::opt_id(tx, row, "file_id")?,
        search: sql::json(row, "selection")?["search"].as_str().unwrap_or_default().to_string(),
    })
}

async fn load_export(tx: &Tx, id: Uuid, lock: bool) -> Res<Export> {
    let suffix = if lock { " FOR UPDATE" } else { "" };
    let row = one(tx, &format!("{} AND id = $2{suffix}", export_select(tx)), args![id]).await?.ok_or_else(|| missing("export"))?;
    read_export(tx, &row)
}

async fn described(tx: &Tx, ports: &Ports, mut exports: Vec<Export>) -> Res<Vec<Export>> {
    let ids: Vec<Uuid> = exports.iter().filter_map(|e| e.file_id).collect();
    let files = ports.file.get_many(tx, &ids).await?;
    for export in &mut exports {
        if let Some(file) = export.file_id.and_then(|id| files.get(&id)) {
            export.filename = Some(file.filename.clone());
            export.byte_size = Some(file.byte_size);
        }
    }
    Ok(exports)
}

pub async fn create_export(tx: &mut Tx, perms: &PermissionSet, kind: Kind, search: &str) -> Res<Export> {
    require(perms, kind.read_key())?;
    let search = search.trim();
    if search.chars().count() > 256 || search.contains('\0') {
        return Err(WorkflowError::invalid("filters", "search is longer than 256 characters"));
    }
    sql::begin_write(tx, "exports").await?;
    let number = tx.next_number("export", "EXP").await.map_err(internal)?;
    let id = Uuid::now_v7();
    let (by, by_id) = creator(tx);
    let selection = if search.is_empty() { json!({}) } else { json!({"search": search}) };
    exec(
        tx,
        "INSERT INTO exports (id, store_id, number, kind, selection, created_by_type, created_by_id, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, $7, now(), now())",
        args![id, number, kind.as_str(), &selection, by, by_id],
    )
    .await?;
    enqueue(tx, GENERATE, json!({"export_id": id})).await?;
    emit(tx, "export.created", json!({"export_id": id})).await?;
    load_export(tx, id, false).await
}

pub async fn list_exports(tx: &Tx, ports: &Ports, perms: &PermissionSet, cursor: Option<Uuid>, limit: i32) -> Res<(Vec<Export>, Option<Uuid>)> {
    let mut select = format!("{} AND kind IN ({})", export_select(tx), allowed(perms, Kind::read_key));
    let mut binds = Vec::new();
    if let Some(cursor) = cursor {
        select.push_str(" AND id < $2");
        binds.push(Arg::from(cursor));
    }
    select.push_str(&format!(" ORDER BY id DESC LIMIT {}", limit + 1));
    let mut data = all(tx, &select, binds).await?.iter().map(|r| read_export(tx, r)).collect::<Res<Vec<_>>>()?;
    let more = data.len() > limit as usize;
    data.truncate(limit as usize);
    let next = if more { data.last().map(|e| e.id) } else { None };
    Ok((described(tx, ports, data).await?, next))
}

pub async fn show_export(tx: &Tx, ports: &Ports, perms: &PermissionSet, id: Uuid) -> Res<Export> {
    let export = load_export(tx, id, false).await?;
    require(perms, Kind::parse(&export.kind)?.read_key())?;
    Ok(described(tx, ports, vec![export]).await?.remove(0))
}

/// Delete an export. Returns the file to unlink after commit.
pub async fn delete_export(tx: &mut Tx, ports: &Ports, perms: &PermissionSet, id: Uuid) -> Res<Option<std::path::PathBuf>> {
    sql::begin_write(tx, "exports").await?;
    let export = load_export(tx, id, true).await?;
    require(perms, Kind::parse(&export.kind)?.read_key())?;
    exec(tx, "DELETE FROM exports WHERE store_id = $1 AND id = $2", args![id]).await?;
    let path = match export.file_id {
        Some(file) => Some(ports.file.remove_csv(tx, file).await?),
        None => None,
    };
    emit(tx, "export.deleted", json!({"export_id": id})).await?;
    Ok(path)
}

async fn open_export(tx: &Tx, id: Uuid) -> Res<Option<Export>> {
    match load_export(tx, id, true).await {
        Ok(e) if matches!(e.status.as_str(), "pending" | "processing") => Ok(Some(e)),
        Ok(_) => Ok(None),
        Err(err) if err.code == "not_found" => Ok(None),
        Err(err) => Err(err),
    }
}

async fn fail_export(tx: &Tx, id: Uuid, message: &str) -> Res<()> {
    exec(
        tx,
        "UPDATE exports SET status = 'failed', error_message = $3, completed_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id, sql::stored(message, 1000)],
    )
    .await?;
    Ok(())
}

/// Write an export's CSV. A replay of a finished export does nothing. A long export keeps its
/// draft and cursor on disk and queues itself again after each time slice.
pub async fn generate(db: &Db, ports: &Ports, tenant: &TenantContext, id: Uuid) -> Res<()> {
    let tx = sql::write(db, tenant, "exports").await?;
    let Some(export) = open_export(&tx, id).await? else { return sql::commit(tx).await };
    exec(&tx, "UPDATE exports SET status = 'processing', updated_at = now() WHERE store_id = $1 AND id = $2", args![id]).await?;
    sql::commit(tx).await?;
    let kind = Kind::parse(&export.kind)?;
    let name = format!("export-{id}");
    let progress = ports.file.csv_draft_path(tenant, &name).with_extension("json");
    // Only one run writes an export at a time; a second run leaves it to the first or to recovery.
    let Some(_writer) = ExportWriter::claim(ports.file.csv_draft_path(tenant, &name).with_extension("lock")) else { return Ok(()) };
    match write_export(db, ports, tenant, kind, &export.search, &name, &progress).await {
        Ok(Some((draft, rows))) => {
            let mut tx = sql::write(db, tenant, "exports").await?;
            if open_export(&tx, id).await?.is_some() {
                let file_name = format!("{}-{}.csv", kind.as_str(), export.number);
                let file = ports.file.put_csv(&mut tx, draft, &file_name, CsvUse::Export).await?;
                ports.file.claim_csv(&mut tx, file.id).await?;
                exec(
                    &tx,
                    "UPDATE exports SET status = 'completed', file_id = $3, rows_count = $4, completed_at = now(), updated_at = now() \
                     WHERE store_id = $1 AND id = $2",
                    args![id, file.id, rows],
                )
                .await?;
                emit(&mut tx, "export.completed", json!({"export_id": id})).await?;
            }
            let _ = std::fs::remove_file(&progress);
            sql::commit(tx).await
        }
        Ok(None) => {
            let mut tx = sql::write(db, tenant, "exports").await?;
            if open_export(&tx, id).await?.is_some() {
                exec(&tx, "UPDATE exports SET updated_at = now() WHERE store_id = $1 AND id = $2", args![id]).await?;
                enqueue(&mut tx, GENERATE, json!({"export_id": id})).await?;
            }
            sql::commit(tx).await
        }
        Err(err) if err.code == "internal_error" => Err(err),
        Err(err) => {
            let tx = sql::write(db, tenant, "exports").await?;
            if open_export(&tx, id).await?.is_some() {
                fail_export(&tx, id, &err.message).await?;
            }
            let _ = std::fs::remove_file(ports.file.csv_draft_path(tenant, &name));
            let _ = std::fs::remove_file(&progress);
            sql::commit(tx).await
        }
    }
}

/// A lock file that marks an export as being written. A lock older than the stalled period is stale.
struct ExportWriter(std::path::PathBuf);

impl ExportWriter {
    fn claim(path: std::path::PathBuf) -> Option<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok()?;
        }
        let stale = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|age| age.as_secs() as i64 > STALLED);
        if stale {
            let _ = std::fs::remove_file(&path);
        }
        std::fs::OpenOptions::new().write(true).create_new(true).open(&path).ok()?;
        Some(Self(path))
    }
}

impl Drop for ExportWriter {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Write pages until the export is done. `None` means the time slice ran out first.
#[allow(clippy::too_many_arguments)]
async fn write_export(
    db: &Db,
    ports: &Ports,
    tenant: &TenantContext,
    kind: Kind,
    search: &str,
    name: &str,
    progress: &Path,
) -> Res<Option<(CsvDraft, i32)>> {
    let started = Instant::now();
    let saved: Option<(Option<Uuid>, i32, u64)> = std::fs::read(progress).ok().and_then(|raw| serde_json::from_slice::<Value>(&raw).ok()).map(|v| {
        (v["after"].as_str().and_then(|a| a.parse().ok()), v["rows"].as_i64().unwrap_or(0) as i32, v["bytes"].as_u64().unwrap_or(0))
    });
    let mut draft = ports.file.csv_draft_named(tenant, name, CSV_EXPORT_MAX_BYTES)?;
    let (mut after, mut rows) = match saved {
        // A draft that does not match its saved cursor is rewritten from the start.
        Some((after, rows, bytes)) if draft.size() >= bytes && bytes > 0 => {
            draft.truncate(bytes)?;
            (after, rows)
        }
        _ => {
            draft.truncate(0)?;
            let mut out = writer();
            out.write_record(kind.columns()).map_err(internal)?;
            drain(&mut out, &mut draft)?;
            (None, 0)
        }
    };
    loop {
        let tx = db.begin_read(tenant).await.map_err(internal)?;
        let page = match kind {
            Kind::Products => ports.catalog_domain.export_products(&tx, ports, search, after).await?,
            Kind::Customers => ports.customer.export_customers(&tx, search, after).await?,
        };
        sql::commit(tx).await?;
        let mut out = writer();
        for row in &page.rows {
            let cells = kind.columns().iter().map(|c| escape(row.fields.get(*c).map(String::as_str).unwrap_or_default()));
            out.write_record(cells).map_err(internal)?;
            rows += 1;
        }
        drain(&mut out, &mut draft)?;
        match page.next {
            Some(next) if started.elapsed() > SLICE => {
                draft.sync()?;
                let saved = json!({"after": next, "rows": rows, "bytes": draft.size()});
                std::fs::write(progress, saved.to_string()).map_err(internal)?;
                draft.keep();
                return Ok(None);
            }
            Some(next) => after = Some(next),
            None => return Ok(Some((draft, rows))),
        }
    }
}

/// Uploads never claimed by an import are kept this long, as other unused uploads are.
const UNATTACHED_RETENTION: i64 = 2 * 86_400;

/// Delete CSV uploads that no import claimed within the retention period.
pub async fn purge_uploads(db: &Db, ports: &Ports, tenant: &TenantContext) -> Res<()> {
    let before = sql::unix_now() - UNATTACHED_RETENTION;
    loop {
        let tx = db.begin_read(tenant).await.map_err(internal)?;
        let ids = match ports.file.abandoned_csv(&tx, before).await {
            // A file store without CSV support has no uploads to purge.
            Err(err) if err.code == "port_unimplemented" => Vec::new(),
            found => found?,
        };
        sql::commit(tx).await?;
        if ids.is_empty() {
            return Ok(());
        }
        for id in ids {
            let mut tx = sql::write(db, tenant, "files").await?;
            // An import may have claimed the file since it was listed.
            let free = one(&tx, "SELECT id FROM files WHERE store_id = $1 AND id = $2 AND attached_at IS NULL FOR UPDATE", args![id]).await?;
            if free.is_some()
                && let Ok(path) = ports.file.remove_csv(&mut tx, id).await
            {
                sql::commit(tx).await?;
                let _ = std::fs::remove_file(path);
            } else {
                tx.rollback().await.map_err(internal)?;
            }
        }
    }
}

/// Resume imports and exports whose jobs were lost, and give up on those that keep stalling.
pub async fn recover(db: &Db, tenant: &TenantContext) -> Res<()> {
    let cutoff = sql::unix_now() - STALLED;
    for (table, open) in [("imports", "status IN ('completed_mapping', 'processing')"), ("exports", "status IN ('pending', 'processing')")] {
        let tx = db.begin_read(tenant).await.map_err(internal)?;
        let ids = all(&tx, &format!("SELECT id FROM {table} WHERE store_id = $1 AND {open} AND updated_at < $2"), args![cutoff])
            .await?
            .iter()
            .map(|r| sql::id(&tx, r, "id"))
            .collect::<Res<Vec<_>>>()?;
        sql::commit(tx).await?;
        for id in ids {
            let mut tx = sql::write(db, tenant, table).await?;
            let run = if table == "imports" { "run" } else { "0 AS run" };
            let found = one(
                &tx,
                &format!("SELECT recoveries, {run} FROM {table} WHERE store_id = $1 AND id = $2 AND {open} AND updated_at < $3 FOR UPDATE"),
                args![id, cutoff],
            )
            .await?;
            if let Some(found) = found {
                if get::<i32>(&found, "recoveries")? >= MAX_RECOVERIES {
                    let message = "This job stopped responding.";
                    if table == "imports" { fail_import(&mut tx, id, message).await? } else { fail_export(&tx, id, message).await? }
                } else {
                    exec(&tx, &format!("UPDATE {table} SET recoveries = recoveries + 1, updated_at = now() WHERE store_id = $1 AND id = $2"), args![id]).await?;
                    if table == "imports" {
                        enqueue(&mut tx, PROCESS, json!({"import_id": id, "run": get::<i32>(&found, "run")?})).await?;
                    } else {
                        enqueue(&mut tx, GENERATE, json!({"export_id": id})).await?;
                    }
                }
            }
            sql::commit(tx).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formula_cells_round_trip() {
        for raw in ["=1+1", "+15551234", "-2", "@sum", "\tx"] {
            let safe = escape(raw);
            assert_eq!(safe, format!("'{raw}"));
            assert_eq!(unescape(&safe), raw);
        }
        assert_eq!(escape("plain"), "plain");
        assert_eq!(unescape("'quoted"), "'quoted");
        assert_eq!(normalized(" First Name "), "first_name");
    }
}
