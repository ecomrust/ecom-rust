//! Stock locations where shoppers collect their orders.

use ecom_db::Dialect;
use ecom_kernel::Tx;
use ecom_kernel::ports::dto::{TaxDestination, WorkflowError};
use sea_orm::QueryResult;
use uuid::Uuid;

use crate::config;
use crate::sql::{self, Result, all, one};

#[derive(Clone, Debug, PartialEq)]
pub struct PickupLocation {
    pub id: Uuid,
    pub name: String,
    pub address1: Option<String>,
    pub address2: Option<String>,
    pub city: Option<String>,
    pub state_code: Option<String>,
    pub postal_code: Option<String>,
    pub country_code: Option<String>,
    pub phone: Option<String>,
    pub pickup_instructions: Option<String>,
    pub pickup_ready_in_minutes: Option<i32>,
}

const COLUMNS: &str = "id, name, address1, address2, city, state_code, postal_code, country_code, phone, \
                       pickup_instructions, pickup_ready_in_minutes";

fn location(row: &QueryResult) -> Result<PickupLocation> {
    let opt = |col| Ok::<_, WorkflowError>(sql::opt_text(row, col)?.filter(|v| !v.is_empty()));
    Ok(PickupLocation {
        id: sql::id(row, "id")?,
        name: sql::text(row, "name")?,
        address1: opt("address1")?,
        address2: opt("address2")?,
        city: opt("city")?,
        state_code: opt("state_code")?,
        postal_code: opt("postal_code")?,
        country_code: opt("country_code")?,
        phone: opt("phone")?,
        pickup_instructions: opt("pickup_instructions")?,
        pickup_ready_in_minutes: sql::opt_int(row, "pickup_ready_in_minutes")?,
    })
}

/// Active store locations that offer pickup, default first.
pub(crate) async fn open_locations(tx: &Tx) -> Result<Vec<PickupLocation>> {
    all(
        tx,
        &format!(
            "SELECT {COLUMNS} FROM stock_locations WHERE store_id = $1 AND active AND pickup_enabled \
             AND seller_id IS NULL AND deleted_at IS NULL ORDER BY is_default DESC, name, id"
        ),
        vec![],
    )
    .await?
    .iter()
    .map(location)
    .collect()
}

/// A location as an order recorded it, even after it closed.
pub async fn pickup_location(tx: &Tx, id: Uuid) -> Result<Option<PickupLocation>> {
    one(tx, &format!("SELECT {COLUMNS} FROM stock_locations WHERE store_id = $1 AND id = $2"), vec![id.into()])
        .await?
        .as_ref()
        .map(location)
        .transpose()
}

/// Whether `location` holds every tracked physical unit of the cart.
async fn supplies(tx: &Tx, cart: Uuid, location: Uuid) -> Result<bool> {
    let cast = if tx.dialect() == Dialect::Postgres { "::bigint" } else { "" };
    let rows = all(
        tx,
        &format!(
            "SELECT CAST(SUM(i.quantity) AS BIGINT) AS wanted, COALESCE(MAX(l.count_on_hand - l.allocated_count - l.reserved_count + COALESCE(( \
               SELECT SUM(r.quantity) FROM stock_reservations r \
               WHERE r.store_id = l.store_id AND r.stock_level_id = l.id \
               AND r.cart_id IS NOT NULL AND r.order_id IS NULL \
               AND (r.expires_at <= now() OR r.cart_id = $2) \
             ), 0)), 0){cast} AS available \
             FROM line_items i JOIN variants v ON v.store_id = i.store_id AND v.id = i.variant_id \
             LEFT JOIN products p ON p.store_id = i.store_id AND p.id = i.product_id \
             LEFT JOIN delivery_profiles d ON d.store_id = p.store_id AND d.id = p.delivery_profile_id \
             LEFT JOIN stock_levels l ON l.store_id = i.store_id AND l.variant_id = i.variant_id \
               AND l.stock_location_id = $3 AND l.deleted_at IS NULL \
             WHERE i.store_id = $1 AND i.cart_id = $2 AND v.track_inventory AND COALESCE(d.kind, 'shipping') <> 'digital' \
             GROUP BY i.variant_id"
        ),
        vec![cart.into(), location.into()],
    )
    .await?;
    for row in &rows {
        let wanted: i64 = row.try_get("", "wanted").map_err(sql::db_err)?;
        let available: i64 = row.try_get("", "available").map_err(sql::db_err)?;
        if available < wanted {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The pickup locations of `method`, limited to those that can supply `cart` when given.
pub async fn pickup_locations(tx: &Tx, method: Uuid, cart: Option<Uuid>) -> Result<Vec<PickupLocation>> {
    let method = config::storefront_methods(tx, None)
        .await?
        .into_iter()
        .find(|m| m.id == method)
        .ok_or_else(|| WorkflowError::new("not_found", "delivery method was not found"))?;
    if method.fulfillment_type != "pickup" {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for found in open_locations(tx).await? {
        if !method.stock_location_ids.contains(&found.id) {
            continue;
        }
        if let Some(cart) = cart
            && !supplies(tx, cart, found.id).await?
        {
            continue;
        }
        out.push(found);
    }
    Ok(out)
}

pub(crate) async fn require_location(tx: &Tx, id: Uuid) -> Result<()> {
    if open_locations(tx).await?.iter().any(|l| l.id == id) {
        Ok(())
    } else {
        Err(WorkflowError::invalid("preferred_stock_location_id", "is not a pickup location"))
    }
}

pub(crate) async fn tax_destination(tx: &Tx, cart: Uuid) -> Result<Option<TaxDestination>> {
    let Some(row) = one(tx, "SELECT preferred_stock_location_id FROM carts WHERE store_id = $1 AND id = $2", vec![cart.into()]).await? else {
        return Ok(None);
    };
    let Some(id) = sql::opt_id(&row, "preferred_stock_location_id")? else { return Ok(None) };
    let physical = one(
        tx,
        "SELECT l.id FROM line_items l \
         LEFT JOIN products p ON p.store_id = l.store_id AND p.id = l.product_id \
         LEFT JOIN delivery_profiles d ON d.store_id = p.store_id AND d.id = p.delivery_profile_id \
         WHERE l.store_id = $1 AND l.cart_id = $2 AND COALESCE(d.kind, 'shipping') <> 'digital' LIMIT 1",
        vec![cart.into()],
    )
    .await?;
    if physical.is_none() {
        return Ok(None);
    }
    Ok(pickup_location(tx, id).await?.and_then(|l| {
        Some(TaxDestination {
            country_code: l.country_code?,
            state_code: l.state_code,
            city: l.city.unwrap_or_default(),
            postal_code: l.postal_code,
        })
    }))
}
