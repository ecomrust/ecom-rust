//! Stock transfers between two locations of a store.

use std::collections::{HashMap, HashSet};

use ecom_kernel::Tx;
use ecom_kernel::ports::dto::WorkflowError;
use sea_orm::QueryResult;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::admin::{
    Page, Paging, Result, live_variants, not_found, options_texts, page, share_locations, text, ts,
};
use crate::sql::{
    Query, all, args, begin_write, contains, exec, flag, for_update, get, one, opt_uid, uid,
};
use crate::{LevelRow, create_level, ledger, level_id, lock_in_order, relock};

const MAX_ITEMS: usize = 1000;

#[derive(Clone, Debug, Serialize)]
pub struct Transfer {
    pub id: Uuid,
    pub number: String,
    pub status: String,
    pub source_location_id: Uuid,
    pub source_location_name: String,
    pub destination_location_id: Uuid,
    pub destination_location_name: String,
    pub reference: Option<String>,
    pub notes: Option<String>,
    pub shipped_at: Option<String>,
    pub received_at: Option<String>,
    pub closed_short_at: Option<String>,
    pub close_reason: Option<String>,
    pub created_by_type: Option<String>,
    pub created_by_id: Option<Uuid>,
    pub items_count: i64,
    pub quantity_shipped: i64,
    pub quantity_received: i64,
    pub quantity_rejected: i64,
    pub editable: bool,
    pub closed_short: bool,
    pub created_at: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<TransferItem>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TransferItem {
    pub id: Uuid,
    pub variant_id: Uuid,
    pub product_id: Uuid,
    pub variant_name: String,
    pub variant_sku: Option<String>,
    pub options_text: String,
    pub quantity_shipped: i32,
    pub quantity_received: i32,
    pub quantity_rejected: i32,
    pub outstanding: i32,
    pub quantity_over: i32,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct ItemInput {
    pub variant_id: Uuid,
    pub quantity_shipped: i32,
}

fn select(tx: &Tx) -> String {
    let total = |column: &str| {
        format!(
            "COALESCE((SELECT SUM(i.{column}) FROM stock_transfer_items i \
             WHERE i.store_id = t.store_id AND i.stock_transfer_id = t.id), 0)::bigint AS {column}"
        )
    };
    format!(
        "SELECT t.id, t.number, t.status, t.source_location_id, s.name AS source_name, \
         t.destination_location_id, d.name AS destination_name, t.reference, t.notes, t.close_reason, \
         t.created_by_type, t.created_by_id, \
         (SELECT count(*) FROM stock_transfer_items i \
          WHERE i.store_id = t.store_id AND i.stock_transfer_id = t.id)::bigint AS items_count, \
         {}, {}, {}, {}, {}, {}, {}, {} FROM stock_transfers t \
         JOIN stock_locations s ON s.store_id = t.store_id AND s.id = t.source_location_id \
         JOIN stock_locations d ON d.store_id = t.store_id AND d.id = t.destination_location_id \
         WHERE t.store_id = $1",
        total("quantity_shipped"),
        total("quantity_received"),
        total("quantity_rejected"),
        ts(tx, "t.shipped_at", "shipped_at"),
        ts(tx, "t.received_at", "received_at"),
        ts(tx, "t.closed_short_at", "closed_short_at"),
        ts(tx, "t.created_at", "created_at"),
        ts(tx, "t.updated_at", "updated_at"),
    )
}

fn transfer(tx: &Tx, row: &QueryResult) -> Result<Transfer> {
    let status: String = get(row, "status")?;
    let closed_short_at: Option<String> = get(row, "closed_short_at")?;
    Ok(Transfer {
        id: uid(tx, row, "id")?,
        number: get(row, "number")?,
        editable: status == "draft",
        status,
        source_location_id: uid(tx, row, "source_location_id")?,
        source_location_name: get(row, "source_name")?,
        destination_location_id: uid(tx, row, "destination_location_id")?,
        destination_location_name: get(row, "destination_name")?,
        reference: get(row, "reference")?,
        notes: get(row, "notes")?,
        shipped_at: get(row, "shipped_at")?,
        received_at: get(row, "received_at")?,
        closed_short: closed_short_at.is_some(),
        closed_short_at,
        close_reason: get(row, "close_reason")?,
        created_by_type: get(row, "created_by_type")?,
        created_by_id: opt_uid(tx, row, "created_by_id")?,
        items_count: get(row, "items_count")?,
        quantity_shipped: get(row, "quantity_shipped")?,
        quantity_received: get(row, "quantity_received")?,
        quantity_rejected: get(row, "quantity_rejected")?,
        created_at: get(row, "created_at")?,
        updated_at: get(row, "updated_at")?,
        items: None,
    })
}

pub async fn list(tx: &Tx, search: &str, paging: Paging) -> Result<Page<Transfer>> {
    let mut q = Query::new(select(tx));
    if let Some(pattern) = contains(search)? {
        let n = q.bind(pattern);
        q.sql.push_str(&format!(
            " AND (lower(t.number) LIKE lower({n}) ESCAPE '!' OR lower(t.reference) LIKE lower({n}) ESCAPE '!')"
        ));
    }
    page(tx, q, "t.id", paging, true, |row| {
        transfer(tx, row).map(|t| (t.id, t))
    })
    .await
}

pub async fn show(tx: &Tx, id: Uuid) -> Result<Transfer> {
    let row = one(tx, &format!("{} AND t.id = $2", select(tx)), args![id])
        .await?
        .ok_or_else(|| not_found("stock transfer"))?;
    let mut found = transfer(tx, &row)?;
    let rows = all(
        tx,
        "SELECT i.id, i.variant_id, v.product_id, p.name, v.sku, i.quantity_shipped, i.quantity_received, \
         i.quantity_rejected FROM stock_transfer_items i \
         JOIN variants v ON v.store_id = i.store_id AND v.id = i.variant_id \
         JOIN products p ON p.store_id = v.store_id AND p.id = v.product_id \
         WHERE i.store_id = $1 AND i.stock_transfer_id = $2 ORDER BY i.id",
        args![id],
    )
    .await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let line = Line::read(tx, &row)?;
        items.push(TransferItem {
            id: line.id,
            variant_id: line.variant,
            product_id: uid(tx, &row, "product_id")?,
            variant_name: get(&row, "name")?,
            variant_sku: get(&row, "sku")?,
            options_text: String::new(),
            quantity_shipped: line.shipped,
            quantity_received: line.received,
            quantity_rejected: line.rejected,
            outstanding: line.outstanding(),
            quantity_over: (line.settled() - i64::from(line.shipped)).max(0) as i32,
        });
    }
    let ids: Vec<Uuid> = items.iter().map(|i| i.variant_id).collect();
    let mut options = options_texts(tx, &ids).await?;
    for item in &mut items {
        item.options_text = options.remove(&item.variant_id).unwrap_or_default();
    }
    found.items = Some(items);
    Ok(found)
}

struct Line {
    id: Uuid,
    variant: Uuid,
    shipped: i32,
    received: i32,
    rejected: i32,
}

impl Line {
    fn read(tx: &Tx, row: &QueryResult) -> Result<Self> {
        Ok(Self {
            id: uid(tx, row, "id")?,
            variant: uid(tx, row, "variant_id")?,
            shipped: get(row, "quantity_shipped")?,
            received: get(row, "quantity_received")?,
            rejected: get(row, "quantity_rejected")?,
        })
    }

    fn settled(&self) -> i64 {
        i64::from(self.received) + i64::from(self.rejected)
    }

    fn outstanding(&self) -> i32 {
        (i64::from(self.shipped) - self.settled()).max(0) as i32
    }
}

struct Doc {
    id: Uuid,
    status: String,
    source: Uuid,
    destination: Uuid,
    reference: Option<String>,
    notes: Option<String>,
    lines: Vec<Line>,
}

impl Doc {
    fn in_flight(&self) -> bool {
        matches!(self.status.as_str(), "in_transit" | "partially_received")
    }

    fn require_draft(&self) -> Result<()> {
        if self.status == "draft" {
            Ok(())
        } else {
            Err(WorkflowError::new(
                "not_editable",
                "only draft transfers can be changed",
            ))
        }
    }
}

fn invalid_transition() -> WorkflowError {
    WorkflowError::new(
        "invalid_transition",
        "the transfer cannot move to that status",
    )
}

fn overflow() -> WorkflowError {
    WorkflowError::new("quantity_overflow", "stock quantity is too large")
}

/// Lock a transfer and read its current state. Every writer of a transfer starts here.
async fn lock(tx: &Tx, id: Uuid) -> Result<Doc> {
    begin_write(tx).await?;
    let row = one(
        tx,
        &format!(
            "SELECT status, source_location_id, destination_location_id, reference, notes \
             FROM stock_transfers WHERE store_id = $1 AND id = $2{}",
            for_update(tx)
        ),
        args![id],
    )
    .await?
    .ok_or_else(|| not_found("stock transfer"))?;
    let lines = all(
        tx,
        "SELECT id, variant_id, quantity_shipped, quantity_received, quantity_rejected \
         FROM stock_transfer_items WHERE store_id = $1 AND stock_transfer_id = $2 ORDER BY variant_id",
        args![id],
    )
    .await?
    .iter()
    .map(|row| Line::read(tx, row))
    .collect::<Result<_>>()?;
    Ok(Doc {
        id,
        status: get(&row, "status")?,
        source: uid(tx, &row, "source_location_id")?,
        destination: uid(tx, &row, "destination_location_id")?,
        reference: get(&row, "reference")?,
        notes: get(&row, "notes")?,
        lines,
    })
}

/// Whether a live location is active, or `None` when it is gone.
async fn location_active(tx: &Tx, id: Uuid) -> Result<Option<bool>> {
    one(
        tx,
        "SELECT active FROM stock_locations WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
        args![id],
    )
    .await?
    .map(|row| flag(&row, "active"))
    .transpose()
}

async fn require_live(tx: &Tx, id: Uuid) -> Result<()> {
    match location_active(tx, id).await? {
        Some(_) => Ok(()),
        None => Err(WorkflowError::new(
            "location_deleted",
            "the stock location was deleted",
        )),
    }
}

async fn check_route(tx: &Tx, source: Uuid, destination: Uuid) -> Result<()> {
    if source == destination {
        return Err(WorkflowError::new(
            "same_location",
            "choose two different locations",
        ));
    }
    share_locations(tx).await?;
    for (field, id) in [
        ("source_location_id", source),
        ("destination_location_id", destination),
    ] {
        match location_active(tx, id).await? {
            None => return Err(not_found("stock location")),
            Some(false) => return Err(WorkflowError::invalid(field, "must be an active location")),
            Some(true) => {}
        }
    }
    Ok(())
}

async fn number(tx: &mut Tx, key: &str, prefix: &str) -> Result<String> {
    tx.next_number(key, prefix)
        .await
        .map_err(|e| WorkflowError::new("internal_error", e.to_string()))
}

fn field<T: serde::de::DeserializeOwned>(
    input: &Map<String, Value>,
    name: &'static str,
) -> Result<Option<T>> {
    input
        .get(name)
        .map(|value| {
            serde_json::from_value(value.clone())
                .map_err(|e| WorkflowError::invalid(name, e.to_string()))
        })
        .transpose()
}

async fn check_items(tx: &Tx, items: &[ItemInput]) -> Result<()> {
    if items.len() > MAX_ITEMS {
        return Err(WorkflowError::invalid(
            "items",
            "must hold at most 1000 rows",
        ));
    }
    let mut seen = HashSet::new();
    for item in items {
        if item.quantity_shipped <= 0 {
            return Err(WorkflowError::invalid(
                "items",
                "quantity_shipped must be positive",
            ));
        }
        if !seen.insert(item.variant_id) {
            return Err(WorkflowError::new(
                "duplicate_variant",
                "each variant may appear once",
            ));
        }
    }
    let ids: Vec<Uuid> = items.iter().map(|i| i.variant_id).collect();
    live_variants(tx, &ids).await
}

async fn insert_items(tx: &Tx, id: Uuid, items: &[ItemInput]) -> Result<()> {
    for item in items {
        exec(
            tx,
            "INSERT INTO stock_transfer_items (id, store_id, stock_transfer_id, variant_id, quantity_shipped, \
             created_at, updated_at) VALUES ($2, $1, $3, $4, $5, now(), now())",
            args![Uuid::now_v7(), id, item.variant_id, item.quantity_shipped],
        )
        .await?;
    }
    Ok(())
}

async fn clear_items(tx: &Tx, id: Uuid) -> Result<()> {
    exec(
        tx,
        "DELETE FROM stock_transfer_items WHERE store_id = $1 AND stock_transfer_id = $2",
        args![id],
    )
    .await?;
    Ok(())
}

fn required<T>(value: Option<T>, name: &'static str) -> Result<T> {
    value.ok_or_else(|| WorkflowError::invalid(name, "is required"))
}

pub async fn create(tx: &mut Tx, input: &Map<String, Value>) -> Result<Transfer> {
    begin_write(tx).await?;
    let source: Uuid = required(field(input, "source_location_id")?, "source_location_id")?;
    let destination: Uuid = required(
        field(input, "destination_location_id")?,
        "destination_location_id",
    )?;
    let reference = text("reference", field(input, "reference")?.flatten(), 255)?;
    let notes = text("notes", field(input, "notes")?.flatten(), 2000)?;
    let items: Vec<ItemInput> = field(input, "items")?.unwrap_or_default();
    check_route(tx, source, destination).await?;
    check_items(tx, &items).await?;
    let number = number(tx, "stock_transfer", "T").await?;
    let id = Uuid::now_v7();
    let (by_type, by_id) = ledger::actor(tx);
    exec(
        tx,
        "INSERT INTO stock_transfers (id, store_id, number, status, source_location_id, destination_location_id, \
         reference, notes, created_by_type, created_by_id, created_at, updated_at) \
         VALUES ($2, $1, $3, 'draft', $4, $5, $6, $7, $8, $9, now(), now())",
        args![id, number, source, destination, reference, notes, by_type, by_id],
    )
    .await?;
    insert_items(tx, id, &items).await?;
    show(tx, id).await
}

pub async fn update(tx: &mut Tx, id: Uuid, patch: &Map<String, Value>) -> Result<Transfer> {
    let doc = lock(tx, id).await?;
    doc.require_draft()?;
    let source = field(patch, "source_location_id")?.unwrap_or(doc.source);
    let destination = field(patch, "destination_location_id")?.unwrap_or(doc.destination);
    if (source, destination) != (doc.source, doc.destination) {
        check_route(tx, source, destination).await?;
    }
    let reference = match field(patch, "reference")? {
        Some(value) => text("reference", value, 255)?,
        None => doc.reference,
    };
    let notes = match field(patch, "notes")? {
        Some(value) => text("notes", value, 2000)?,
        None => doc.notes,
    };
    let items: Option<Vec<ItemInput>> = field(patch, "items")?;
    if let Some(items) = &items {
        check_items(tx, items).await?;
        clear_items(tx, id).await?;
        insert_items(tx, id, items).await?;
    }
    exec(
        tx,
        "UPDATE stock_transfers SET source_location_id = $3, destination_location_id = $4, reference = $5, \
         notes = $6, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id, source, destination, reference, notes],
    )
    .await?;
    show(tx, id).await
}

pub async fn destroy(tx: &mut Tx, id: Uuid) -> Result<()> {
    lock(tx, id).await?.require_draft()?;
    clear_items(tx, id).await?;
    exec(
        tx,
        "DELETE FROM stock_transfers WHERE store_id = $1 AND id = $2",
        args![id],
    )
    .await?;
    Ok(())
}

/// Lock the levels of `lines` at each location in one order, creating those marked `true`.
async fn lock_pairs(
    tx: &mut Tx,
    lines: &[Line],
    at: &[(Uuid, bool)],
) -> Result<HashMap<(Uuid, Uuid), Uuid>> {
    let mut wanted = Vec::new();
    for line in lines {
        for &(location, create) in at {
            wanted.push((line.variant, location, create));
        }
    }
    wanted.sort();
    let mut locked = HashMap::new();
    for (variant, location, create) in wanted {
        if create {
            create_level(tx, variant, location).await?;
        }
        if let Some(id) = level_id(tx, variant, location).await? {
            locked.insert((variant, location), id);
        }
    }
    lock_in_order(
        tx,
        locked
            .iter()
            .map(|(&(variant, _), &id)| (variant, id))
            .collect(),
    )
    .await?;
    Ok(locked)
}

async fn bump_incoming(tx: &Tx, level: Uuid, delta: i32) -> Result<()> {
    if delta == 0 {
        return Ok(());
    }
    let row = one(
        tx,
        "SELECT incoming_count FROM stock_levels WHERE store_id = $1 AND id = $2",
        args![level],
    )
    .await?
    .ok_or_else(|| not_found("stock level"))?;
    let current: i32 = get(&row, "incoming_count")?;
    // A level recreated while stock was in flight never counted those units.
    let next = current.checked_add(delta).ok_or_else(overflow)?.max(0);
    exec(
        tx,
        "UPDATE stock_levels SET incoming_count = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![level, next],
    )
    .await?;
    Ok(())
}

async fn locked_level(
    tx: &mut Tx,
    locked: &HashMap<(Uuid, Uuid), Uuid>,
    variant: Uuid,
    location: Uuid,
) -> Result<Option<LevelRow>> {
    match relock(tx, locked, variant, location).await {
        Ok(level) => Ok(Some(level)),
        Err(err) if err.code == "insufficient_stock" => Ok(None),
        Err(err) => Err(err),
    }
}

async fn withdraw_incoming(
    tx: &mut Tx,
    doc: &Doc,
    locked: &HashMap<(Uuid, Uuid), Uuid>,
) -> Result<()> {
    for line in &doc.lines {
        if let Some(level) = locked_level(tx, locked, line.variant, doc.destination).await? {
            bump_incoming(tx, level.id, -line.outstanding()).await?;
        }
    }
    Ok(())
}

pub async fn mark_in_transit(tx: &mut Tx, id: Uuid) -> Result<Transfer> {
    let doc = lock(tx, id).await?;
    if doc.status != "draft" {
        return Err(invalid_transition());
    }
    if doc.lines.is_empty() {
        return Err(WorkflowError::new(
            "items_required",
            "add at least one item to the transfer",
        ));
    }
    share_locations(tx).await?;
    require_live(tx, doc.source).await?;
    require_live(tx, doc.destination).await?;
    let variants: Vec<Uuid> = doc.lines.iter().map(|l| l.variant).collect();
    live_variants(tx, &variants).await?;
    let locked = lock_pairs(
        tx,
        &doc.lines,
        &[(doc.source, false), (doc.destination, true)],
    )
    .await?;
    for line in &doc.lines {
        let source = relock(tx, &locked, line.variant, doc.source).await?;
        if i64::from(source.count_on_hand) - i64::from(source.allocated_count)
            < i64::from(line.shipped)
        {
            return Err(WorkflowError::new(
                "insufficient_stock",
                "the source location does not have enough stock",
            ));
        }
        ledger::transfer(
            tx,
            source.id,
            source.count_on_hand,
            "shipped",
            line.shipped,
            "transfer",
            id,
        )
        .await?;
        let destination = relock(tx, &locked, line.variant, doc.destination).await?;
        bump_incoming(tx, destination.id, line.shipped).await?;
    }
    exec(
        tx,
        "UPDATE stock_transfers SET status = 'in_transit', shipped_at = now(), updated_at = now() \
         WHERE store_id = $1 AND id = $2",
        args![id],
    )
    .await?;
    show(tx, id).await
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ReceiptInput {
    pub reference: Option<String>,
    pub notes: Option<String>,
    /// Omitted items accept every outstanding unit.
    pub items: Option<Vec<ReceiptLine>>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ReceiptLine {
    pub line_id: Uuid,
    #[serde(default)]
    pub quantity_accepted: i32,
    #[serde(default)]
    pub quantity_rejected: i32,
    pub rejection_reason: Option<String>,
    pub notes: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Receipt {
    pub id: Uuid,
    pub number: String,
    pub receivable_type: String,
    pub receivable_id: Uuid,
    pub reference: Option<String>,
    pub notes: Option<String>,
    pub received_at: String,
    pub received_by_type: Option<String>,
    pub received_by_id: Option<Uuid>,
    pub items_count: usize,
    pub quantity_accepted: i64,
    pub quantity_rejected: i64,
    pub items: Vec<ReceiptItem>,
    pub stock_transfer: Transfer,
}

#[derive(Clone, Debug, Serialize)]
pub struct ReceiptItem {
    pub id: Uuid,
    pub line_id: Uuid,
    pub quantity_accepted: i32,
    pub quantity_rejected: i32,
    pub rejection_reason: Option<String>,
    pub notes: Option<String>,
}

fn receipt_lines(doc: &Doc, items: Option<Vec<ReceiptLine>>) -> Result<Vec<ReceiptLine>> {
    let Some(items) = items else {
        return Ok(doc
            .lines
            .iter()
            .filter(|l| l.outstanding() > 0)
            .map(|l| ReceiptLine {
                line_id: l.id,
                quantity_accepted: l.outstanding(),
                ..Default::default()
            })
            .collect());
    };
    let known: HashSet<Uuid> = doc.lines.iter().map(|l| l.id).collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for mut item in items {
        if !known.contains(&item.line_id) {
            return Err(WorkflowError::new(
                "item_not_on_document",
                "the line is not on this transfer",
            ));
        }
        if !seen.insert(item.line_id) {
            return Err(WorkflowError::new(
                "repeated_item",
                "each line may appear once",
            ));
        }
        if item.quantity_accepted < 0 || item.quantity_rejected < 0 {
            return Err(WorkflowError::new(
                "invalid_receipt_quantity",
                "quantities cannot be negative",
            ));
        }
        if item.quantity_accepted == 0 && item.quantity_rejected == 0 {
            continue;
        }
        item.rejection_reason = text("rejection_reason", item.rejection_reason.take(), 32)?
            .map(|r| r.to_ascii_lowercase());
        if let Some(reason) = &item.rejection_reason
            && !["damaged", "wrong_item", "expired", "other"].contains(&reason.as_str())
        {
            return Err(WorkflowError::invalid(
                "rejection_reason",
                "is not a rejection reason",
            ));
        }
        if item.quantity_rejected > 0 && item.rejection_reason.is_none() {
            return Err(WorkflowError::new(
                "rejection_reason_required",
                "rejected units need a reason",
            ));
        }
        item.notes = text("notes", item.notes.take(), 2000)?;
        out.push(item);
    }
    Ok(out)
}

pub async fn receive(tx: &mut Tx, id: Uuid, input: ReceiptInput) -> Result<Receipt> {
    let mut doc = lock(tx, id).await?;
    if !doc.in_flight() {
        return Err(invalid_transition());
    }
    share_locations(tx).await?;
    require_live(tx, doc.destination).await?;
    let reference = text("reference", input.reference, 255)?;
    let notes = text("notes", input.notes, 2000)?;
    let entries = receipt_lines(&doc, input.items)?;
    if entries.is_empty() {
        return Err(WorkflowError::new(
            "no_items_received",
            "no units were received",
        ));
    }
    let receipt = Uuid::now_v7();
    let number = number(tx, "stock_receipt", "SR").await?;
    let (by_type, by_id) = ledger::actor(tx);
    let (by_type, by_id) = (by_type.to_string(), by_id);
    exec(
        tx,
        "INSERT INTO stock_receipts (id, store_id, number, stock_transfer_id, reference, notes, received_at, \
         received_by_type, received_by_id, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, now(), $7, $8, now(), now())",
        args![receipt, number.as_str(), id, &reference, &notes, by_type.as_str(), by_id],
    )
    .await?;

    let before: Vec<i32> = doc.lines.iter().map(Line::outstanding).collect();
    let mut accepted: HashMap<Uuid, i32> = HashMap::new();
    let mut items = Vec::with_capacity(entries.len());
    for entry in entries {
        let line = doc
            .lines
            .iter_mut()
            .find(|l| l.id == entry.line_id)
            .expect("checked line");
        line.received = line
            .received
            .checked_add(entry.quantity_accepted)
            .ok_or_else(overflow)?;
        line.rejected = line
            .rejected
            .checked_add(entry.quantity_rejected)
            .ok_or_else(overflow)?;
        // Recount adds both counters in SQL as one integer.
        line.received
            .checked_add(line.rejected)
            .ok_or_else(overflow)?;
        exec(
            tx,
            "UPDATE stock_transfer_items SET quantity_received = $3, quantity_rejected = $4, updated_at = now() \
             WHERE store_id = $1 AND id = $2",
            args![line.id, line.received, line.rejected],
        )
        .await?;
        let item_id = Uuid::now_v7();
        exec(
            tx,
            "INSERT INTO stock_receipt_items (id, store_id, stock_receipt_id, stock_transfer_item_id, \
             quantity_accepted, quantity_rejected, rejection_reason, notes, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, $5, $6, $7, $8, now(), now())",
            args![
                item_id,
                receipt,
                entry.line_id,
                entry.quantity_accepted,
                entry.quantity_rejected,
                &entry.rejection_reason,
                &entry.notes
            ],
        )
        .await?;
        accepted.insert(line.id, entry.quantity_accepted);
        items.push(ReceiptItem {
            id: item_id,
            line_id: entry.line_id,
            quantity_accepted: entry.quantity_accepted,
            quantity_rejected: entry.quantity_rejected,
            rejection_reason: entry.rejection_reason,
            notes: entry.notes,
        });
    }

    let status = if doc.lines.iter().any(|l| l.settled() > i64::from(l.shipped)) {
        "over_received"
    } else if doc.lines.iter().all(|l| l.outstanding() == 0) {
        "received"
    } else {
        "partially_received"
    };
    let done = status != "partially_received";
    let locked = lock_pairs(tx, &doc.lines, &[(doc.destination, true)]).await?;
    for (line, before) in doc.lines.iter().zip(before) {
        let level = relock(tx, &locked, line.variant, doc.destination).await?;
        let after = if done { 0 } else { line.outstanding() };
        bump_incoming(tx, level.id, after - before).await?;
        let units = accepted.get(&line.id).copied().unwrap_or(0);
        ledger::transfer(
            tx,
            level.id,
            level.count_on_hand,
            "received",
            units,
            "transfer",
            id,
        )
        .await?;
    }
    let received_at = if done { ", received_at = now()" } else { "" };
    exec(
        tx,
        &format!("UPDATE stock_transfers SET status = $3{received_at}, updated_at = now() WHERE store_id = $1 AND id = $2"),
        args![id, status],
    )
    .await?;
    let row = one(
        tx,
        &format!(
            "SELECT {} FROM stock_receipts WHERE store_id = $1 AND id = $2",
            ts(tx, "received_at", "received_at")
        ),
        args![receipt],
    )
    .await?
    .ok_or_else(|| not_found("stock receipt"))?;
    Ok(Receipt {
        id: receipt,
        number,
        receivable_type: "stock_transfer".into(),
        receivable_id: id,
        reference,
        notes,
        received_at: get(&row, "received_at")?,
        received_by_type: Some(by_type),
        received_by_id: by_id,
        items_count: items.len(),
        quantity_accepted: items.iter().map(|i| i64::from(i.quantity_accepted)).sum(),
        quantity_rejected: items.iter().map(|i| i64::from(i.quantity_rejected)).sum(),
        items,
        stock_transfer: show(tx, id).await?,
    })
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct CloseInput {
    pub reason: Option<String>,
}

/// Finish a partly received transfer and give up on the units still outstanding.
pub async fn close(tx: &mut Tx, id: Uuid, input: CloseInput) -> Result<Transfer> {
    let doc = lock(tx, id).await?;
    if doc.status != "partially_received" {
        return Err(invalid_transition());
    }
    let reason = text("reason", input.reason, 255)?;
    share_locations(tx).await?;
    let locked = lock_pairs(tx, &doc.lines, &[(doc.destination, false)]).await?;
    withdraw_incoming(tx, &doc, &locked).await?;
    exec(
        tx,
        "UPDATE stock_transfers SET status = 'received', received_at = now(), closed_short_at = now(), \
         close_reason = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id, reason],
    )
    .await?;
    show(tx, id).await
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct CancelInput {
    pub on_in_transit: Option<String>,
    pub reason: Option<String>,
}

pub async fn cancel(tx: &mut Tx, id: Uuid, input: CancelInput) -> Result<Transfer> {
    let doc = lock(tx, id).await?;
    if doc.status != "draft" && !doc.in_flight() {
        return Err(invalid_transition());
    }
    let mut reason = text("reason", input.reason, 255)?;
    let outcome = text("on_in_transit", input.on_in_transit, 32)?.map(|o| o.to_ascii_lowercase());
    if let Some(outcome) = &outcome
        && !["restock", "write_off"].contains(&outcome.as_str())
    {
        return Err(WorkflowError::invalid(
            "on_in_transit",
            "must be restock or write_off",
        ));
    }
    if doc.in_flight() {
        let outcome = outcome.ok_or_else(|| {
            WorkflowError::new(
                "in_transit_resolution_required",
                "choose restock or write_off for units in transit",
            )
        })?;
        let restock = outcome == "restock";
        share_locations(tx).await?;
        let mut at = vec![(doc.destination, false)];
        if restock {
            require_live(tx, doc.source).await?;
            at.push((doc.source, true));
        } else if reason.is_none() {
            reason = Some("lost_in_transit".into());
        }
        let locked = lock_pairs(tx, &doc.lines, &at).await?;
        withdraw_incoming(tx, &doc, &locked).await?;
        if restock {
            for line in &doc.lines {
                let source = relock(tx, &locked, line.variant, doc.source).await?;
                ledger::transfer(
                    tx,
                    source.id,
                    source.count_on_hand,
                    "received",
                    line.outstanding(),
                    "transfer_canceled",
                    doc.id,
                )
                .await?;
            }
        }
    }
    exec(
        tx,
        "UPDATE stock_transfers SET status = 'canceled', close_reason = $3, updated_at = now() \
         WHERE store_id = $1 AND id = $2",
        args![id, reason],
    )
    .await?;
    show(tx, id).await
}
