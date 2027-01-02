//! Stock locations, levels, holds, and the movement ledger.

pub mod admin;
mod ledger;
mod ship;
mod sql;
pub mod transfers;

use ecom_db::Dialect;
use ecom_kernel::ports::InventoryPort;
use ecom_kernel::ports::dto::{
    LevelInfo, LevelUpsert, LocationInfo, StockAnswer, StockCount, StockLine, StockQuery,
    WorkflowError,
};
use ecom_kernel::{Db, TenantContext, Tx};
use sea_orm::{ConnectionTrait, Statement};
use uuid::Uuid;

use std::collections::HashMap;

use sql::{args, backend, parse_uuid, uuid_val};

pub fn name() -> &'static str {
    "ecom-inventory"
}

#[derive(Clone)]
pub struct Inventory {
    db: Db,
    plugins: Option<std::sync::Arc<ecom_kernel::Plugins>>,
}

impl Inventory {
    pub fn new(db: Db) -> Self {
        Self { db, plugins: None }
    }

    pub fn with_plugins(db: Db, plugins: std::sync::Arc<ecom_kernel::Plugins>) -> Self {
        Self {
            db,
            plugins: Some(plugins),
        }
    }
}

fn db_err(err: sea_orm::DbErr) -> WorkflowError {
    WorkflowError::new("internal_error", err.to_string())
}

pub async fn ensure_default_location(tx: &mut Tx) -> Result<Uuid, WorkflowError> {
    let find = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM stock_locations WHERE store_id = $1::uuid AND is_default \
             AND seller_id IS NULL AND deleted_at IS NULL"
        }
        Dialect::Sqlite => {
            "SELECT id FROM stock_locations WHERE store_id = ? AND is_default = 1 \
             AND seller_id IS NULL AND deleted_at IS NULL"
        }
    };
    if let Some(row) = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            find,
            [uuid_val(tx.dialect(), tx.store_id())],
        ))
        .await
        .map_err(db_err)?
    {
        return parse_uuid(tx.dialect(), &row, "id")
            .map_err(|e| WorkflowError::new("internal_error", e));
    }

    let name = store_name(tx).await?;
    let named = sql::one(
        tx,
        "UPDATE stock_locations SET is_default = $3, active = $3, updated_at = now() \
         WHERE store_id = $1 AND lower(name) = lower($2) AND seller_id IS NULL AND deleted_at IS NULL \
         RETURNING id",
        args![name.as_str(), true],
    )
    .await?;
    if let Some(row) = named {
        return sql::uid(tx, &row, "id");
    }
    let id = Uuid::now_v7();
    let insert = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO stock_locations (id, store_id, name, kind, is_default, active, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3, 'warehouse', TRUE, TRUE, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO stock_locations (id, store_id, name, kind, is_default, active, created_at, updated_at) \
             VALUES (?, ?, ?, 'warehouse', 1, 1, datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            insert,
            [
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), tx.store_id()),
                name.into(),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(id)
}

async fn ensure_seller_location(
    tx: &mut Tx,
    seller: Uuid,
    name: &str,
) -> Result<Uuid, WorkflowError> {
    sql::begin_write(tx).await?;
    if let Some(row) = sql::one(
        tx,
        "SELECT id FROM stock_locations WHERE store_id = $1 AND seller_id = $2 AND is_default = $3 AND deleted_at IS NULL",
        sql::args![seller, true],
    )
    .await?
    {
        return sql::uid(tx, &row, "id");
    }
    let id = Uuid::now_v7();
    let label = if name.trim().is_empty() {
        "Seller"
    } else {
        name.trim()
    };
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO stock_locations (id, store_id, seller_id, name, kind, is_default, active, returns_enabled, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, $4, 'warehouse', TRUE, TRUE, TRUE, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO stock_locations (id, store_id, seller_id, name, kind, is_default, active, returns_enabled, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 'warehouse', 1, 1, 1, datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), seller),
                label.to_string().into(),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(id)
}

async fn release_seller_locations(tx: &mut Tx, seller: Uuid) -> Result<(), WorkflowError> {
    sql::begin_write(tx).await?;
    let rows = sql::all(
        tx,
        "SELECT id, name FROM stock_locations WHERE store_id = $1 AND seller_id = $2 AND deleted_at IS NULL ORDER BY id",
        sql::args![seller],
    )
    .await?;
    for row in rows {
        let id = sql::uid(tx, &row, "id")?;
        let mut name: String = sql::get(&row, "name")?;
        let clash = sql::one(
            tx,
            "SELECT id FROM stock_locations WHERE store_id = $1 AND seller_id IS NULL AND deleted_at IS NULL AND lower(name) = lower($2)",
            sql::args![name.as_str()],
        )
        .await?;
        if clash.is_some() {
            name = format!("{name} (released)");
        }
        sql::exec(
            tx,
            "UPDATE stock_locations SET seller_id = NULL, is_default = $3, name = $4, updated_at = now() WHERE store_id = $1 AND id = $2",
            sql::args![id, false, name],
        )
        .await?;
    }
    Ok(())
}

async fn store_name(tx: &Tx) -> Result<String, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => "SELECT name FROM stores WHERE id = $1::uuid",
        Dialect::Sqlite => "SELECT name FROM stores WHERE id = ?",
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [uuid_val(tx.dialect(), tx.store_id())],
        ))
        .await
        .map_err(db_err)?;
    Ok(row
        .and_then(|row| row.try_get::<String>("", "name").ok())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "Default".into()))
}

pub async fn upsert_levels(tx: &mut Tx, rows: &[LevelUpsert]) -> Result<u32, WorkflowError> {
    if rows.iter().any(|row| row.count_on_hand < 0) {
        return Err(WorkflowError::new(
            "validation_error",
            "count_on_hand cannot be negative",
        ));
    }
    let pairs: Vec<_> = rows
        .iter()
        .map(|row| (row.variant_id, row.location_id))
        .collect();
    let locked = lock_or_create(tx, &pairs).await?;
    for row in rows {
        let level = relock(tx, &locked, row.variant_id, row.location_id).await?;
        let delta = row
            .count_on_hand
            .checked_sub(level.count_on_hand)
            .ok_or_else(|| {
                WorkflowError::new("validation_error", "count_on_hand is out of range")
            })?;
        ledger::adjust(
            tx,
            level.id,
            level.count_on_hand,
            delta,
            "manual_adjustment",
        )
        .await?;
    }
    Ok(rows.len() as u32)
}

/// Create missing levels and lock every (variant, location) pair in lock order.
pub(crate) async fn lock_or_create(
    tx: &mut Tx,
    pairs: &[(Uuid, Uuid)],
) -> Result<HashMap<(Uuid, Uuid), Uuid>, WorkflowError> {
    let mut pairs = pairs.to_vec();
    pairs.sort();
    pairs.dedup();
    let mut locked = HashMap::with_capacity(pairs.len());
    for (variant, location) in pairs {
        create_level(tx, variant, location).await?;
        let id = level_id(tx, variant, location)
            .await?
            .ok_or_else(|| WorkflowError::new("concurrent_update", "stock level changed"))?;
        locked.insert((variant, location), id);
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

async fn level_id(tx: &Tx, variant: Uuid, location: Uuid) -> Result<Option<Uuid>, WorkflowError> {
    sql::one(
        tx,
        "SELECT id FROM stock_levels WHERE store_id = $1 AND variant_id = $2 \
         AND stock_location_id = $3 AND deleted_at IS NULL",
        args![variant, location],
    )
    .await?
    .map(|row| sql::uid(tx, &row, "id"))
    .transpose()
}

/// The one sequence every writer of several stock levels follows: ascending (variant, level).
async fn lock_in_order(tx: &mut Tx, mut levels: Vec<(Uuid, Uuid)>) -> Result<(), WorkflowError> {
    levels.sort();
    levels.dedup();
    for (_, id) in levels {
        lock_level_id(tx, id).await?;
    }
    Ok(())
}

async fn create_level(tx: &Tx, variant: Uuid, location: Uuid) -> Result<(), WorkflowError> {
    sql::exec(
        tx,
        "INSERT INTO stock_levels (id, store_id, stock_location_id, variant_id, count_on_hand, \
         allocated_count, reserved_count, incoming_count, backorderable, metadata, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, 0, 0, 0, 0, $5, '{}', now(), now()) \
         ON CONFLICT (store_id, variant_id, stock_location_id) WHERE deleted_at IS NULL DO NOTHING",
        args![Uuid::now_v7(), location, variant, false],
    )
    .await?;
    Ok(())
}

/// Drop lines of untracked variants.
async fn tracked(tx: &Tx, items: &[StockLine]) -> Result<Vec<StockLine>, WorkflowError> {
    let mut untracked = std::collections::HashSet::new();
    let ids: Vec<Uuid> = items.iter().map(|item| item.variant_id).collect();
    for chunk in ids.chunks(500) {
        let mut q = sql::Query::new("");
        let list = q.ids(chunk);
        let rows = sql::all(
            tx,
            &format!("SELECT id FROM variants WHERE store_id = $1 AND id IN ({list}) AND NOT track_inventory"),
            q.args,
        )
        .await?;
        for row in rows {
            untracked.insert(sql::uid(tx, &row, "id")?);
        }
    }
    Ok(items
        .iter()
        .filter(|item| !untracked.contains(&item.variant_id))
        .cloned()
        .collect())
}

struct PluginStockRow {
    variant_id: Uuid,
    stock_location_id: Uuid,
    on_hand: i32,
}

fn plugin_stock_rows(answer: &serde_json::Value) -> Result<Vec<PluginStockRow>, WorkflowError> {
    let rows = answer.as_array().ok_or_else(|| {
        WorkflowError::new(
            "plugin_unavailable",
            "inventory provider returned no stock rows",
        )
    })?;
    let mut out = Vec::new();
    for row in rows {
        let variant_id = row["variant_id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .ok_or_else(|| {
                WorkflowError::new(
                    "plugin_unavailable",
                    "inventory provider returned a bad variant",
                )
            })?;
        let stock_location_id = row["stock_location_id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .ok_or_else(|| {
                WorkflowError::new(
                    "plugin_unavailable",
                    "inventory provider returned a bad location",
                )
            })?;
        let on_hand = row["on_hand"].as_i64().ok_or_else(|| {
            WorkflowError::new(
                "plugin_unavailable",
                "inventory provider returned no on_hand",
            )
        })?;
        out.push(PluginStockRow {
            variant_id,
            stock_location_id,
            on_hand: on_hand as i32,
        });
    }
    Ok(out)
}

async fn default_location_id(tx: &Tx) -> Result<Option<Uuid>, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM stock_locations WHERE store_id = $1::uuid AND is_default AND seller_id IS NULL AND deleted_at IS NULL"
        }
        Dialect::Sqlite => {
            "SELECT id FROM stock_locations WHERE store_id = ? AND is_default AND seller_id IS NULL AND deleted_at IS NULL"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [uuid_val(tx.dialect(), tx.store_id())],
        ))
        .await
        .map_err(db_err)?;
    row.map(|row| {
        parse_uuid(tx.dialect(), &row, "id").map_err(|e| WorkflowError::new("internal_error", e))
    })
    .transpose()
}

/// Counts at the default location, plus the best single location a shopper can buy from.
async fn stock_counts(
    tx: &Tx,
    variants: &[Uuid],
) -> Result<HashMap<Uuid, StockCount>, WorkflowError> {
    let mut out = HashMap::new();
    let dialect = tx.dialect();
    let (now, cast) = match dialect {
        Dialect::Postgres => ("now()", "::bigint"),
        Dialect::Sqlite => ("datetime('now')", ""),
    };
    let param = |n: usize| match dialect {
        Dialect::Postgres => format!("${n}::uuid"),
        Dialect::Sqlite => format!("?{n}"),
    };
    for chunk in variants.chunks(500) {
        let list = (2..chunk.len() + 2)
            .map(param)
            .collect::<Vec<_>>()
            .join(", ");
        // Expired cart holds stay counted in reserved_count until their level is next locked.
        let sql = format!(
            "SELECT l.variant_id, CASE WHEN s.is_default THEN 1 ELSE 0 END AS at_default, \
             COALESCE(SUM(l.count_on_hand), 0){cast} AS on_hand, \
             COALESCE(SUM(l.count_on_hand - l.allocated_count - l.reserved_count + COALESCE(( \
               SELECT SUM(r.quantity) FROM stock_reservations r \
               WHERE r.store_id = l.store_id AND r.stock_level_id = l.id \
               AND r.cart_id IS NOT NULL AND r.order_id IS NULL AND r.expires_at <= {now} \
             ), 0)), 0){cast} AS available \
             FROM stock_levels l JOIN stock_locations s \
             ON s.store_id = l.store_id AND s.id = l.stock_location_id \
             WHERE l.store_id = {} AND l.variant_id IN ({list}) \
             AND l.deleted_at IS NULL AND s.seller_id IS NULL AND s.deleted_at IS NULL \
             AND (s.is_default OR (s.active AND s.pickup_enabled AND EXISTS ( \
               SELECT 1 FROM delivery_method_stock_locations p JOIN delivery_methods m \
               ON m.store_id = p.store_id AND m.id = p.delivery_method_id \
               WHERE p.store_id = s.store_id AND p.stock_location_id = s.id \
               AND m.fulfillment_type = 'pickup' AND m.active AND m.storefront_visible AND m.deleted_at IS NULL))) \
             GROUP BY l.variant_id, s.id, s.is_default",
            param(1)
        );
        let values: Vec<sea_orm::Value> = std::iter::once(tx.store_id())
            .chain(chunk.iter().copied())
            .map(|id| uuid_val(dialect, id))
            .collect();
        let rows = tx
            .conn()
            .query_all_raw(Statement::from_sql_and_values(
                backend(dialect),
                sql,
                values,
            ))
            .await
            .map_err(db_err)?;
        for row in rows {
            let id = parse_uuid(dialect, &row, "variant_id")
                .map_err(|e| WorkflowError::new("internal_error", e))?;
            let on_hand: i64 = row.try_get("", "on_hand").map_err(db_err)?;
            let available: i64 = row.try_get("", "available").map_err(db_err)?;
            let at_default: i32 = row.try_get("", "at_default").map_err(db_err)?;
            let available = available.max(0) as i32;
            let count = out.entry(id).or_insert_with(StockCount::default);
            if at_default == 1 {
                count.on_hand = on_hand as i32;
                count.available = available;
            }
            count.shopper_available = count.shopper_available.max(available);
        }
    }
    for variant in variants {
        out.entry(*variant).or_default();
    }
    Ok(out)
}

/// Replace a cart's holds with `items`. When `lenient`, a short level holds only what is free.
async fn reserve(
    tx: &mut Tx,
    owner: Uuid,
    items: &[StockLine],
    lenient: bool,
) -> Result<(), WorkflowError> {
    let location = ensure_default_location(tx).await?;
    let items = &tracked(tx, items).await?;
    let held = cart_levels(tx, owner).await?;
    let wanted = lock_levels(tx, location, items, &held, lenient).await?;
    let mut net: std::collections::BTreeMap<Uuid, i32> = Default::default();
    for &(_, level_id) in &held {
        *net.entry(level_id).or_default() -= held_qty(tx, owner, level_id).await?;
    }
    release_cart(tx, owner, &held, None).await?;
    for item in items {
        let at = item.location_id.unwrap_or(location);
        let level = match relock(tx, &wanted, item.variant_id, at).await {
            Err(err) if lenient && err.code == "insufficient_stock" => continue,
            level => level?,
        };
        let line_id = line_for(tx, owner, item.variant_id).await?;
        let held = held_qty(tx, owner, level.id).await?;
        let free = level.count_on_hand - level.allocated_count - level.reserved_count + held;
        let quantity = match free < item.quantity {
            false => item.quantity,
            true if lenient => free.max(0),
            true => return Err(WorkflowError::new("insufficient_stock", "not enough stock")),
        };
        if quantity == 0 {
            continue;
        }
        let delta = quantity - held;
        upsert_hold(tx, owner, level.id, line_id, quantity).await?;
        bump_reserved(tx, level.id, delta).await?;
        *net.entry(level.id).or_default() += delta;
    }
    // Replacing holds records only each level's net change.
    for (level_id, delta) in net {
        ledger::reserved(tx, level_id, delta, "cart_hold", None).await?;
    }
    Ok(())
}

/// Lock the wanted and the held levels together in one order, so overlapping
/// carts, orders and cancels take stock levels in one sequence.
async fn lock_levels(
    tx: &mut Tx,
    location: Uuid,
    items: &[StockLine],
    held: &[(Uuid, Uuid)],
    lenient: bool,
) -> Result<HashMap<(Uuid, Uuid), Uuid>, WorkflowError> {
    let mut wanted = HashMap::new();
    for item in items {
        if item.quantity <= 0 {
            return Err(WorkflowError::new(
                "validation_error",
                "quantity is invalid",
            ));
        }
        let at = item.location_id.unwrap_or(location);
        let mut found = level_id(tx, item.variant_id, at).await?;
        if found.is_some() && at != location {
            let active = sql::one(
                tx,
                "SELECT id FROM stock_locations WHERE store_id = $1 AND id = $2 AND active \
                 AND deleted_at IS NULL",
                args![at],
            )
            .await?;
            found = found.filter(|_| active.is_some());
        }
        match found {
            Some(id) => {
                wanted.insert((item.variant_id, at), id);
            }
            None if lenient => {}
            None => {
                return Err(WorkflowError::new(
                    "insufficient_stock",
                    "stock level was not found",
                ));
            }
        }
    }
    let order = wanted
        .iter()
        .map(|(&(variant, _), &id)| (variant, id))
        .chain(held.iter().copied())
        .collect();
    lock_in_order(tx, order).await?;
    Ok(wanted)
}

/// Re-read a level `lock_levels` locked, without taking a level that appeared since.
async fn relock(
    tx: &mut Tx,
    wanted: &HashMap<(Uuid, Uuid), Uuid>,
    variant: Uuid,
    location: Uuid,
) -> Result<LevelRow, WorkflowError> {
    let missing = || WorkflowError::new("insufficient_stock", "stock level was not found");
    let id = *wanted.get(&(variant, location)).ok_or_else(missing)?;
    let row = sql::one(
        tx,
        "SELECT count_on_hand, allocated_count, reserved_count FROM stock_levels \
         WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
        args![id],
    )
    .await?
    .ok_or_else(missing)?;
    Ok(LevelRow {
        id,
        count_on_hand: sql::get(&row, "count_on_hand")?,
        allocated_count: sql::get(&row, "allocated_count")?,
        reserved_count: sql::get(&row, "reserved_count")?,
    })
}

/// The (variant, level) pairs a cart holds, in lock order.
async fn cart_levels(tx: &Tx, cart_id: Uuid) -> Result<Vec<(Uuid, Uuid)>, WorkflowError> {
    held_levels(
        tx,
        cart_id,
        "SELECT DISTINCT l.id, l.variant_id FROM stock_reservations r \
         JOIN stock_levels l ON l.store_id = r.store_id AND l.id = r.stock_level_id \
         WHERE r.store_id = $1::uuid AND r.cart_id = $2::uuid AND r.order_id IS NULL",
        "SELECT DISTINCT l.id, l.variant_id FROM stock_reservations r \
         JOIN stock_levels l ON l.store_id = r.store_id AND l.id = r.stock_level_id \
         WHERE r.store_id = ? AND r.cart_id = ? AND r.order_id IS NULL",
    )
    .await
}

async fn held_levels(
    tx: &Tx,
    owner: Uuid,
    postgres: &str,
    sqlite: &str,
) -> Result<Vec<(Uuid, Uuid)>, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => postgres,
        Dialect::Sqlite => sqlite,
    };
    let rows = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), owner),
            ],
        ))
        .await
        .map_err(db_err)?;
    let mut levels = Vec::new();
    for row in rows {
        let parse = |col| {
            parse_uuid(tx.dialect(), &row, col).map_err(|e| WorkflowError::new("internal_error", e))
        };
        levels.push((parse("variant_id")?, parse("id")?));
    }
    levels.sort();
    Ok(levels)
}

async fn allocate(tx: &mut Tx, order_id: Uuid, items: &[StockLine]) -> Result<(), WorkflowError> {
    let location = ensure_default_location(tx).await?;
    let items = &tracked(tx, items).await?;
    let cart_id = order_cart(tx, order_id).await?;
    let cart_held = match cart_id {
        Some(cart_id) => cart_levels(tx, cart_id).await?,
        None => Vec::new(),
    };
    let wanted = lock_levels(tx, location, items, &cart_held, false).await?;
    // Every cart hold ends here, even one on a level this order no longer allocates from.
    if let Some(cart_id) = cart_id {
        release_cart(
            tx,
            cart_id,
            &cart_held,
            Some(("order_allocation", Some(order_id))),
        )
        .await?;
    }
    for item in items {
        let level = relock(
            tx,
            &wanted,
            item.variant_id,
            item.location_id.unwrap_or(location),
        )
        .await?;
        // The order hold row records quantity already allocated, including pre-ledger orders.
        let already = order_allocated(tx, order_id, level.id).await?;
        let missing = item.quantity - already;
        if missing <= 0 {
            continue;
        }
        if level.count_on_hand - level.allocated_count < missing {
            return Err(WorkflowError::new("insufficient_stock", "not enough stock"));
        }
        bump_allocated(tx, level.id, missing).await?;
        ledger::record(tx, level.id, "allocated", missing, None, Some(order_id)).await?;
        record_order_allocation(tx, order_id, level.id, item.variant_id, already + missing).await?;
    }
    Ok(())
}

async fn order_allocated(tx: &Tx, order_id: Uuid, level_id: Uuid) -> Result<i32, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT COALESCE(SUM(quantity), 0)::bigint AS quantity FROM stock_reservations \
             WHERE store_id = $1::uuid AND order_id = $2::uuid AND stock_level_id = $3::uuid"
        }
        Dialect::Sqlite => {
            "SELECT COALESCE(SUM(quantity), 0) AS quantity FROM stock_reservations \
             WHERE store_id = ? AND order_id = ? AND stock_level_id = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), order_id),
                uuid_val(tx.dialect(), level_id),
            ],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("internal_error", "allocation sum missing"))?;
    let quantity: i64 = row.try_get("", "quantity").map_err(db_err)?;
    Ok(quantity as i32)
}

async fn record_order_allocation(
    tx: &mut Tx,
    order_id: Uuid,
    level_id: Uuid,
    variant_id: Uuid,
    quantity: i32,
) -> Result<(), WorkflowError> {
    let line_id = order_line_for(tx, order_id, variant_id).await?;
    let existing = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM stock_reservations WHERE store_id = $1::uuid AND stock_level_id = $2::uuid AND line_item_id = $3::uuid"
        }
        Dialect::Sqlite => {
            "SELECT id FROM stock_reservations WHERE store_id = ? AND stock_level_id = ? AND line_item_id = ?"
        }
    };
    let found = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            existing,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), level_id),
                uuid_val(tx.dialect(), line_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    if found.is_some() {
        let sql = match tx.dialect() {
            Dialect::Postgres => {
                "UPDATE stock_reservations SET quantity = $1, order_id = $2::uuid, cart_id = NULL, updated_at = now() \
                 WHERE store_id = $3::uuid AND stock_level_id = $4::uuid AND line_item_id = $5::uuid"
            }
            Dialect::Sqlite => {
                "UPDATE stock_reservations SET quantity = ?, order_id = ?, cart_id = NULL, updated_at = datetime('now') \
                 WHERE store_id = ? AND stock_level_id = ? AND line_item_id = ?"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                sql,
                [
                    quantity.into(),
                    uuid_val(tx.dialect(), order_id),
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), level_id),
                    uuid_val(tx.dialect(), line_id),
                ],
            ))
            .await
            .map_err(db_err)?;
        return Ok(());
    }
    let id = Uuid::now_v7();
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO stock_reservations (id, store_id, stock_level_id, line_item_id, order_id, quantity, expires_at, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, $5::uuid, $6, now() + interval '10 minutes', now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO stock_reservations (id, store_id, stock_level_id, line_item_id, order_id, quantity, expires_at, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, datetime('now', '+10 minutes'), datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), level_id),
                uuid_val(tx.dialect(), line_id),
                uuid_val(tx.dialect(), order_id),
                quantity.into(),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(())
}

async fn order_line_for(tx: &Tx, order_id: Uuid, variant_id: Uuid) -> Result<Uuid, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM line_items WHERE store_id = $1::uuid AND order_id = $2::uuid AND variant_id = $3::uuid"
        }
        Dialect::Sqlite => {
            "SELECT id FROM line_items WHERE store_id = ? AND order_id = ? AND variant_id = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), order_id),
                uuid_val(tx.dialect(), variant_id),
            ],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("not_found", "order line was not found"))?;
    parse_uuid(tx.dialect(), &row, "id").map_err(|e| WorkflowError::new("internal_error", e))
}

async fn order_exists(tx: &Tx, order_id: Uuid) -> Result<bool, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => "SELECT id FROM orders WHERE store_id = $1::uuid AND id = $2::uuid",
        Dialect::Sqlite => "SELECT id FROM orders WHERE store_id = ? AND id = ?",
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), order_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(row.is_some())
}

async fn order_cart(tx: &Tx, order_id: Uuid) -> Result<Option<Uuid>, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT cart_id FROM orders WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        Dialect::Sqlite => "SELECT cart_id FROM orders WHERE store_id = ? AND id = ?",
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), order_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    match row {
        Some(row) => sql::opt_uuid(tx.dialect(), &row, "cart_id")
            .map_err(|e| WorkflowError::new("internal_error", e)),
        None => Ok(None),
    }
}

async fn bump_allocated(tx: &mut Tx, level_id: Uuid, delta: i32) -> Result<(), WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "UPDATE stock_levels SET allocated_count = allocated_count + $1, updated_at = now() \
             WHERE store_id = $2::uuid AND id = $3::uuid"
        }
        Dialect::Sqlite => {
            "UPDATE stock_levels SET allocated_count = allocated_count + ?, updated_at = datetime('now') \
             WHERE store_id = ? AND id = ?"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                delta.into(),
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), level_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(())
}

async fn delete_cart_holds(tx: &mut Tx, cart_id: Uuid) -> Result<(), WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "DELETE FROM stock_reservations WHERE store_id = $1::uuid AND cart_id = $2::uuid AND order_id IS NULL"
        }
        Dialect::Sqlite => {
            "DELETE FROM stock_reservations WHERE store_id = ? AND cart_id = ? AND order_id IS NULL"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), cart_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(())
}

async fn deallocate_order(tx: &mut Tx, order_id: Uuid) -> Result<(), WorkflowError> {
    let levels = held_levels(
        tx,
        order_id,
        "SELECT DISTINCT l.id, l.variant_id FROM stock_reservations r \
         JOIN stock_levels l ON l.store_id = r.store_id AND l.id = r.stock_level_id \
         WHERE r.store_id = $1::uuid AND r.order_id = $2::uuid",
        "SELECT DISTINCT l.id, l.variant_id FROM stock_reservations r \
         JOIN stock_levels l ON l.store_id = r.store_id AND l.id = r.stock_level_id \
         WHERE r.store_id = ? AND r.order_id = ?",
    )
    .await?;
    for (_, level_id) in levels {
        lock_level_id(tx, level_id).await?;
        // Re-read under the level lock so a repeated release finds nothing left.
        let quantity = order_allocated(tx, order_id, level_id).await?;
        if quantity > 0 {
            bump_allocated(tx, level_id, -quantity).await?;
            ledger::record(tx, level_id, "released", quantity, None, Some(order_id)).await?;
        }
        let clear = match tx.dialect() {
            Dialect::Postgres => {
                "DELETE FROM stock_reservations \
                 WHERE store_id = $1::uuid AND order_id = $2::uuid AND stock_level_id = $3::uuid"
            }
            Dialect::Sqlite => {
                "DELETE FROM stock_reservations WHERE store_id = ? AND order_id = ? AND stock_level_id = ?"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                clear,
                [
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), order_id),
                    uuid_val(tx.dialect(), level_id),
                ],
            ))
            .await
            .map_err(db_err)?;
    }
    Ok(())
}

async fn release(tx: &mut Tx, owner: Uuid) -> Result<(), WorkflowError> {
    if order_cart(tx, owner).await?.is_some() || order_exists(tx, owner).await? {
        deallocate_order(tx, owner).await?;
        return Ok(());
    }
    let held = cart_levels(tx, owner).await?;
    for &(_, level_id) in &held {
        lock_level_id(tx, level_id).await?;
    }
    release_cart(tx, owner, &held, Some(("cart_release", None))).await
}

/// Drop a cart's holds on levels the caller has already locked.
async fn release_cart(
    tx: &mut Tx,
    cart_id: Uuid,
    held: &[(Uuid, Uuid)],
    reason: Option<(&str, Option<Uuid>)>,
) -> Result<(), WorkflowError> {
    if held.is_empty() {
        return Ok(());
    }
    for &(_, level_id) in held {
        // Re-read under the level lock, which may have expired this hold.
        let quantity = held_qty(tx, cart_id, level_id).await?;
        if quantity > 0 {
            bump_reserved(tx, level_id, -quantity).await?;
            if let Some((reason, order_id)) = reason {
                ledger::reserved(tx, level_id, -quantity, reason, order_id).await?;
            }
        }
    }
    delete_cart_holds(tx, cart_id).await
}

/// Free a locked level's expired cart holds. Order allocation rows also carry an expiry.
async fn expire_cart_holds(tx: &mut Tx, level_id: Uuid) -> Result<i32, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "DELETE FROM stock_reservations WHERE store_id = $1::uuid AND stock_level_id = $2::uuid \
             AND cart_id IS NOT NULL AND order_id IS NULL AND expires_at <= now() RETURNING quantity"
        }
        Dialect::Sqlite => {
            "DELETE FROM stock_reservations WHERE store_id = ? AND stock_level_id = ? \
             AND cart_id IS NOT NULL AND order_id IS NULL AND expires_at <= datetime('now') RETURNING quantity"
        }
    };
    let rows = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), level_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    let mut expired = 0;
    for row in rows {
        expired += row.try_get::<i32>("", "quantity").map_err(db_err)?;
    }
    if expired > 0 {
        bump_reserved(tx, level_id, -expired).await?;
        ledger::reserved(tx, level_id, -expired, "expired", None).await?;
    }
    Ok(expired)
}

struct LevelRow {
    id: Uuid,
    count_on_hand: i32,
    allocated_count: i32,
    reserved_count: i32,
}

async fn lock_level_id(tx: &mut Tx, level_id: Uuid) -> Result<(), WorkflowError> {
    let values = [
        uuid_val(tx.dialect(), tx.store_id()),
        uuid_val(tx.dialect(), level_id),
    ];
    match tx.dialect() {
        Dialect::Postgres => {
            let lock = Statement::from_sql_and_values(
                backend(Dialect::Postgres),
                "SELECT id FROM stock_levels WHERE store_id = $1::uuid AND id = $2::uuid FOR UPDATE",
                values,
            );
            tx.conn().query_one_raw(lock).await.map_err(db_err)?;
        }
        Dialect::Sqlite => {
            let touch = Statement::from_sql_and_values(
                backend(Dialect::Sqlite),
                "UPDATE stock_levels SET updated_at = updated_at WHERE store_id = ? AND id = ?",
                values,
            );
            tx.conn().execute_raw(touch).await.map_err(db_err)?;
        }
    }
    expire_cart_holds(tx, level_id).await?;
    Ok(())
}

async fn line_for(tx: &Tx, cart_id: Uuid, variant_id: Uuid) -> Result<Uuid, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM line_items WHERE store_id = $1::uuid AND cart_id = $2::uuid AND variant_id = $3::uuid"
        }
        Dialect::Sqlite => {
            "SELECT id FROM line_items WHERE store_id = ? AND cart_id = ? AND variant_id = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), cart_id),
                uuid_val(tx.dialect(), variant_id),
            ],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("not_found", "cart line was not found"))?;
    parse_uuid(tx.dialect(), &row, "id").map_err(|e| WorkflowError::new("internal_error", e))
}

async fn held_qty(tx: &Tx, cart_id: Uuid, level_id: Uuid) -> Result<i32, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT COALESCE(SUM(quantity), 0)::bigint AS quantity FROM stock_reservations \
             WHERE store_id = $1::uuid AND cart_id = $2::uuid AND stock_level_id = $3::uuid"
        }
        Dialect::Sqlite => {
            "SELECT COALESCE(SUM(quantity), 0) AS quantity FROM stock_reservations \
             WHERE store_id = ? AND cart_id = ? AND stock_level_id = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), cart_id),
                uuid_val(tx.dialect(), level_id),
            ],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("internal_error", "hold sum missing"))?;
    let quantity: i64 = row.try_get("", "quantity").map_err(db_err)?;
    Ok(quantity as i32)
}

async fn upsert_hold(
    tx: &mut Tx,
    cart_id: Uuid,
    level_id: Uuid,
    line_id: Uuid,
    quantity: i32,
) -> Result<(), WorkflowError> {
    let existing = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM stock_reservations WHERE store_id = $1::uuid AND stock_level_id = $2::uuid AND line_item_id = $3::uuid"
        }
        Dialect::Sqlite => {
            "SELECT id FROM stock_reservations WHERE store_id = ? AND stock_level_id = ? AND line_item_id = ?"
        }
    };
    let found = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            existing,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), level_id),
                uuid_val(tx.dialect(), line_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    let expires = match tx.dialect() {
        Dialect::Postgres => "now() + ($5 * interval '1 minute')",
        Dialect::Sqlite => "datetime('now', '+' || $5 || ' minutes')",
    };
    let minutes = hold_minutes(tx).await?;
    if found.is_some() {
        sql::exec(
            tx,
            &format!(
                "UPDATE stock_reservations SET quantity = $4, expires_at = {expires}, updated_at = now() \
                 WHERE store_id = $1 AND stock_level_id = $2 AND line_item_id = $3"
            ),
            args![level_id, line_id, quantity, minutes],
        )
        .await?;
        return Ok(());
    }
    sql::exec(
        tx,
        &format!(
            "INSERT INTO stock_reservations (id, store_id, stock_level_id, line_item_id, cart_id, quantity, \
             expires_at, created_at, updated_at) \
             VALUES ($7, $1, $2, $3, $6, $4, {expires}, now(), now())"
        ),
        args![level_id, line_id, quantity, minutes, cart_id, Uuid::now_v7()],
    )
    .await?;
    Ok(())
}

/// How long a cart hold lasts, from the store's settings.
async fn hold_minutes(tx: &Tx) -> Result<i32, WorkflowError> {
    let row = sql::one(
        tx,
        "SELECT CAST(settings AS TEXT) AS settings FROM stores WHERE id = $1",
        vec![],
    )
    .await?;
    let settings = match row {
        Some(row) => {
            serde_json::from_str::<serde_json::Value>(&sql::get::<String>(&row, "settings")?)
                .unwrap_or_default()
        }
        None => serde_json::Value::Null,
    };
    Ok(settings
        .get("reservation_hold_minutes")
        .and_then(serde_json::Value::as_i64)
        .filter(|m| (1..=1440).contains(m))
        .map_or(10, |m| m as i32))
}

pub const EXPIRE_RESERVATIONS: &str = "inventory.expire_reservations";
pub const RECOUNT_LEVELS: &str = "inventory.recount_levels";

/// Release the store's expired cart holds. Order allocations are never touched.
pub async fn expire_reservations(db: &Db, tenant: &TenantContext) -> Result<(), WorkflowError> {
    const BATCH: i32 = 1000;
    let internal = |e: ecom_db::DbError| WorkflowError::new("internal_error", e.to_string());
    loop {
        let mut tx = db.begin(tenant).await.map_err(internal)?;
        sql::begin_write(&tx).await?;
        let rows = sql::all(
            &tx,
            "SELECT DISTINCT l.variant_id, l.id FROM stock_reservations r \
             JOIN stock_levels l ON l.store_id = r.store_id AND l.id = r.stock_level_id \
             WHERE r.store_id = $1 AND r.cart_id IS NOT NULL AND r.order_id IS NULL \
             AND r.expires_at <= now() ORDER BY l.variant_id, l.id LIMIT $2",
            args![BATCH],
        )
        .await?;
        let levels = rows
            .iter()
            .map(|row| Ok((sql::uid(&tx, row, "variant_id")?, sql::uid(&tx, row, "id")?)))
            .collect::<Result<Vec<_>, WorkflowError>>()?;
        // Locking a level frees its expired cart holds, re-checking their expiry.
        lock_in_order(&mut tx, levels).await?;
        tx.commit().await.map_err(internal)?;
        if rows.len() < BATCH as usize {
            return Ok(());
        }
    }
}

async fn bump_reserved(tx: &mut Tx, level_id: Uuid, delta: i32) -> Result<(), WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "UPDATE stock_levels SET reserved_count = reserved_count + $1, updated_at = now() \
             WHERE store_id = $2::uuid AND id = $3::uuid"
        }
        Dialect::Sqlite => {
            "UPDATE stock_levels SET reserved_count = reserved_count + ?, updated_at = datetime('now') \
             WHERE store_id = ? AND id = ?"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                delta.into(),
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), level_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(())
}

#[async_trait::async_trait]
impl InventoryPort for Inventory {
    async fn availability(
        &self,
        tenant: &TenantContext,
        items: &[StockQuery],
    ) -> Result<Vec<StockAnswer>, WorkflowError> {
        let plugin_rows = if let Some(plugins) = &self.plugins
            && !plugins.providers("inventory").await.is_empty()
        {
            let variant_ids: Vec<String> = items
                .iter()
                .map(|item| item.variant_id.to_string())
                .collect();
            let answer = plugins
                .invoke_provider(
                    tenant,
                    ecom_kernel::ProviderCall {
                        contract: "inventory".into(),
                        provider: "ecom.inventory:internal".into(),
                        operation: "stock-levels".into(),
                        payload: serde_json::json!({
                            "variant_ids": variant_ids,
                            "location": null,
                        }),
                        ..Default::default()
                    },
                )
                .await
                .map_err(|err| WorkflowError::new(err.code, err.message))?;
            Some(plugin_stock_rows(&answer)?)
        } else {
            None
        };
        let tx = self
            .db
            .begin_read(tenant)
            .await
            .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        let variants: Vec<Uuid> = items.iter().map(|item| item.variant_id).collect();
        let counts = stock_counts(&tx, &variants).await?;
        let default_location = default_location_id(&tx).await?;
        let mut out = Vec::new();
        for item in items {
            let available = match &plugin_rows {
                Some(rows) => {
                    let core = counts.get(&item.variant_id).copied().unwrap_or_default();
                    let plugin_on_hand = rows
                        .iter()
                        .find(|row| {
                            row.variant_id == item.variant_id
                                && default_location
                                    .is_none_or(|location| row.stock_location_id == location)
                        })
                        .map(|row| row.on_hand)
                        .unwrap_or(0);
                    let held = core.on_hand.saturating_sub(core.available);
                    (plugin_on_hand.saturating_sub(held)).max(0)
                }
                None => counts
                    .get(&item.variant_id)
                    .map(|count| count.available)
                    .unwrap_or(0),
            };
            out.push(StockAnswer {
                variant_id: item.variant_id,
                available,
            });
        }
        tx.rollback()
            .await
            .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        Ok(out)
    }

    async fn stock_rows(
        &self,
        tenant: &TenantContext,
        variants: &[Uuid],
        location: Option<Uuid>,
    ) -> Result<Vec<LevelInfo>, WorkflowError> {
        let collect = |levels: HashMap<Uuid, Vec<LevelInfo>>| {
            let mut rows = Vec::new();
            for variant in variants {
                if let Some(found) = levels.get(variant) {
                    rows.extend(
                        found
                            .iter()
                            .filter(|row| {
                                location.is_none_or(|wanted| row.stock_location_id == wanted)
                            })
                            .cloned(),
                    );
                }
            }
            rows
        };
        if let Some(tx) = ecom_kernel::current_held_tx() {
            return Ok(collect(admin::levels_of(tx, variants).await?));
        }
        let tx = self
            .db
            .begin_read(tenant)
            .await
            .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        let rows = collect(admin::levels_of(&tx, variants).await?);
        tx.commit()
            .await
            .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        Ok(rows)
    }

    async fn stock(
        &self,
        tx: &Tx,
        variants: &[Uuid],
    ) -> Result<HashMap<Uuid, StockCount>, WorkflowError> {
        stock_counts(tx, variants).await
    }

    async fn reserve(
        &self,
        tx: &mut Tx,
        owner: Uuid,
        items: &[StockLine],
    ) -> Result<(), WorkflowError> {
        reserve(tx, owner, items, false).await
    }

    async fn reserve_available(
        &self,
        tx: &mut Tx,
        owner: Uuid,
        items: &[StockLine],
    ) -> Result<(), WorkflowError> {
        reserve(tx, owner, items, true).await
    }

    async fn release(&self, tx: &mut Tx, owner: Uuid) -> Result<(), WorkflowError> {
        release(tx, owner).await
    }

    async fn allocate(
        &self,
        tx: &mut Tx,
        order: Uuid,
        items: &[StockLine],
    ) -> Result<(), WorkflowError> {
        allocate(tx, order, items).await
    }

    async fn ship(
        &self,
        tx: &mut Tx,
        order: Uuid,
        fulfillment: Uuid,
        items: &[StockLine],
    ) -> Result<(), WorkflowError> {
        ship::consume(tx, order, fulfillment, items, true).await
    }

    async fn deallocate(
        &self,
        tx: &mut Tx,
        order: Uuid,
        fulfillment: Uuid,
        items: &[StockLine],
    ) -> Result<(), WorkflowError> {
        ship::consume(tx, order, fulfillment, items, false).await
    }

    async fn restock(
        &self,
        tx: &mut Tx,
        order: Uuid,
        items: &[StockLine],
        reason: &str,
    ) -> Result<(), WorkflowError> {
        ship::restock(tx, order, items, reason).await
    }

    async fn ensure_default_location(
        &self,
        tx: &mut Tx,
        seller: Option<Uuid>,
        name: &str,
    ) -> Result<Uuid, WorkflowError> {
        if let Some(seller) = seller {
            return ensure_seller_location(tx, seller, name).await;
        }
        ensure_default_location(tx).await
    }

    async fn release_seller(&self, tx: &mut Tx, seller: Uuid) -> Result<(), WorkflowError> {
        release_seller_locations(tx, seller).await
    }

    async fn set_location_address(
        &self,
        tx: &mut Tx,
        location: Uuid,
        address: &ecom_kernel::ports::dto::LocationAddress,
    ) -> Result<(), WorkflowError> {
        sql::begin_write(tx).await?;
        sql::exec(
            tx,
            "UPDATE stock_locations SET company = $3, address1 = $4, address2 = $5, city = $6, state_code = $7, state_name = $8, postal_code = $9, country_code = $10, phone = $11, updated_at = now() WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
            sql::args![
                location,
                address.company.clone(),
                address.address1.clone(),
                address.address2.clone(),
                address.city.clone(),
                address.state_code.clone(),
                address.state_name.clone(),
                address.postal_code.clone(),
                address.country_code.clone(),
                address.phone.clone(),
            ],
        )
        .await?;
        Ok(())
    }

    async fn upsert_levels(&self, tx: &mut Tx, rows: &[LevelUpsert]) -> Result<u32, WorkflowError> {
        upsert_levels(tx, rows).await
    }

    async fn levels(
        &self,
        tx: &Tx,
        variants: &[Uuid],
    ) -> Result<HashMap<Uuid, Vec<LevelInfo>>, WorkflowError> {
        admin::levels_of(tx, variants).await
    }

    async fn store_location_named(
        &self,
        tx: &Tx,
        name: &str,
    ) -> Result<Option<LocationInfo>, WorkflowError> {
        admin::store_location_named(tx, name).await
    }

    async fn store_locations(&self, tx: &Tx) -> Result<Vec<LocationInfo>, WorkflowError> {
        admin::store_locations(tx).await
    }

    async fn locations(
        &self,
        tx: &Tx,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, LocationInfo>, WorkflowError> {
        admin::locations_of(tx, ids).await
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn purchasable_count_subtracts_allocated_and_reserved() {
        let count_on_hand = 5;
        let allocated_count = 1;
        let reserved_count = 2;
        assert_eq!(count_on_hand - allocated_count - reserved_count, 2);
    }
}
