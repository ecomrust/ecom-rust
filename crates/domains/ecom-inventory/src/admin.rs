//! Staff-facing reads and writes of stock locations, levels, movements, and reservations.

use std::collections::HashMap;

use ecom_db::Dialect;
use ecom_db::dialect::rfc3339_expr;
use ecom_kernel::Tx;
use ecom_kernel::ports::dto::{LevelInfo, LocationAddress, LocationInfo, WorkflowError};
use sea_orm::QueryResult;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::sql::{
    Arg, Query, all, args, begin_write, contains, exec, flag, for_update, get, one, opt_uid, uid,
};
use crate::{bump_reserved, ledger, lock_level_id, lock_or_create, relock};

pub(crate) type Result<T> = std::result::Result<T, WorkflowError>;

pub(crate) fn not_found(what: &str) -> WorkflowError {
    WorkflowError::new("not_found", format!("{what} was not found"))
}

#[derive(Clone, Copy, Debug)]
pub struct Paging {
    pub cursor: Option<Uuid>,
    pub limit: i32,
}

pub struct Page<T> {
    pub data: Vec<T>,
    pub next_cursor: Option<Uuid>,
}

/// Finish a filtered query with keyset paging on `id`.
pub(crate) async fn page<T>(
    tx: &Tx,
    mut q: Query,
    id: &str,
    paging: Paging,
    newest_first: bool,
    read: impl Fn(&QueryResult) -> Result<(Uuid, T)>,
) -> Result<Page<T>> {
    let (cmp, dir) = if newest_first {
        ("<", "DESC")
    } else {
        (">", "ASC")
    };
    if let Some(cursor) = paging.cursor {
        let n = q.bind(cursor);
        q.sql.push_str(&format!(" AND {id} {cmp} {n}"));
    }
    let n = q.bind(paging.limit + 1);
    q.sql.push_str(&format!(" ORDER BY {id} {dir} LIMIT {n}"));
    let rows = all(tx, &q.sql, q.args).await?;
    let mut items = rows.iter().map(read).collect::<Result<Vec<_>>>()?;
    let limit = paging.limit as usize;
    let next_cursor = (items.len() > limit).then(|| items[limit - 1].0);
    items.truncate(limit);
    Ok(Page {
        data: items.into_iter().map(|(_, item)| item).collect(),
        next_cursor,
    })
}

pub(crate) fn ts(tx: &Tx, column: &str, alias: &str) -> String {
    format!("{} AS {alias}", rfc3339_expr(tx.dialect(), column))
}

pub(crate) fn text(field: &'static str, raw: Option<String>, max: usize) -> Result<Option<String>> {
    let Some(raw) = raw else { return Ok(None) };
    let value = raw.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if value.chars().count() > max || value.contains('\0') {
        return Err(WorkflowError::invalid(
            field,
            format!("must be at most {max} characters"),
        ));
    }
    Ok(Some(value.to_string()))
}

// Locations

const ADDRESS: [&str; 9] = [
    "company",
    "address1",
    "address2",
    "city",
    "state_code",
    "state_name",
    "postal_code",
    "country_code",
    "phone",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Location {
    pub id: Uuid,
    pub name: String,
    pub kind: String,
    pub is_default: bool,
    pub active: bool,
    pub company: Option<String>,
    pub address1: Option<String>,
    pub address2: Option<String>,
    pub city: Option<String>,
    pub state_code: Option<String>,
    pub state_name: Option<String>,
    pub postal_code: Option<String>,
    pub country_code: Option<String>,
    pub phone: Option<String>,
    pub pickup_enabled: bool,
    pub pickup_stock_policy: String,
    pub pickup_ready_in_minutes: Option<i32>,
    pub pickup_instructions: Option<String>,
    pub returns_enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

impl Location {
    fn address(&self) -> [&Option<String>; 9] {
        [
            &self.company,
            &self.address1,
            &self.address2,
            &self.city,
            &self.state_code,
            &self.state_name,
            &self.postal_code,
            &self.country_code,
            &self.phone,
        ]
    }

    fn address_mut(&mut self) -> [&mut Option<String>; 9] {
        [
            &mut self.company,
            &mut self.address1,
            &mut self.address2,
            &mut self.city,
            &mut self.state_code,
            &mut self.state_name,
            &mut self.postal_code,
            &mut self.country_code,
            &mut self.phone,
        ]
    }
}

fn location_select(tx: &Tx) -> String {
    format!(
        "SELECT id, seller_id, name, kind, is_default, active, {}, pickup_enabled, pickup_stock_policy, \
         pickup_ready_in_minutes, pickup_instructions, returns_enabled, {}, {} \
         FROM stock_locations WHERE store_id = $1 AND deleted_at IS NULL",
        ADDRESS.join(", "),
        ts(tx, "created_at", "created_at"),
        ts(tx, "updated_at", "updated_at"),
    )
}

fn location(tx: &Tx, row: &QueryResult) -> Result<Location> {
    Ok(Location {
        id: uid(tx, row, "id")?,
        name: get(row, "name")?,
        kind: get(row, "kind")?,
        is_default: flag(row, "is_default")?,
        active: flag(row, "active")?,
        company: get(row, "company")?,
        address1: get(row, "address1")?,
        address2: get(row, "address2")?,
        city: get(row, "city")?,
        state_code: get(row, "state_code")?,
        state_name: get(row, "state_name")?,
        postal_code: get(row, "postal_code")?,
        country_code: get(row, "country_code")?,
        phone: get(row, "phone")?,
        pickup_enabled: flag(row, "pickup_enabled")?,
        pickup_stock_policy: get(row, "pickup_stock_policy")?,
        pickup_ready_in_minutes: get(row, "pickup_ready_in_minutes")?,
        pickup_instructions: get(row, "pickup_instructions")?,
        returns_enabled: flag(row, "returns_enabled")?,
        created_at: get(row, "created_at")?,
        updated_at: get(row, "updated_at")?,
    })
}

/// Location names, including deleted locations, for records that still refer to them.
pub async fn location_names(tx: &Tx, ids: &[Uuid]) -> Result<HashMap<Uuid, String>> {
    let mut out = HashMap::new();
    for chunk in ids.chunks(500) {
        let mut q = Query::new("");
        let list = q.ids(chunk);
        let sql = format!("SELECT id, name FROM stock_locations WHERE store_id = $1 AND id IN ({list})");
        for row in all(tx, &sql, q.args).await? {
            out.insert(uid(tx, &row, "id")?, get(&row, "name")?);
        }
    }
    Ok(out)
}

pub(crate) async fn store_location_named(tx: &Tx, name: &str) -> Result<Option<LocationInfo>> {
    let row = one(
        tx,
        "SELECT id FROM stock_locations WHERE store_id = $1 AND seller_id IS NULL AND deleted_at IS NULL AND lower(name) = lower($2) ORDER BY id LIMIT 1",
        args![name],
    )
    .await?;
    match row {
        Some(row) => Ok(locations_of(tx, &[uid(tx, &row, "id")?]).await?.into_values().next()),
        None => Ok(None),
    }
}

pub(crate) async fn store_locations(tx: &Tx) -> Result<Vec<LocationInfo>> {
    let rows = all(tx, "SELECT id FROM stock_locations WHERE store_id = $1 AND seller_id IS NULL AND deleted_at IS NULL ORDER BY id", vec![]).await?;
    let ids = rows.iter().map(|row| uid(tx, row, "id")).collect::<Result<Vec<_>>>()?;
    let mut found = locations_of(tx, &ids).await?;
    Ok(ids.iter().filter_map(|id| found.remove(id)).collect())
}

pub(crate) async fn locations_of(tx: &Tx, ids: &[Uuid]) -> Result<HashMap<Uuid, LocationInfo>> {
    let mut out = HashMap::new();
    for chunk in ids.chunks(500) {
        let mut q = Query::new("");
        let list = q.ids(chunk);
        for row in all(
            tx,
            &format!("{} AND id IN ({list})", location_select(tx)),
            q.args,
        )
        .await?
        {
            let l = location(tx, &row)?;
            out.insert(
                l.id,
                LocationInfo {
                    id: l.id,
                    seller_id: opt_uid(tx, &row, "seller_id")?,
                    name: l.name,
                    kind: l.kind,
                    is_default: l.is_default,
                    active: l.active,
                    pickup_enabled: l.pickup_enabled,
                    returns_enabled: l.returns_enabled,
                    address: LocationAddress {
                        company: l.company,
                        address1: l.address1,
                        address2: l.address2,
                        city: l.city,
                        state_code: l.state_code,
                        state_name: l.state_name,
                        postal_code: l.postal_code,
                        country_code: l.country_code,
                        phone: l.phone,
                    },
                },
            );
        }
    }
    Ok(out)
}

pub async fn list_locations(tx: &Tx, search: &str, paging: Paging) -> Result<Page<Location>> {
    let mut q = Query::new(location_select(tx));
    if let Some(pattern) = contains(search)? {
        let n = q.bind(pattern);
        q.sql.push_str(&format!(
            " AND (lower(name) LIKE lower({n}) ESCAPE '!' OR lower(city) LIKE lower({n}) ESCAPE '!')"
        ));
    }
    page(tx, q, "id", paging, false, |row| {
        location(tx, row).map(|l| (l.id, l))
    })
    .await
}

pub async fn get_location(tx: &Tx, id: Uuid) -> Result<Location> {
    let row = one(
        tx,
        &format!("{} AND id = $2", location_select(tx)),
        args![id],
    )
    .await?
    .ok_or_else(|| not_found("stock location"))?;
    location(tx, &row)
}

/// Serialize location writers of one store, so name checks and default swaps cannot race.
async fn lock_locations(tx: &Tx) -> Result<()> {
    begin_write(tx).await?;
    if tx.dialect() == Dialect::Postgres {
        exec(
            tx,
            "SELECT pg_advisory_xact_lock(hashtextextended('stock_locations:' || $1::text, 0))",
            vec![],
        )
        .await?;
    }
    Ok(())
}

pub(crate) async fn share_locations(tx: &Tx) -> Result<()> {
    if tx.dialect() == Dialect::Postgres {
        exec(
            tx,
            "SELECT pg_advisory_xact_lock_shared(hashtextextended('stock_locations:' || $1::text, 0))",
            vec![],
        )
        .await?;
    }
    Ok(())
}

async fn lock_location(tx: &Tx, id: Uuid) -> Result<Location> {
    let row = one(
        tx,
        &format!("{} AND id = $2{}", location_select(tx), for_update(tx)),
        args![id],
    )
    .await?
    .ok_or_else(|| not_found("stock location"))?;
    location(tx, &row)
}

const LOCATION_FIELDS: [&str; 9] = [
    "name",
    "kind",
    "is_default",
    "active",
    "pickup_enabled",
    "pickup_stock_policy",
    "pickup_ready_in_minutes",
    "pickup_instructions",
    "returns_enabled",
];

fn patch_location(current: &Location, patch: &Map<String, Value>) -> Result<Location> {
    let mut merged = serde_json::to_value(current)
        .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
    for field in LOCATION_FIELDS.iter().chain(ADDRESS.iter()) {
        if let Some(value) = patch.get(*field) {
            merged[*field] = value.clone();
        }
    }
    let mut next: Location = serde_json::from_value(merged)
        .map_err(|e| WorkflowError::new("validation_error", e.to_string()))?;
    // The seeded default location carries the store name, which has no length limit.
    if patch.contains_key("name") || current.name.is_empty() {
        next.name = next.name.split_whitespace().collect::<Vec<_>>().join(" ");
        if next.name.is_empty() || next.name.chars().count() > 255 || next.name.contains('\0') {
            return Err(WorkflowError::invalid(
                "name",
                "must be 1 to 255 characters",
            ));
        }
    }
    if next.is_default && !next.active {
        return Err(WorkflowError::new(
            "inactive_default_location",
            "the default stock location must be active",
        ));
    }
    next.kind = next.kind.trim().to_ascii_lowercase();
    if !["warehouse", "store", "fulfillment_center"].contains(&next.kind.as_str()) {
        return Err(WorkflowError::invalid("kind", "is not a location kind"));
    }
    next.pickup_stock_policy = next.pickup_stock_policy.trim().to_ascii_lowercase();
    // Locations saved before the policy narrowed to local stay editable.
    if next.pickup_stock_policy == "any" && !patch.contains_key("pickup_stock_policy") {
        next.pickup_stock_policy = "local".into();
    }
    if next.pickup_stock_policy != "local" {
        return Err(WorkflowError::invalid(
            "pickup_stock_policy",
            "must be local",
        ));
    }
    if next.pickup_ready_in_minutes.is_some_and(|m| m < 0) {
        return Err(WorkflowError::invalid(
            "pickup_ready_in_minutes",
            "cannot be negative",
        ));
    }
    next.pickup_instructions = text("pickup_instructions", next.pickup_instructions.take(), 2000)?;
    for (field, value) in ADDRESS.iter().zip(next.address_mut()) {
        *value = text(field, value.take(), 255)?;
    }
    if let Some(code) = next.country_code.as_mut() {
        *code = code.to_ascii_uppercase();
        if code.len() != 2 || !code.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(WorkflowError::invalid(
                "country_code",
                "must be a two-letter country code",
            ));
        }
    }
    Ok(next)
}

async fn name_free(tx: &Tx, next: &Location) -> Result<()> {
    let taken = one(
        tx,
        "SELECT id FROM stock_locations WHERE store_id = $1 AND lower(name) = lower($2) AND id <> $3 \
         AND seller_id IS NULL AND deleted_at IS NULL",
        args![next.name.as_str(), next.id],
    )
    .await?;
    match taken {
        Some(_) => Err(WorkflowError::new(
            "name_taken",
            "a stock location already has this name",
        )),
        None => Ok(()),
    }
}

async fn save_location(tx: &Tx, next: &Location) -> Result<Location> {
    name_free(tx, next).await?;
    if next.is_default {
        exec(
            tx,
            "UPDATE stock_locations SET is_default = $3, updated_at = now() \
             WHERE store_id = $1 AND id <> $2 AND is_default AND seller_id IS NULL AND deleted_at IS NULL",
            args![next.id, false],
        )
        .await?;
    }
    let mut q = Query::new("UPDATE stock_locations SET updated_at = now()");
    let mut set = |column: &str, value: Arg| {
        let n = q.bind(value);
        q.sql.push_str(&format!(", {column} = {n}"));
    };
    set("name", next.name.as_str().into());
    set("kind", next.kind.as_str().into());
    set("is_default", next.is_default.into());
    set("active", next.active.into());
    set("pickup_enabled", next.pickup_enabled.into());
    set(
        "pickup_stock_policy",
        next.pickup_stock_policy.as_str().into(),
    );
    set(
        "pickup_ready_in_minutes",
        next.pickup_ready_in_minutes.into(),
    );
    set("pickup_instructions", (&next.pickup_instructions).into());
    set("returns_enabled", next.returns_enabled.into());
    for (column, value) in ADDRESS.iter().zip(next.address()) {
        set(column, value.into());
    }
    let n = q.bind(next.id);
    q.sql
        .push_str(&format!(" WHERE store_id = $1 AND id = {n}"));
    exec(tx, &q.sql, q.args).await?;
    get_location(tx, next.id).await
}

pub async fn create_location(tx: &mut Tx, input: &Map<String, Value>) -> Result<Location> {
    lock_locations(tx).await?;
    let id = Uuid::now_v7();
    let blank = Location {
        id,
        name: String::new(),
        kind: "warehouse".into(),
        is_default: false,
        active: true,
        company: None,
        address1: None,
        address2: None,
        city: None,
        state_code: None,
        state_name: None,
        postal_code: None,
        country_code: None,
        phone: None,
        pickup_enabled: false,
        pickup_stock_policy: "local".into(),
        pickup_ready_in_minutes: None,
        pickup_instructions: None,
        returns_enabled: true,
        created_at: String::new(),
        updated_at: String::new(),
    };
    let next = patch_location(&blank, input)?;
    name_free(tx, &next).await?;
    exec(
        tx,
        "INSERT INTO stock_locations (id, store_id, name, created_at, updated_at) VALUES ($2, $1, $3, now(), now())",
        args![id, next.name.as_str()],
    )
    .await?;
    save_location(tx, &next).await
}

pub async fn update_location(
    tx: &mut Tx,
    id: Uuid,
    patch: &Map<String, Value>,
) -> Result<Location> {
    lock_locations(tx).await?;
    let current = lock_location(tx, id).await?;
    let next = patch_location(&current, patch)?;
    if current.is_default && !next.is_default {
        return Err(default_location());
    }
    save_location(tx, &next).await
}

fn default_location() -> WorkflowError {
    WorkflowError::new("default_location", "the default stock location must stay")
}

pub async fn delete_location(tx: &mut Tx, id: Uuid) -> Result<()> {
    lock_locations(tx).await?;
    let current = lock_location(tx, id).await?;
    if current.is_default {
        return Err(default_location());
    }
    let rows = all(
        tx,
        "SELECT id FROM stock_levels WHERE store_id = $1 AND stock_location_id = $2 \
         AND deleted_at IS NULL ORDER BY variant_id, id",
        args![id],
    )
    .await?;
    for row in rows {
        retire_level(tx, uid(tx, &row, "id")?).await?;
    }
    exec(
        tx,
        "UPDATE stock_locations SET deleted_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id],
    )
    .await?;
    Ok(())
}

// Levels

#[derive(Clone, Debug, Serialize)]
pub struct Level {
    pub id: Uuid,
    pub stock_location_id: Uuid,
    pub stock_location_name: String,
    pub variant_id: Uuid,
    pub product_id: Uuid,
    pub variant_name: String,
    pub variant_sku: Option<String>,
    pub options_text: String,
    pub count_on_hand: i32,
    pub allocated_count: i32,
    pub reserved_count: i32,
    pub incoming_count: i32,
    pub available_count: i32,
    pub purchasable_count: i32,
    pub backorderable: bool,
    pub created_at: String,
    pub updated_at: String,
}

fn level_select(tx: &Tx) -> String {
    format!(
        "SELECT l.id, l.stock_location_id, s.name AS location_name, l.variant_id, v.product_id, \
         p.name AS product_name, v.sku, l.count_on_hand, l.allocated_count, l.reserved_count, \
         l.incoming_count, l.backorderable, {}, {} FROM stock_levels l \
         JOIN stock_locations s ON s.store_id = l.store_id AND s.id = l.stock_location_id \
         JOIN variants v ON v.store_id = l.store_id AND v.id = l.variant_id \
         JOIN products p ON p.store_id = v.store_id AND p.id = v.product_id \
         WHERE l.store_id = $1 AND l.deleted_at IS NULL AND v.deleted_at IS NULL AND p.deleted_at IS NULL",
        ts(tx, "l.created_at", "created_at"),
        ts(tx, "l.updated_at", "updated_at"),
    )
}

fn level(tx: &Tx, row: &QueryResult) -> Result<Level> {
    let on_hand: i32 = get(row, "count_on_hand")?;
    let allocated: i32 = get(row, "allocated_count")?;
    let reserved: i32 = get(row, "reserved_count")?;
    let available = on_hand.saturating_sub(allocated);
    Ok(Level {
        id: uid(tx, row, "id")?,
        stock_location_id: uid(tx, row, "stock_location_id")?,
        stock_location_name: get(row, "location_name")?,
        variant_id: uid(tx, row, "variant_id")?,
        product_id: uid(tx, row, "product_id")?,
        variant_name: get(row, "product_name")?,
        variant_sku: get(row, "sku")?,
        options_text: String::new(),
        count_on_hand: on_hand,
        allocated_count: allocated,
        reserved_count: reserved,
        incoming_count: get(row, "incoming_count")?,
        available_count: available,
        purchasable_count: available.saturating_sub(reserved),
        backorderable: flag(row, "backorderable")?,
        created_at: get(row, "created_at")?,
        updated_at: get(row, "updated_at")?,
    })
}

pub(crate) async fn levels_of(tx: &Tx, variants: &[Uuid]) -> Result<HashMap<Uuid, Vec<LevelInfo>>> {
    let mut out: HashMap<Uuid, Vec<LevelInfo>> = HashMap::new();
    for chunk in variants.chunks(500) {
        let mut q = Query::new("");
        let list = q.ids(chunk);
        let rows = all(
            tx,
            &format!(
                "SELECT id, stock_location_id, variant_id, count_on_hand, allocated_count, reserved_count, \
                 incoming_count, backorderable FROM stock_levels \
                 WHERE store_id = $1 AND variant_id IN ({list}) AND deleted_at IS NULL ORDER BY id"
            ),
            q.args,
        )
        .await?;
        for row in rows {
            let variant_id = uid(tx, &row, "variant_id")?;
            out.entry(variant_id).or_default().push(LevelInfo {
                id: uid(tx, &row, "id")?,
                stock_location_id: uid(tx, &row, "stock_location_id")?,
                variant_id,
                count_on_hand: get(&row, "count_on_hand")?,
                allocated_count: get(&row, "allocated_count")?,
                reserved_count: get(&row, "reserved_count")?,
                incoming_count: get(&row, "incoming_count")?,
                backorderable: flag(&row, "backorderable")?,
            });
        }
    }
    Ok(out)
}

fn variant_search(q: &mut Query, search: &str) -> Result<()> {
    if let Some(pattern) = contains(search)? {
        let n = q.bind(pattern);
        q.sql.push_str(&format!(
            " AND (lower(p.name) LIKE lower({n}) ESCAPE '!' OR lower(v.sku) LIKE lower({n}) ESCAPE '!')"
        ));
    }
    Ok(())
}

pub async fn list_levels(
    tx: &Tx,
    search: &str,
    location: Option<Uuid>,
    paging: Paging,
) -> Result<Page<Level>> {
    let mut q = Query::new(level_select(tx));
    variant_search(&mut q, search)?;
    if let Some(location) = location {
        let n = q.bind(location);
        q.sql.push_str(&format!(" AND l.stock_location_id = {n}"));
    }
    let mut page = page(tx, q, "l.id", paging, false, |row| {
        level(tx, row).map(|l| (l.id, l))
    })
    .await?;
    let ids: Vec<Uuid> = page.data.iter().map(|l| l.variant_id).collect();
    let options = options_texts(tx, &ids).await?;
    for level in &mut page.data {
        level.options_text = options.get(&level.variant_id).cloned().unwrap_or_default();
    }
    Ok(page)
}

/// Each variant's options as `Type: Value` pairs, in the catalog's order.
pub(crate) async fn options_texts(tx: &Tx, variants: &[Uuid]) -> Result<HashMap<Uuid, String>> {
    let mut out: HashMap<Uuid, String> = HashMap::new();
    if variants.is_empty() {
        return Ok(out);
    }
    let mut q = Query::new("");
    let list = q.ids(variants);
    let rows = all(
        tx,
        &format!(
            "SELECT vo.variant_id, t.label AS type_label, o.label FROM variant_option_values vo \
             JOIN variants v ON v.store_id = vo.store_id AND v.id = vo.variant_id \
             JOIN option_values o ON o.store_id = vo.store_id AND o.id = vo.option_value_id \
             JOIN option_types t ON t.store_id = o.store_id AND t.id = o.option_type_id \
             LEFT JOIN product_option_types l ON l.store_id = t.store_id AND l.option_type_id = t.id \
               AND l.product_id = v.product_id \
             WHERE vo.store_id = $1 AND vo.variant_id IN ({list}) \
             ORDER BY vo.variant_id, l.id, t.position, t.id, o.position, o.id"
        ),
        q.args,
    )
    .await?;
    for row in rows {
        let pair = format!(
            "{}: {}",
            get::<String>(&row, "type_label")?,
            get::<String>(&row, "label")?
        );
        let text = out.entry(uid(tx, &row, "variant_id")?).or_default();
        if !text.is_empty() {
            text.push_str(", ");
        }
        text.push_str(&pair);
    }
    Ok(out)
}

pub async fn get_level(tx: &Tx, id: Uuid) -> Result<Level> {
    let row = one(
        tx,
        &format!("{} AND l.id = $2", level_select(tx)),
        args![id],
    )
    .await?
    .ok_or_else(|| not_found("stock level"))?;
    let mut level = level(tx, &row)?;
    level.options_text = options_texts(tx, &[level.variant_id])
        .await?
        .remove(&level.variant_id)
        .unwrap_or_default();
    Ok(level)
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Correction {
    pub adjustment: Option<i32>,
    pub count_on_hand: Option<i32>,
    pub reason: Option<String>,
}

impl Correction {
    fn check(&self) -> Result<Option<String>> {
        if self.adjustment.is_some() && self.count_on_hand.is_some() {
            return Err(WorkflowError::new(
                "conflicting_correction",
                "send adjustment or count_on_hand, not both",
            ));
        }
        if self.count_on_hand.is_some_and(|count| count < 0) {
            return Err(WorkflowError::new(
                "negative_stock",
                "on-hand stock cannot go below zero",
            ));
        }
        text("reason", self.reason.clone(), 255)
    }

    async fn apply(&self, tx: &Tx, level_id: Uuid, current: i32, fallback: &str) -> Result<bool> {
        let reason = self.check()?;
        let delta = match (self.adjustment, self.count_on_hand) {
            (Some(delta), _) => delta,
            (None, Some(count)) => count.checked_sub(current).ok_or_else(|| {
                WorkflowError::new("quantity_overflow", "stock quantity is too large")
            })?,
            (None, None) => 0,
        };
        ledger::adjust(
            tx,
            level_id,
            current,
            delta,
            reason.as_deref().unwrap_or(fallback),
        )
        .await?;
        Ok(delta != 0)
    }
}

/// Lock a live level and return its on-hand count.
async fn lock_live_level(tx: &mut Tx, id: Uuid) -> Result<i32> {
    begin_write(tx).await?;
    lock_level_id(tx, id).await?;
    let row = one(
        tx,
        "SELECT count_on_hand FROM stock_levels WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
        args![id],
    )
    .await?
    .ok_or_else(|| not_found("stock level"))?;
    get(&row, "count_on_hand")
}

pub async fn update_level(tx: &mut Tx, id: Uuid, correction: &Correction) -> Result<Level> {
    correction.check()?;
    let current = lock_live_level(tx, id).await?;
    correction
        .apply(tx, id, current, "manual_adjustment")
        .await?;
    get_level(tx, id).await
}

pub async fn delete_level(tx: &mut Tx, id: Uuid) -> Result<()> {
    lock_live_level(tx, id).await?;
    let awaited = one(
        tx,
        "SELECT i.id FROM stock_levels l \
         JOIN stock_transfer_items i ON i.store_id = l.store_id AND i.variant_id = l.variant_id \
         JOIN stock_transfers t ON t.store_id = i.store_id AND t.id = i.stock_transfer_id \
         WHERE l.store_id = $1 AND l.id = $2 AND t.destination_location_id = l.stock_location_id \
         AND t.status IN ('in_transit', 'partially_received') \
         AND i.quantity_shipped > i.quantity_received + i.quantity_rejected LIMIT 1",
        args![id],
    )
    .await?;
    if awaited.is_some() {
        return Err(WorkflowError::new(
            "incoming_stock",
            "this stock level still has units in transit",
        ));
    }
    retire_level(tx, id).await
}

/// Release a level's cart holds and soft-delete it. Order allocations stay for cancellation.
async fn retire_level(tx: &mut Tx, id: Uuid) -> Result<()> {
    lock_live_level(tx, id).await?;
    let holds = all(
        tx,
        "DELETE FROM stock_reservations WHERE store_id = $1 AND stock_level_id = $2 \
         AND cart_id IS NOT NULL AND order_id IS NULL RETURNING quantity",
        args![id],
    )
    .await?;
    let mut freed = 0;
    for row in holds {
        freed += get::<i32>(&row, "quantity")?;
    }
    if freed > 0 {
        bump_reserved(tx, id, -freed).await?;
        ledger::reserved(tx, id, -freed, "level_deleted", None).await?;
    }
    exec(
        tx,
        "UPDATE stock_levels SET deleted_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id],
    )
    .await?;
    Ok(())
}

#[derive(Clone, Debug, Deserialize)]
pub struct BulkRow {
    pub variant_id: Uuid,
    pub stock_location_id: Uuid,
    #[serde(flatten)]
    pub correction: Correction,
}

/// Create or correct levels. Returns how many levels were created or changed.
pub async fn bulk_upsert(tx: &mut Tx, rows: &[BulkRow]) -> Result<u32> {
    if rows.is_empty() || rows.len() > 1000 {
        return Err(WorkflowError::invalid(
            "stock_levels",
            "must hold 1 to 1000 rows",
        ));
    }
    begin_write(tx).await?;
    let mut latest: std::collections::BTreeMap<(Uuid, Uuid), &Correction> = Default::default();
    for row in rows {
        row.correction.check()?;
        latest.insert((row.variant_id, row.stock_location_id), &row.correction);
    }
    let mut locations: Vec<Uuid> = latest.keys().map(|(_, l)| *l).collect();
    locations.sort();
    locations.dedup();
    // Shared with other upserts and exclusive with location writers, so no location
    // is deleted or switched under the new levels.
    share_locations(tx).await?;
    for location in locations {
        one(
            tx,
            "SELECT id FROM stock_locations WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
            args![location],
        )
        .await?
        .ok_or_else(|| not_found("stock location"))?;
    }
    let mut variants: Vec<Uuid> = latest.keys().map(|(v, _)| *v).collect();
    variants.dedup();
    live_variants(tx, &variants).await?;
    let pairs: Vec<_> = latest.keys().copied().collect();
    let mut existing = std::collections::HashSet::new();
    for &(variant, location) in &pairs {
        let found = one(
            tx,
            "SELECT id FROM stock_levels WHERE store_id = $1 AND variant_id = $2 AND stock_location_id = $3 \
             AND deleted_at IS NULL",
            args![variant, location],
        )
        .await?;
        if found.is_some() {
            existing.insert((variant, location));
        }
    }
    let locked = lock_or_create(tx, &pairs).await?;
    let mut changed = 0;
    for ((variant, location), correction) in latest {
        let level = relock(tx, &locked, variant, location).await?;
        let moved = correction
            .apply(tx, level.id, level.count_on_hand, "inventory_feed")
            .await?;
        if moved || !existing.contains(&(variant, location)) {
            changed += 1;
        }
    }
    Ok(changed)
}

/// Require every distinct variant in `variants` to be live in this store.
pub(crate) async fn live_variants(tx: &Tx, variants: &[Uuid]) -> Result<()> {
    for chunk in variants.chunks(500) {
        let mut q = Query::new("");
        let list = q.ids(chunk);
        let found = all(
            tx,
            &format!(
                "SELECT v.id FROM variants v JOIN products p ON p.store_id = v.store_id AND p.id = v.product_id \
                 WHERE v.store_id = $1 AND v.id IN ({list}) AND v.deleted_at IS NULL AND p.deleted_at IS NULL"
            ),
            q.args,
        )
        .await?;
        if found.len() != chunk.len() {
            return Err(not_found("variant"));
        }
    }
    Ok(())
}

// Movements and reservations

#[derive(Clone, Debug, Serialize)]
pub struct Movement {
    pub id: Uuid,
    pub stock_level_id: Uuid,
    pub stock_location_id: Uuid,
    pub variant_id: Uuid,
    pub kind: String,
    pub quantity: i32,
    pub reason: Option<String>,
    pub order_id: Option<Uuid>,
    pub order_number: Option<String>,
    pub fulfillment_id: Option<Uuid>,
    pub return_id: Option<Uuid>,
    pub stock_transfer_id: Option<Uuid>,
    pub actor_type: Option<String>,
    pub actor_id: Option<Uuid>,
    pub created_at: String,
}

pub async fn list_movements(
    tx: &Tx,
    level: Option<Uuid>,
    paging: Paging,
) -> Result<Page<Movement>> {
    let mut q = Query::new(format!(
        "SELECT m.id, m.stock_level_id, l.stock_location_id, l.variant_id, m.kind, m.quantity, m.reason, \
         m.order_id, o.number AS order_number, m.fulfillment_id, m.return_id, m.stock_transfer_id, \
         m.actor_type, m.actor_id, {} FROM stock_movements m \
         JOIN stock_levels l ON l.store_id = m.store_id AND l.id = m.stock_level_id \
         LEFT JOIN orders o ON o.store_id = m.store_id AND o.id = m.order_id \
         WHERE m.store_id = $1",
        ts(tx, "m.created_at", "created_at"),
    ));
    if let Some(level) = level {
        let n = q.bind(level);
        q.sql.push_str(&format!(" AND m.stock_level_id = {n}"));
    }
    page(tx, q, "m.id", paging, true, |row| {
        let id = uid(tx, row, "id")?;
        Ok((
            id,
            Movement {
                id,
                stock_level_id: uid(tx, row, "stock_level_id")?,
                stock_location_id: uid(tx, row, "stock_location_id")?,
                variant_id: uid(tx, row, "variant_id")?,
                kind: get(row, "kind")?,
                quantity: get(row, "quantity")?,
                reason: get(row, "reason")?,
                order_id: opt_uid(tx, row, "order_id")?,
                order_number: get(row, "order_number")?,
                fulfillment_id: opt_uid(tx, row, "fulfillment_id")?,
                return_id: opt_uid(tx, row, "return_id")?,
                stock_transfer_id: opt_uid(tx, row, "stock_transfer_id")?,
                actor_type: get(row, "actor_type")?,
                actor_id: opt_uid(tx, row, "actor_id")?,
                created_at: get(row, "created_at")?,
            },
        ))
    })
    .await
}

#[derive(Clone, Debug, Serialize)]
pub struct Reservation {
    pub id: Uuid,
    pub stock_level_id: Uuid,
    pub stock_location_id: Uuid,
    pub variant_id: Uuid,
    pub line_item_id: Uuid,
    pub cart_id: Option<Uuid>,
    pub order_id: Option<Uuid>,
    pub quantity: i32,
    pub expires_at: String,
    pub active: bool,
}

pub async fn list_reservations(
    tx: &Tx,
    level: Option<Uuid>,
    paging: Paging,
) -> Result<Page<Reservation>> {
    // Order allocation rows carry an expiry they ignore.
    let mut q = Query::new(format!(
        "SELECT r.id, r.stock_level_id, l.stock_location_id, l.variant_id, r.line_item_id, r.cart_id, \
         r.order_id, r.quantity, {}, \
         CASE WHEN r.order_id IS NOT NULL OR r.expires_at > now() THEN 1 ELSE 0 END AS live \
         FROM stock_reservations r \
         JOIN stock_levels l ON l.store_id = r.store_id AND l.id = r.stock_level_id \
         WHERE r.store_id = $1",
        ts(tx, "r.expires_at", "expires_at"),
    ));
    if let Some(level) = level {
        let n = q.bind(level);
        q.sql.push_str(&format!(" AND r.stock_level_id = {n}"));
    }
    page(tx, q, "r.id", paging, false, |row| {
        let id = uid(tx, row, "id")?;
        Ok((
            id,
            Reservation {
                id,
                stock_level_id: uid(tx, row, "stock_level_id")?,
                stock_location_id: uid(tx, row, "stock_location_id")?,
                variant_id: uid(tx, row, "variant_id")?,
                line_item_id: uid(tx, row, "line_item_id")?,
                cart_id: opt_uid(tx, row, "cart_id")?,
                order_id: opt_uid(tx, row, "order_id")?,
                quantity: get(row, "quantity")?,
                expires_at: get(row, "expires_at")?,
                active: get::<i32>(row, "live")? == 1,
            },
        ))
    })
    .await
}

/// Release one cart hold. A hold that is already gone is left alone.
pub async fn release_reservation(tx: &mut Tx, id: Uuid) -> Result<()> {
    begin_write(tx).await?;
    let Some(row) = one(
        tx,
        "SELECT stock_level_id, order_id FROM stock_reservations WHERE store_id = $1 AND id = $2",
        args![id],
    )
    .await?
    else {
        return Ok(());
    };
    let allocation =
        || WorkflowError::new("not_editable", "order allocations cannot be released here");
    if opt_uid(tx, &row, "order_id")?.is_some() {
        return Err(allocation());
    }
    let level = uid(tx, &row, "stock_level_id")?;
    lock_level_id(tx, level).await?;
    let freed = one(
        tx,
        "DELETE FROM stock_reservations WHERE store_id = $1 AND id = $2 \
         AND cart_id IS NOT NULL AND order_id IS NULL RETURNING quantity",
        args![id],
    )
    .await?;
    match freed {
        Some(row) => {
            let quantity: i32 = get(&row, "quantity")?;
            bump_reserved(tx, level, -quantity).await?;
            ledger::reserved(tx, level, -quantity, "staff_release", None).await
        }
        None => {
            let still = one(
                tx,
                "SELECT id FROM stock_reservations WHERE store_id = $1 AND id = $2",
                args![id],
            )
            .await?;
            if still.is_some() {
                Err(allocation())
            } else {
                Ok(())
            }
        }
    }
}

/// Rebuild reserved and incoming counters from cart holds and transfers in flight.
/// Returns how many levels changed.
pub async fn recount(tx: &mut Tx) -> Result<u32> {
    begin_write(tx).await?;
    let rows = all(
        tx,
        "SELECT l.id, l.variant_id FROM stock_levels l WHERE l.store_id = $1 AND l.deleted_at IS NULL AND ( \
         l.reserved_count <> 0 OR l.incoming_count <> 0 \
         OR EXISTS (SELECT 1 FROM stock_reservations r WHERE r.store_id = l.store_id AND r.stock_level_id = l.id \
           AND r.cart_id IS NOT NULL AND r.order_id IS NULL) \
         OR EXISTS (SELECT 1 FROM stock_transfer_items i JOIN stock_transfers t \
           ON t.store_id = i.store_id AND t.id = i.stock_transfer_id \
           WHERE i.store_id = l.store_id AND i.variant_id = l.variant_id \
           AND t.destination_location_id = l.stock_location_id \
           AND t.status IN ('in_transit', 'partially_received'))) \
         ORDER BY l.variant_id, l.id",
        vec![],
    )
    .await?;
    let mut changed = 0;
    for row in rows {
        let id = uid(tx, &row, "id")?;
        // Locking frees the level's expired cart holds.
        lock_level_id(tx, id).await?;
        let Some(now) = one(
            tx,
            "SELECT l.reserved_count, l.incoming_count, \
             COALESCE((SELECT SUM(r.quantity) FROM stock_reservations r \
               WHERE r.store_id = l.store_id AND r.stock_level_id = l.id \
               AND r.cart_id IS NOT NULL AND r.order_id IS NULL), 0)::bigint AS held, \
             COALESCE((SELECT SUM(i.quantity_shipped - i.quantity_received - i.quantity_rejected) \
               FROM stock_transfer_items i JOIN stock_transfers t \
               ON t.store_id = i.store_id AND t.id = i.stock_transfer_id \
               WHERE i.store_id = l.store_id AND i.variant_id = l.variant_id \
               AND t.destination_location_id = l.stock_location_id \
               AND t.status IN ('in_transit', 'partially_received') \
               AND i.quantity_shipped > i.quantity_received + i.quantity_rejected), 0)::bigint AS awaited \
             FROM stock_levels l WHERE l.store_id = $1 AND l.id = $2 AND l.deleted_at IS NULL",
            args![id],
        )
        .await?
        else {
            continue;
        };
        let reserved: i32 = get(&now, "reserved_count")?;
        let incoming: i32 = get(&now, "incoming_count")?;
        let count = |col| {
            i32::try_from(get::<i64>(&now, col)?)
                .map_err(|_| WorkflowError::new("quantity_overflow", "stock quantity is too large"))
        };
        let (held, awaited) = (count("held")?, count("awaited")?);
        if (held, awaited) == (reserved, incoming) {
            continue;
        }
        exec(
            tx,
            "UPDATE stock_levels SET reserved_count = $3, incoming_count = $4, updated_at = now() \
             WHERE store_id = $1 AND id = $2",
            args![id, held, awaited],
        )
        .await?;
        let delta = held.checked_sub(reserved).ok_or_else(|| {
            WorkflowError::new("quantity_overflow", "stock quantity is too large")
        })?;
        ledger::reserved(tx, id, delta, "recount", None).await?;
        changed += 1;
    }
    Ok(changed)
}

#[derive(Clone, Debug, Serialize)]
pub struct VariantPick {
    pub id: Uuid,
    pub product_id: Uuid,
    pub sku: Option<String>,
    pub product_name: String,
    pub options_text: String,
}

pub async fn search_variants(tx: &Tx, search: &str, paging: Paging) -> Result<Page<VariantPick>> {
    let mut q = Query::new(
        "SELECT v.id, v.product_id, v.sku, p.name FROM variants v \
         JOIN products p ON p.store_id = v.store_id AND p.id = v.product_id \
         WHERE v.store_id = $1 AND v.deleted_at IS NULL AND p.deleted_at IS NULL",
    );
    variant_search(&mut q, search)?;
    let mut page = page(tx, q, "v.id", paging, false, |row| {
        let id = uid(tx, row, "id")?;
        Ok((
            id,
            VariantPick {
                id,
                product_id: uid(tx, row, "product_id")?,
                sku: get(row, "sku")?,
                product_name: get(row, "name")?,
                options_text: String::new(),
            },
        ))
    })
    .await?;
    let ids: Vec<Uuid> = page.data.iter().map(|v| v.id).collect();
    let mut options = options_texts(tx, &ids).await?;
    for variant in &mut page.data {
        variant.options_text = options.remove(&variant.id).unwrap_or_default();
    }
    Ok(page)
}
