//! Guest and customer carts, HMAC tokens, requirements, and checkout reserve.

mod delivery;
mod purchase;
mod sql;
mod stored_value;
mod token;
mod totals;

use std::collections::HashMap;
use std::str::FromStr;
use std::time::Duration;

use ecom_db::{DbDecimal, Dialect};
use ecom_kernel::ports::dto::{Publishable, PurchaseView, Requirement, VariantInfo, WorkflowError};
use ecom_kernel::ports::{CartPort, FulfillmentPort, PaymentPort, Ports, PricingPort};
use ecom_kernel::{Db, TenantContext, Tx};
use rand::RngCore;
use rust_decimal::Decimal;
use sea_orm::{ConnectionTrait, Statement};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use sql::{backend, bytes, opt_uuid, parse_uuid, uuid_val};

pub use delivery::{
    body_stale, choose_fulfillment, delivery_stale, refresh_delivery, refresh_totals,
};
pub use purchase::{remove_item, update_item};
pub use totals::{Totals, apply_code, apply_code_as, purchase_totals, recalculate as recalculate_totals, remove_code};
pub use stored_value::{Prepared, apply_store_credit, prepare_payment, remove_store_credit};
pub use token::{hash as token_hash, issue as issue_token, matches as token_matches};

pub fn name() -> &'static str {
    "ecom-checkout"
}

#[derive(Clone, Debug)]
pub struct CreatedCart {
    pub id: Uuid,
    pub token: String,
    pub cart: CartBody,
}

#[derive(Clone, Debug)]
pub struct CartBody {
    pub id: Uuid,
    pub email: Option<String>,
    pub currency: String,
    pub item_total: String,
    pub delivery_total: String,
    pub total: String,
    pub total_quantity: i32,
    pub delivery_method_id: Option<Uuid>,
    pub preferred_stock_location_id: Option<Uuid>,
    pub ship_address_id: Option<Uuid>,
    pub customer_id: Option<Uuid>,
    pub company_id: Option<Uuid>,
    pub channel_id: Uuid,
    pub po_number: Option<String>,
    pub po_number_required: bool,
    pub current_step: String,
    pub completed_steps: Vec<String>,
    pub requirements: Vec<RequirementView>,
    pub items: Vec<LineBody>,
    pub shipping_address: Option<AddressInput>,
    pub totals_stale: bool,
    pub completed_at: Option<String>,
    pub order_id: Option<Uuid>,
    pub fulfillments: Vec<ecom_kernel::ports::dto::FulfillmentView>,
    pub totals: Totals,
}

#[derive(Clone, Debug)]
pub struct RequirementView {
    pub code: String,
    pub step: String,
}

pub use ecom_kernel::ports::dto::LineBody;

#[derive(Clone, Debug, Default)]
pub struct UpdateCart {
    pub email: Option<String>,
    pub shipping_address: Option<AddressInput>,
    /// A saved address and the signed-in customer choosing it.
    pub saved_shipping_address: Option<(Uuid, Uuid)>,
    pub delivery_method_id: Option<Uuid>,
    /// `Some(None)` returns the cart to shipping.
    pub preferred_stock_location_id: Option<Option<Uuid>>,
    /// Explicit company, or `Some(None)` to clear.
    pub company_id: Option<Option<Uuid>>,
    pub po_number: Option<Option<String>>,
}

#[derive(Clone, Debug)]
pub struct AddressInput {
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub address1: Option<String>,
    pub address2: Option<String>,
    pub city: String,
    pub postal_code: Option<String>,
    pub country_code: String,
    pub state_code: Option<String>,
}

/// The cart port, holding fulfillment so edits can return a discarded draft's fulfillment.
#[derive(Clone)]
pub struct Checkout {
    pub fulfillment: std::sync::Arc<dyn FulfillmentPort>,
    pub pricing: std::sync::Arc<dyn PricingPort>,
    pub payment: std::sync::Arc<dyn PaymentPort>,
}

fn db_err(err: sea_orm::DbErr) -> WorkflowError {
    WorkflowError::new("internal_error", err.to_string())
}

fn parse_err(err: String) -> WorkflowError {
    WorkflowError::new("internal_error", err)
}

pub async fn create(
    tx: &mut Tx,
    ports: &Ports,
    pepper: &[u8],
    channel_id: Uuid,
    market_id: Uuid,
) -> Result<CreatedCart, WorkflowError> {
    let (currency, locale) = market_locale(tx, market_id).await?;
    let id = Uuid::now_v7();
    let mut nonce = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let token = token::issue(pepper, tx.store_id(), id, &nonce);
    let token_hash = token::hash(&token);
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO carts (id, store_id, channel_id, market_id, token_hash, token_nonce, currency, locale, metadata, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, $5, $6, $7, $8, '{}'::jsonb, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO carts (id, store_id, channel_id, market_id, token_hash, token_nonce, currency, locale, metadata, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, '{}', datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), channel_id),
                uuid_val(tx.dialect(), market_id),
                token_hash.into(),
                nonce.to_vec().into(),
                currency.into(),
                locale.into(),
            ],
        ))
        .await
        .map_err(db_err)?;
    let cart = load_body(tx, ports, id, false).await?;
    Ok(CreatedCart { id, token, cart })
}

pub async fn authorize(
    tx: &Tx,
    cart_id: Uuid,
    token: Option<&str>,
    customer_id: Option<Uuid>,
) -> Result<(), WorkflowError> {
    let row = load_access(tx, cart_id).await?;
    let Some(row) = row else {
        return Err(WorkflowError::new("not_found", "cart was not found"));
    };
    if let Some(customer_id) = customer_id {
        if row.customer_id == Some(customer_id) {
            return Ok(());
        }
    }
    if let Some(token) = token {
        if token::matches(token, &row.token_hash) {
            return Ok(());
        }
    }
    Err(WorkflowError::new("not_found", "cart was not found"))
}

/// A Store request may open a cart only on the request's channel.
pub async fn require_channel(
    tx: &Tx,
    cart_id: Uuid,
    channel_id: Uuid,
) -> Result<(), WorkflowError> {
    let row = load_access(tx, cart_id)
        .await?
        .ok_or_else(|| WorkflowError::new("not_found", "cart was not found"))?;
    if row.channel_id != channel_id {
        return Err(WorkflowError::new("not_found", "cart was not found"));
    }
    Ok(())
}

/// Open carts for one customer on one channel, newest first.
pub async fn list_open(
    tx: &Tx,
    ports: &Ports,
    customer_id: Uuid,
    channel_id: Uuid,
) -> Result<Vec<CartBody>, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM carts WHERE store_id = $1::uuid AND customer_id = $2::uuid \
             AND channel_id = $3::uuid AND completed_at IS NULL ORDER BY updated_at DESC, id DESC"
        }
        Dialect::Sqlite => {
            "SELECT id FROM carts WHERE store_id = ? AND customer_id = ? \
             AND channel_id = ? AND completed_at IS NULL ORDER BY updated_at DESC, id DESC"
        }
    };
    let rows = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), customer_id),
                uuid_val(tx.dialect(), channel_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    let mut carts = Vec::with_capacity(rows.len());
    for row in rows {
        let id = parse_uuid(tx.dialect(), &row, "id").map_err(parse_err)?;
        carts.push(load_body(tx, ports, id, false).await?);
    }
    Ok(carts)
}

/// Attach the signed-in customer and stamp the company on a newly created cart.
pub async fn stamp_created(
    tx: &mut Tx,
    ports: &Ports,
    cart_id: Uuid,
    customer_id: Option<Uuid>,
    company_id: Option<Option<Uuid>>,
    po_number: Option<Option<String>>,
) -> Result<CartBody, WorkflowError> {
    if let Some(customer_id) = customer_id {
        let locked = ports.customer.lock(tx, customer_id).await?;
        let email = locked.email.as_str();
        let sql = match tx.dialect() {
            Dialect::Postgres => {
                "UPDATE carts SET customer_id = $1::uuid, email = COALESCE(email, $2), updated_at = now() \
                 WHERE store_id = $3::uuid AND id = $4::uuid AND customer_id IS NULL"
            }
            Dialect::Sqlite => {
                "UPDATE carts SET customer_id = ?, email = COALESCE(email, ?), updated_at = datetime('now') \
                 WHERE store_id = ? AND id = ? AND customer_id IS NULL"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                sql,
                [
                    uuid_val(tx.dialect(), customer_id),
                    email.to_string().into(),
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), cart_id),
                ],
            ))
            .await
            .map_err(db_err)?;
    } else if company_id.flatten().is_some() {
        return Err(WorkflowError::new("not_found", "company was not found"));
    }
    apply_company(tx, ports, cart_id, company_id).await?;
    if let Some(po_number) = po_number {
        let value = po_number
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        if value.as_ref().is_some_and(|value| value.chars().count() > 255) {
            return Err(WorkflowError::invalid(
                "po_number",
                "must be at most 255 characters",
            ));
        }
        tx.conn()
            .execute_raw(sql::query(
                tx,
                "UPDATE carts SET po_number = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
                vec![cart_id.into(), value.into()],
            ))
            .await
            .map_err(db_err)?;
    }
    load_body(tx, ports, cart_id, false).await
}

pub async fn get(
    tx: &Tx,
    ports: &Ports,
    cart_id: Uuid,
    completing: bool,
) -> Result<CartBody, WorkflowError> {
    load_body(tx, ports, cart_id, completing).await
}

pub async fn add_item(
    tx: &mut Tx,
    ports: &Ports,
    cart_id: Uuid,
    channel_id: Uuid,
    variant_id: Uuid,
    quantity: i32,
) -> Result<CartBody, WorkflowError> {
    if quantity <= 0 || quantity > 1_000_000 {
        return Err(WorkflowError::new(
            "validation_error",
            "quantity is invalid",
        ));
    }
    guard_edit(tx, &*ports.fulfillment, &*ports.pricing, &*ports.payment, cart_id).await?;
    let cart = load_access(tx, cart_id)
        .await?
        .ok_or_else(|| WorkflowError::new("not_found", "cart was not found"))?;
    let existing = line_qty(tx, cart_id, variant_id).await?;
    let wanted = existing + quantity;
    let (variant, price) = orderable(
        tx,
        ports,
        channel_id,
        &cart.currency,
        variant_id,
        wanted,
        cart.customer_id,
        price_company(tx, ports, cart.customer_id, cart.company_id).await?,
    )
    .await?;
    ports
        .pricing
        .quantity_allowed(
            tx,
            &price_request(
                variant_id,
                &cart.currency,
                wanted,
                cart.customer_id,
                price_company(tx, ports, cart.customer_id, cart.company_id).await?,
            ),
            variant_id,
            wanted,
        )
        .await?;
    // Availability opens its own read transaction. SQLite serializes writers, so
    // the stock check stays on this cart transaction.
    if stock_short(tx, cart_id, variant_id, wanted, true).await? {
        return Err(WorkflowError::new(
            "out_of_stock",
            "variant is out of stock",
        ));
    }
    let name = product_name(tx, variant.product_id).await?;
    if existing > 0 {
        set_line_qty(tx, cart_id, variant_id, wanted).await?;
    } else {
        let options_text = ports.catalog_domain.options_text(tx, variant_id).await?;
        insert_line(
            tx,
            cart_id,
            variant_id,
            variant.product_id,
            quantity,
            &price,
            &cart.currency,
            &name,
            variant.sku.as_deref(),
            &options_text,
        )
        .await?;
    }
    set_line_price(tx, cart_id, variant_id, &price).await?;
    recalculate(tx, cart_id).await?;
    if in_checkout(&cart) {
        reserve_cart(tx, ports, cart_id).await?;
    }
    load_body(tx, ports, cart_id, false).await
}

/// The live variants among `ids` that shoppers on `channel_id` may buy in `currency`, with prices.
/// Reads only through the caller's transaction and takes no catalog locks.
pub(crate) fn price_request(
    variant_id: Uuid,
    currency: &str,
    quantity: i32,
    customer_id: Option<Uuid>,
    company_id: Option<Uuid>,
) -> ecom_kernel::ports::dto::PriceRequest {
    ecom_kernel::ports::dto::PriceRequest {
        variant_ids: vec![variant_id],
        currency: currency.to_string(),
        customer_id,
        company_id,
        quantities: vec![quantity],
    }
}

async fn orderable_variants(
    tx: &Tx,
    ports: &Ports,
    channel_id: Uuid,
    currency: &str,
    ids: &[Uuid],
    quantities: &[i32],
    customer_id: Option<Uuid>,
    company_id: Option<Uuid>,
) -> Result<HashMap<Uuid, (VariantInfo, String)>, WorkflowError> {
    let mut out = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let live = ports.catalog_domain.purchasable(tx, ids).await?;
    let live: Vec<Uuid> = live.into_iter().collect();
    if live.is_empty() {
        return Ok(out);
    }
    let variants = ports.catalog_domain.variants(tx, &live).await?;
    let products: Vec<Uuid> = variants.values().map(|v| v.product_id).collect();
    let published = ports
        .publication
        .published_ids(tx, channel_id, Publishable::Product, &products)
        .await?;
    let published: Vec<Uuid> = published.into_iter().collect();
    let visible = ports
        .catalog_domain
        .visible_products(tx, channel_id, &published)
        .await?;
    let tenant = TenantContext::new(tx.store_id(), "storefront");
    let quotes = ecom_kernel::with_held_tx(
        tx,
        ports.pricing.prices(
            &tenant,
            &ecom_kernel::ports::dto::PriceRequest {
                variant_ids: live.clone(),
                currency: currency.to_string(),
                customer_id,
                company_id,
                quantities: live
                    .iter()
                    .map(|id| {
                        ids.iter()
                            .position(|wanted| wanted == id)
                            .and_then(|index| quantities.get(index).copied())
                            .unwrap_or(1)
                    })
                    .collect(),
            },
        ),
    )
    .await?;
    let prices: HashMap<Uuid, String> = quotes
        .into_iter()
        .map(|quote| (quote.variant_id, quote.amount))
        .collect();
    for (id, variant) in variants {
        if !visible.contains(&variant.product_id) {
            continue;
        }
        if let Some(price) = prices.get(&id) {
            out.insert(id, (variant, price.clone()));
        }
    }
    Ok(out)
}

async fn orderable(
    tx: &Tx,
    ports: &Ports,
    channel_id: Uuid,
    currency: &str,
    variant_id: Uuid,
    quantity: i32,
    customer_id: Option<Uuid>,
    company_id: Option<Uuid>,
) -> Result<(VariantInfo, String), WorkflowError> {
    orderable_variants(
        tx,
        ports,
        channel_id,
        currency,
        &[variant_id],
        &[quantity],
        customer_id,
        company_id,
    )
    .await?
    .remove(&variant_id)
    .ok_or_else(|| WorkflowError::new("not_orderable", "variant is not orderable"))
}

pub async fn update(
    tx: &mut Tx,
    ports: &Ports,
    cart_id: Uuid,
    patch: UpdateCart,
) -> Result<CartBody, WorkflowError> {
    guard_edit(tx, &*ports.fulfillment, &*ports.pricing, &*ports.payment, cart_id).await?;
    if let Some(email) = patch.email.as_deref() {
        let email = email.trim().to_ascii_lowercase();
        if email.is_empty() || email.len() > 254 || !email.contains('@') {
            return Err(WorkflowError::new("validation_error", "email is invalid"));
        }
        let sql = match tx.dialect() {
            Dialect::Postgres => {
                "UPDATE carts SET email = $1, updated_at = now() WHERE store_id = $2::uuid AND id = $3::uuid"
            }
            Dialect::Sqlite => {
                "UPDATE carts SET email = ?, updated_at = datetime('now') WHERE store_id = ? AND id = ?"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                sql,
                [
                    email.into(),
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), cart_id),
                ],
            ))
            .await
            .map_err(db_err)?;
    }
    let address_id = match (patch.shipping_address, patch.saved_shipping_address) {
        (Some(_), Some(_)) => {
            return Err(WorkflowError::invalid("shipping_address_id", "cannot be sent with shipping_address"));
        }
        (Some(address), None) => Some(save_address(tx, &address).await?),
        (None, Some((customer, saved))) => {
            let owner = load_access(tx, cart_id).await?.and_then(|c| c.customer_id);
            if owner != Some(customer) {
                return Err(WorkflowError::new("not_found", "address was not found"));
            }
            Some(ports.customer.snapshot_address(tx, customer, saved).await?)
        }
        (None, None) => None,
    };
    if let Some(address_id) = address_id {
        let sql = match tx.dialect() {
            Dialect::Postgres => {
                "UPDATE carts SET ship_address_id = $1::uuid, updated_at = now() WHERE store_id = $2::uuid AND id = $3::uuid"
            }
            Dialect::Sqlite => {
                "UPDATE carts SET ship_address_id = ?, updated_at = datetime('now') WHERE store_id = ? AND id = ?"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                sql,
                [
                    uuid_val(tx.dialect(), address_id),
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), cart_id),
                ],
            ))
            .await
            .map_err(db_err)?;
    }
    let mut preferred = patch.preferred_stock_location_id;
    // Choosing shipping leaves pickup.
    if preferred.is_none()
        && let Some(method) = patch.delivery_method_id
        && ports.fulfillment.ships(tx, method).await?
    {
        preferred = Some(None);
    }
    if let Some(location) = preferred {
        if let Some(location) = location {
            ports.fulfillment.require_pickup_location(tx, location).await?;
        } else if patch.delivery_method_id.is_none() {
            let waiting = ports.fulfillment.requirements(tx, cart_id).await?;
            let row = tx
                .conn()
                .query_one_raw(sql::query(
                    tx,
                    "SELECT id FROM carts WHERE store_id = $1 AND id = $2 AND preferred_stock_location_id IS NOT NULL",
                    vec![cart_id.into()],
                ))
                .await
                .map_err(db_err)?;
            // Leaving pickup drops the pickup method with its location.
            if row.is_some() || waiting.iter().any(|r| r.code == "pickup_location_required") {
                tx.conn()
                    .execute_raw(sql::query(
                        tx,
                        "UPDATE carts SET delivery_method_id = NULL WHERE store_id = $1 AND id = $2",
                        vec![cart_id.into()],
                    ))
                    .await
                    .map_err(db_err)?;
            }
        }
        tx.conn()
            .execute_raw(sql::query(
                tx,
                "UPDATE carts SET preferred_stock_location_id = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
                vec![cart_id.into(), location.into()],
            ))
            .await
            .map_err(db_err)?;
    }
    apply_company(tx, ports, cart_id, patch.company_id).await?;
    if let Some(po_number) = patch.po_number {
        let value = po_number
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        if value.as_ref().is_some_and(|value| value.chars().count() > 255) {
            return Err(WorkflowError::invalid("po_number", "must be at most 255 characters"));
        }
        tx.conn()
            .execute_raw(sql::query(
                tx,
                "UPDATE carts SET po_number = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
                vec![cart_id.into(), value.into()],
            ))
            .await
            .map_err(db_err)?;
    }
    if let Some(method_id) = patch.delivery_method_id {
        ports.fulfillment.require_method(tx, cart_id, method_id).await?;
        let sql = match tx.dialect() {
            Dialect::Postgres => {
                "UPDATE carts SET delivery_method_id = $1::uuid, updated_at = now() \
                 WHERE store_id = $2::uuid AND id = $3::uuid"
            }
            Dialect::Sqlite => {
                "UPDATE carts SET delivery_method_id = ?, updated_at = datetime('now') \
                 WHERE store_id = ? AND id = ?"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                sql,
                [
                    uuid_val(tx.dialect(), method_id),
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), cart_id),
                ],
            ))
            .await
            .map_err(db_err)?;
    }
    recalculate(tx, cart_id).await?;
    let cart = load_access(tx, cart_id)
        .await?
        .ok_or_else(|| WorkflowError::new("not_found", "cart was not found"))?;
    if in_checkout(&cart) {
        reserve_cart(tx, ports, cart_id).await?;
    }
    load_body(tx, ports, cart_id, true).await
}

pub async fn associate(
    tx: &mut Tx,
    ports: &Ports,
    cart_id: Uuid,
    customer_id: Uuid,
) -> Result<CartBody, WorkflowError> {
    guard_edit(tx, &*ports.fulfillment, &*ports.pricing, &*ports.payment, cart_id).await?;
    let cart = load_access(tx, cart_id)
        .await?
        .ok_or_else(|| WorkflowError::new("not_found", "cart was not found"))?;
    if let Some(existing) = cart.customer_id {
        if existing != customer_id {
            return Err(WorkflowError::new(
                "cart_already_assigned",
                "cart already belongs to another customer",
            ));
        }
    }
    // Carts are locked before customers. A delete that won this lock leaves no customer to attach.
    let locked = ports.customer.lock(tx, customer_id).await?;
    let email = locked.email.as_str();
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "UPDATE carts SET customer_id = $1::uuid, email = COALESCE(email, $2), updated_at = now() \
             WHERE store_id = $3::uuid AND id = $4::uuid"
        }
        Dialect::Sqlite => {
            "UPDATE carts SET customer_id = ?, email = COALESCE(email, ?), updated_at = datetime('now') \
             WHERE store_id = ? AND id = ?"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), customer_id),
                email.to_string().into(),
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), cart_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    let cart = load_access(tx, cart_id)
        .await?
        .ok_or_else(|| WorkflowError::new("not_found", "cart was not found"))?;
    totals::mark_stale(tx, cart_id).await?;
    if cart.company_id.is_none() {
        apply_company(tx, ports, cart_id, None).await?;
    }
    if in_checkout(&cart) {
        reserve_cart(tx, ports, cart_id).await?;
    }
    load_body(tx, ports, cart_id, false).await
}

/// Company used for catalog prices. A signed-in customer who can no longer buy
/// for the stored company is priced without that company.
pub(crate) async fn price_company(
    tx: &Tx,
    ports: &Ports,
    customer_id: Option<Uuid>,
    company_id: Option<Uuid>,
) -> Result<Option<Uuid>, WorkflowError> {
    let Some(company_id) = company_id else {
        return Ok(None);
    };
    let Some(customer_id) = customer_id else {
        return Ok(Some(company_id));
    };
    let Some(port) = ports.company.as_ref() else {
        return Ok(None);
    };
    if port
        .purchasable_by_read(tx, company_id, customer_id)
        .await?
    {
        Ok(Some(company_id))
    } else {
        Ok(None)
    }
}

/// Drop company catalog prices when the customer can no longer buy for the cart company.
pub async fn settle_company(
    db: &Db,
    ports: &Ports,
    ctx: &ecom_kernel::TenantContext,
    cart_id: Uuid,
) -> Result<(), WorkflowError> {
    let mut tx = db
        .begin(ctx)
        .await
        .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
    let cart = load_access(&tx, cart_id)
        .await?
        .ok_or_else(|| WorkflowError::new("not_found", "cart was not found"))?;
    let priced = price_company(&tx, ports, cart.customer_id, cart.company_id).await?;
    if cart.company_id.is_none() || cart.customer_id.is_none() || priced.is_some() {
        tx.commit()
            .await
            .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        return Ok(());
    }
    lock_cart(&mut tx, cart_id).await?;
    let lines = load_lines(&tx, cart_id).await?;
    for line in lines {
        if let Ok((_, price)) = orderable(
            &tx,
            ports,
            cart.channel_id,
            &cart.currency,
            line.variant_id,
            line.quantity.max(1),
            cart.customer_id,
            None,
        )
        .await
        {
            set_line_price(&mut tx, cart_id, line.variant_id, &price).await?;
        }
    }
    recalculate(&mut tx, cart_id).await?;
    tx.commit()
        .await
        .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
    Ok(())
}

async fn apply_company(
    tx: &mut Tx,
    ports: &Ports,
    cart_id: Uuid,
    explicit: Option<Option<Uuid>>,
) -> Result<(), WorkflowError> {
    let access = load_access(tx, cart_id)
        .await?
        .ok_or_else(|| WorkflowError::new("not_found", "cart was not found"))?;
    let Some(port) = ports.company.as_ref() else {
        if explicit.flatten().is_some() {
            return Err(WorkflowError::new("not_found", "company was not found"));
        }
        return Ok(());
    };
    let chosen = match explicit {
        Some(Some(company)) => {
            let Some(customer) = access.customer_id else {
                return Err(WorkflowError::new("not_found", "company was not found"));
            };
            if !port.purchasable_by(tx, company, customer).await? {
                return Err(WorkflowError::new("not_found", "company was not found"));
            }
            Some(company)
        }
        Some(None) => None,
        None => {
            if access.company_id.is_some() {
                return Ok(());
            }
            match access.customer_id {
                Some(customer) => port.sole_standing(tx, customer).await?,
                None => None,
            }
        }
    };
    if explicit.is_none() && chosen.is_none() {
        return Ok(());
    }
    tx.conn()
        .execute_raw(sql::query(
            tx,
            "UPDATE carts SET company_id = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
            vec![cart_id.into(), chosen.into()],
        ))
        .await
        .map_err(db_err)?;
    totals::mark_stale(tx, cart_id).await?;
    Ok(())
}

struct AccessRow {
    token_hash: Vec<u8>,
    customer_id: Option<Uuid>,
    company_id: Option<Uuid>,
    email: Option<String>,
    ship_address_id: Option<Uuid>,
    currency: String,
    channel_id: Uuid,
}

fn in_checkout(cart: &AccessRow) -> bool {
    cart.email.as_deref().is_some_and(|email| !email.is_empty()) || cart.ship_address_id.is_some()
}

async fn market_locale(tx: &Tx, market_id: Uuid) -> Result<(String, String), WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT currency, default_locale FROM markets WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        Dialect::Sqlite => {
            "SELECT currency, default_locale FROM markets WHERE store_id = ? AND id = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), market_id),
            ],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("not_found", "market was not found"))?;
    Ok((
        row.try_get("", "currency").map_err(db_err)?,
        row.try_get("", "default_locale")
            .unwrap_or_else(|_| "en".into()),
    ))
}

async fn load_access(tx: &Tx, cart_id: Uuid) -> Result<Option<AccessRow>, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT token_hash, customer_id, company_id, email, ship_address_id, currency, channel_id FROM carts \
             WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        Dialect::Sqlite => {
            "SELECT token_hash, customer_id, company_id, email, ship_address_id, currency, channel_id FROM carts \
             WHERE store_id = ? AND id = ?"
        }
    };
    let Some(row) = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), cart_id),
            ],
        ))
        .await
        .map_err(db_err)?
    else {
        return Ok(None);
    };
    Ok(Some(AccessRow {
        token_hash: bytes(&row, "token_hash").map_err(parse_err)?,
        customer_id: opt_uuid(tx.dialect(), &row, "customer_id").map_err(parse_err)?,
        company_id: opt_uuid(tx.dialect(), &row, "company_id").map_err(parse_err)?,
        email: row.try_get("", "email").ok(),
        ship_address_id: opt_uuid(tx.dialect(), &row, "ship_address_id").map_err(parse_err)?,
        currency: row.try_get("", "currency").map_err(db_err)?,
        channel_id: parse_uuid(tx.dialect(), &row, "channel_id").map_err(parse_err)?,
    }))
}

fn stmt(tx: &Tx, postgres: &str, sqlite: &str, id: Uuid) -> Statement {
    let sql = match tx.dialect() {
        Dialect::Postgres => postgres,
        Dialect::Sqlite => sqlite,
    };
    Statement::from_sql_and_values(
        backend(tx.dialect()),
        sql,
        [
            uuid_val(tx.dialect(), tx.store_id()),
            uuid_val(tx.dialect(), id),
        ],
    )
}

async fn exists(tx: &Tx, statement: Statement) -> Result<bool, WorkflowError> {
    Ok(tx
        .conn()
        .query_one_raw(statement)
        .await
        .map_err(db_err)?
        .is_some())
}

/// Lock the cart and refuse edits while it is completed or being completed.
async fn guard_edit(tx: &mut Tx, fulfillment: &dyn FulfillmentPort, pricing: &dyn PricingPort, payment: &dyn PaymentPort, cart_id: Uuid) -> Result<(), WorkflowError> {
    lock_cart(tx, cart_id).await?;
    let completed = stmt(
        tx,
        "SELECT id FROM carts WHERE store_id = $1::uuid AND id = $2::uuid AND completed_at IS NOT NULL",
        "SELECT id FROM carts WHERE store_id = ? AND id = ? AND completed_at IS NOT NULL",
        cart_id,
    );
    if exists(tx, completed).await? {
        return Err(WorkflowError::new("cart_completed", "cart is completed"));
    }
    let order = tx
        .conn()
        .query_one_raw(stmt(
            tx,
            "SELECT id FROM orders WHERE store_id = $1::uuid AND cart_id = $2::uuid",
            "SELECT id FROM orders WHERE store_id = ? AND cart_id = ?",
            cart_id,
        ))
        .await
        .map_err(db_err)?;
    let in_progress = || WorkflowError::new("completion_in_progress", "checkout is in progress");
    match order {
        Some(row) => {
            let order_id = parse_uuid(tx.dialect(), &row, "id").map_err(parse_err)?;
            lock_order(tx, order_id).await?;
            if order_status(tx, order_id).await? != "draft" {
                return Err(WorkflowError::new("cart_completed", "cart is completed"));
            }
            if payment_succeeded(tx, order_id).await? || money_held(tx, order_id).await? {
                return Err(WorkflowError::new(
                    "cart_locked_by_payment",
                    "cart is locked by its payment",
                ));
            }
            if draft_is_live(tx, cart_id, order_id).await? {
                return Err(in_progress());
            }
            rollback_draft(tx, fulfillment, pricing, payment, cart_id, order_id).await?;
            let still = stmt(
                tx,
                "SELECT id FROM orders WHERE store_id = $1::uuid AND id = $2::uuid",
                "SELECT id FROM orders WHERE store_id = ? AND id = ?",
                order_id,
            );
            if exists(tx, still).await? {
                return Err(in_progress());
            }
        }
        None => {
            if claim_is_fresh(tx, cart_id).await? {
                return Err(in_progress());
            }
            let held = stmt(
                tx,
                "SELECT id FROM payments WHERE store_id = $1::uuid AND cart_id = $2::uuid \
                 AND status IN ('processing', 'pending', 'completed') LIMIT 1",
                "SELECT id FROM payments WHERE store_id = ? AND cart_id = ? \
                 AND status IN ('processing', 'pending', 'completed') LIMIT 1",
                cart_id,
            );
            if exists(tx, held).await? {
                return Err(WorkflowError::new(
                    "cart_locked_by_payment",
                    "cart is locked by its payment",
                ));
            }
            clear_claim(tx, cart_id).await?;
        }
    }
    Ok(())
}

fn has_orders() -> WorkflowError {
    WorkflowError::new("customer_has_orders", "a checkout of this customer is in progress")
}

/// The order made from a cart and whether the cart holds a completion claim.
async fn checkout_state(tx: &Tx, cart: Uuid) -> Result<(Option<Uuid>, bool), WorkflowError> {
    let sql = "SELECT o.id AS order_id, CASE WHEN c.completing_at IS NULL THEN 0 ELSE 1 END AS claimed FROM carts c \
               LEFT JOIN orders o ON o.store_id = c.store_id AND o.cart_id = c.id WHERE c.store_id = $1 AND c.id = $2";
    let row = tx.conn().query_one_raw(sql::query(tx, sql, vec![cart.into()])).await.map_err(db_err)?;
    let Some(row) = row else { return Ok((None, false)) };
    Ok((opt_uuid(tx.dialect(), &row, "order_id").map_err(parse_err)?, row.try_get::<i32>("", "claimed").map_err(db_err)? == 1))
}

async fn claim_is_fresh(tx: &Tx, cart_id: Uuid) -> Result<bool, WorkflowError> {
    let sql = stmt(
        tx,
        "SELECT id FROM carts WHERE store_id = $1::uuid AND id = $2::uuid \
         AND completing_at > now() - interval '5 minutes'",
        "SELECT id FROM carts WHERE store_id = ? AND id = ? \
         AND completing_at > datetime('now', '-5 minutes')",
        cart_id,
    );
    exists(tx, sql).await
}

async fn payment_in_flight(tx: &Tx, order_id: Uuid) -> Result<bool, WorkflowError> {
    let sql = stmt(
        tx,
        "SELECT id FROM payments WHERE store_id = $1::uuid AND order_id = $2::uuid AND status = 'processing' LIMIT 1",
        "SELECT id FROM payments WHERE store_id = ? AND order_id = ? AND status = 'processing' LIMIT 1",
        order_id,
    );
    exists(tx, sql).await
}

/// Whether the draft's payment has been claimed by or taken through the provider.
async fn payment_started(tx: &Tx, order_id: Uuid) -> Result<bool, WorkflowError> {
    // In flight first, so a payment settling between the reads is still seen.
    Ok(payment_in_flight(tx, order_id).await? || payment_succeeded(tx, order_id).await? || money_held(tx, order_id).await?)
}

/// Whether another complete may still be running this draft.
async fn draft_is_live(tx: &Tx, cart_id: Uuid, order_id: Uuid) -> Result<bool, WorkflowError> {
    if payment_started(tx, order_id).await? {
        return Ok(true);
    }
    Ok(claim_is_fresh(tx, cart_id).await? && !payment_failed(tx, order_id).await?)
}

/// Discard a draft that holds no money and reopen its cart. The caller holds the cart lock.
async fn rollback_draft(
    tx: &mut Tx,
    fulfillment: &dyn FulfillmentPort,
    pricing: &dyn PricingPort,
    payment: &dyn PaymentPort,
    cart_id: Uuid,
    order_id: Uuid,
) -> Result<(), WorkflowError> {
    let draft = stmt(
        tx,
        "SELECT id FROM orders WHERE store_id = $1::uuid AND id = $2::uuid AND status = 'draft'",
        "SELECT id FROM orders WHERE store_id = ? AND id = ? AND status = 'draft'",
        order_id,
    );
    if !exists(tx, draft).await? {
        return Ok(());
    }
    lock_order(tx, order_id).await?;
    let dialect = tx.dialect();
    if dialect == Dialect::Postgres {
        // Keep a concurrent claim from starting between this check and the move.
        tx.conn()
            .query_all_raw(stmt(
                tx,
                "SELECT id FROM payments WHERE store_id = $1::uuid AND order_id = $2::uuid FOR UPDATE",
                "",
                order_id,
            ))
            .await
            .map_err(db_err)?;
    }
    if money_held(tx, order_id).await? || payment_in_flight(tx, order_id).await? {
        return Ok(());
    }
    let draft = ecom_kernel::ports::dto::PurchaseRef::Order(order_id);
    pricing.release_purchase(tx, draft).await?;
    stored_value::reopen(tx, pricing, payment, cart_id, order_id).await?;
    pricing.clear_adjustments(tx, draft).await?;
    fulfillment.return_to_cart(tx, order_id, cart_id).await?;
    let values = [
        uuid_val(dialect, cart_id),
        uuid_val(dialect, tx.store_id()),
        uuid_val(dialect, order_id),
    ];
    let move_pay = match dialect {
        Dialect::Postgres => {
            "UPDATE payments SET cart_id = $1::uuid, order_id = NULL, updated_at = now() \
             WHERE store_id = $2::uuid AND order_id = $3::uuid"
        }
        Dialect::Sqlite => {
            "UPDATE payments SET cart_id = ?, order_id = NULL, updated_at = datetime('now') \
             WHERE store_id = ? AND order_id = ?"
        }
    };
    let statements = [
        Statement::from_sql_and_values(backend(dialect), move_pay, values),
        stmt(
            tx,
            "DELETE FROM line_items WHERE store_id = $1::uuid AND order_id = $2::uuid",
            "DELETE FROM line_items WHERE store_id = ? AND order_id = ?",
            order_id,
        ),
        stmt(
            tx,
            "DELETE FROM orders WHERE store_id = $1::uuid AND id = $2::uuid AND status = 'draft'",
            "DELETE FROM orders WHERE store_id = ? AND id = ? AND status = 'draft'",
            order_id,
        ),
    ];
    for statement in statements {
        tx.conn().execute_raw(statement).await.map_err(db_err)?;
    }
    clear_claim(tx, cart_id).await
}

async fn clear_claim(tx: &mut Tx, cart_id: Uuid) -> Result<(), WorkflowError> {
    let sql = stmt(
        tx,
        "UPDATE carts SET completing_at = NULL WHERE store_id = $1::uuid AND id = $2::uuid AND completing_at IS NOT NULL",
        "UPDATE carts SET completing_at = NULL WHERE store_id = ? AND id = ? AND completing_at IS NOT NULL",
        cart_id,
    );
    tx.conn().execute_raw(sql).await.map_err(db_err)?;
    Ok(())
}

async fn lock_cart(tx: &mut Tx, cart_id: Uuid) -> Result<(), WorkflowError> {
    // A SQLite SELECT takes no lock, so write the row to serialize with other writers.
    if tx.dialect() == Dialect::Sqlite {
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                "UPDATE carts SET updated_at = updated_at WHERE store_id = ? AND id = ?",
                [
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), cart_id),
                ],
            ))
            .await
            .map_err(db_err)?;
    }
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM carts WHERE store_id = $1::uuid AND id = $2::uuid FOR UPDATE"
        }
        Dialect::Sqlite => "SELECT id FROM carts WHERE store_id = ? AND id = ?",
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), cart_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    if row.is_none() {
        return Err(WorkflowError::new("not_found", "cart was not found"));
    }
    Ok(())
}

async fn line_qty(tx: &Tx, cart_id: Uuid, variant_id: Uuid) -> Result<i32, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT COALESCE(SUM(quantity), 0)::bigint AS quantity FROM line_items \
             WHERE store_id = $1::uuid AND cart_id = $2::uuid AND variant_id = $3::uuid"
        }
        Dialect::Sqlite => {
            "SELECT COALESCE(SUM(quantity), 0) AS quantity FROM line_items \
             WHERE store_id = ? AND cart_id = ? AND variant_id = ?"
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
        .ok_or_else(|| WorkflowError::new("internal_error", "line quantity missing"))?;
    let quantity: i64 = row.try_get("", "quantity").map_err(db_err)?;
    Ok(quantity as i32)
}

pub(crate) async fn set_line_price(
    tx: &mut Tx,
    cart_id: Uuid,
    variant_id: Uuid,
    price: &str,
) -> Result<(), WorkflowError> {
    let amount = Decimal::from_str(price).unwrap_or(Decimal::ZERO);
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "UPDATE line_items SET price = $1::numeric, updated_at = now() \
             WHERE store_id = $2::uuid AND cart_id = $3::uuid AND variant_id = $4::uuid"
        }
        Dialect::Sqlite => {
            "UPDATE line_items SET price = ?, updated_at = datetime('now') \
             WHERE store_id = ? AND cart_id = ? AND variant_id = ?"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                money_bind(tx.dialect(), amount)?,
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), cart_id),
                uuid_val(tx.dialect(), variant_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(())
}

async fn set_line_qty(
    tx: &mut Tx,
    cart_id: Uuid,
    variant_id: Uuid,
    quantity: i32,
) -> Result<(), WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "UPDATE line_items SET quantity = $1, updated_at = now() \
             WHERE store_id = $2::uuid AND cart_id = $3::uuid AND variant_id = $4::uuid"
        }
        Dialect::Sqlite => {
            "UPDATE line_items SET quantity = ?, updated_at = datetime('now') \
             WHERE store_id = ? AND cart_id = ? AND variant_id = ?"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                quantity.into(),
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), cart_id),
                uuid_val(tx.dialect(), variant_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(())
}

async fn insert_line(
    tx: &mut Tx,
    cart_id: Uuid,
    variant_id: Uuid,
    product_id: Uuid,
    quantity: i32,
    price: &str,
    currency: &str,
    name: &str,
    sku: Option<&str>,
    options_text: &str,
) -> Result<(), WorkflowError> {
    let id = Uuid::now_v7();
    let amount = Decimal::from_str(price).unwrap_or(Decimal::ZERO);
    let match_key = Sha256::digest(b"{}").to_vec();
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO line_items (id, store_id, cart_id, variant_id, product_id, quantity, currency, price, price_source, name, sku, options_text, match_key, metadata, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, $5::uuid, $6, $7, $8::numeric, 'provider', $9, $10, $11, $12, '{}'::jsonb, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO line_items (id, store_id, cart_id, variant_id, product_id, quantity, currency, price, price_source, name, sku, options_text, match_key, metadata, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'provider', ?, ?, ?, ?, '{}', datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), cart_id),
                uuid_val(tx.dialect(), variant_id),
                uuid_val(tx.dialect(), product_id),
                quantity.into(),
                currency.to_string().into(),
                money_bind(tx.dialect(), amount)?,
                name.to_string().into(),
                sku.unwrap_or("").to_string().into(),
                Some(options_text.to_string()).filter(|t| !t.is_empty()).into(),
                match_key.into(),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(())
}

async fn product_name(tx: &Tx, product_id: Uuid) -> Result<String, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT name FROM products WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        Dialect::Sqlite => "SELECT name FROM products WHERE store_id = ? AND id = ?",
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), product_id),
            ],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("not_orderable", "product was not found"))?;
    row.try_get("", "name").map_err(db_err)
}

async fn recalculate(tx: &mut Tx, cart_id: Uuid) -> Result<(), WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT quantity, price FROM line_items WHERE store_id = $1::uuid AND cart_id = $2::uuid"
        }
        Dialect::Sqlite => {
            "SELECT quantity, price FROM line_items WHERE store_id = ? AND cart_id = ?"
        }
    };
    let rows = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), cart_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    let mut quantity = 0i32;
    let mut item_total = Decimal::ZERO;
    for row in rows {
        let qty: i32 = row.try_get("", "quantity").map_err(db_err)?;
        let price = money_text(tx.dialect(), &row, "price")?;
        let amount = Decimal::from_str(&price).unwrap_or(Decimal::ZERO);
        quantity += qty;
        item_total += amount * Decimal::from(qty);
    }
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "UPDATE carts SET total_quantity = $1, item_total = CAST($2 AS numeric), total = CAST($3 AS numeric) + delivery_total, totals_stale = TRUE, lock_version = lock_version + 1, delivery_quote_fingerprint = NULL, updated_at = now() \
             WHERE store_id = $4::uuid AND id = $5::uuid"
        }
        Dialect::Sqlite => {
            "UPDATE carts SET total_quantity = ?, item_total = ?, total = ? + delivery_total, totals_stale = 1, lock_version = lock_version + 1, delivery_quote_fingerprint = NULL, updated_at = datetime('now') \
             WHERE store_id = ? AND id = ?"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                quantity.into(),
                money_bind(tx.dialect(), item_total)?,
                money_bind(tx.dialect(), item_total)?,
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), cart_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(())
}

fn is_country(code: &str) -> bool {
    code.len() == 2 && code.bytes().all(|b| b.is_ascii_alphabetic())
}

async fn save_address(tx: &mut Tx, input: &AddressInput) -> Result<Uuid, WorkflowError> {
    if input.city.trim().is_empty() || !is_country(input.country_code.trim()) {
        return Err(WorkflowError::new("validation_error", "address is invalid"));
    }
    let id = Uuid::now_v7();
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO addresses (id, store_id, owner_type, first_name, last_name, address1, address2, city, postal_code, country_code, state_code, metadata, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, 'none', $3, $4, $5, $6, $7, $8, $9, $10, '{}'::jsonb, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO addresses (id, store_id, owner_type, first_name, last_name, address1, address2, city, postal_code, country_code, state_code, metadata, created_at, updated_at) \
             VALUES (?, ?, 'none', ?, ?, ?, ?, ?, ?, ?, ?, '{}', datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), tx.store_id()),
                input.first_name.clone().unwrap_or_default().into(),
                input.last_name.clone().unwrap_or_default().into(),
                input.address1.clone().unwrap_or_default().into(),
                input.address2.clone().into(),
                input.city.trim().to_string().into(),
                input.postal_code.clone().unwrap_or_default().into(),
                input.country_code.trim().to_ascii_uppercase().into(),
                input.state_code.clone().into(),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(id)
}

async fn reserve_cart(tx: &mut Tx, ports: &Ports, cart_id: Uuid) -> Result<(), WorkflowError> {
    let items = ports.fulfillment.stock_lines(tx, cart_id).await?;
    // reserve replaces the cart's previous holds in one locked pass.
    if awaits_pickup(tx, cart_id, &items).await? {
        return ports.inventory.reserve_available(tx, cart_id, &items).await;
    }
    ports.inventory.reserve(tx, cart_id, &items).await
}

/// Whether an unplaced cart holds units only a pickup location can supply.
async fn awaits_pickup(
    tx: &Tx,
    cart_id: Uuid,
    items: &[ecom_kernel::ports::dto::StockLine],
) -> Result<bool, WorkflowError> {
    if !unplaced(tx, cart_id).await? {
        return Ok(false);
    }
    let mut found = false;
    for item in items {
        if stock_short(tx, cart_id, item.variant_id, item.quantity, false).await? {
            if stock_short(tx, cart_id, item.variant_id, item.quantity, true).await? {
                return Ok(false);
            }
            found = true;
        }
    }
    Ok(found)
}

/// The client-facing cart. Every body it returns has its requirements evaluated.
async fn load_body(
    tx: &Tx,
    ports: &Ports,
    cart_id: Uuid,
    completing: bool,
) -> Result<CartBody, WorkflowError> {
    let (body, version) = read_body(tx, ports, cart_id, completing).await?;
    // Each statement of an unlocked read can see a newer cart.
    if totals::version(tx, cart_id).await? != version {
        return Ok(read_body(tx, ports, cart_id, completing).await?.0);
    }
    Ok(body)
}

async fn read_body(
    tx: &Tx,
    ports: &Ports,
    cart_id: Uuid,
    completing: bool,
) -> Result<(CartBody, i32), WorkflowError> {
    let dialect = tx.dialect();
    let completed_at = ecom_db::dialect::rfc3339_expr(dialect, "c.completed_at");
    let sql = format!(
        "SELECT c.channel_id, c.email, c.currency, c.item_total, c.delivery_total, c.discount_total, c.manual_discount_total, \
         c.included_tax_total, c.additional_tax_total, c.total, c.total_quantity, \
         c.delivery_method_id, c.preferred_stock_location_id, c.ship_address_id, c.customer_id, c.company_id, c.po_number, c.totals_stale, c.lock_version, {completed_at} AS completed_at, \
         (SELECT o.id FROM orders o WHERE o.store_id = c.store_id AND o.cart_id = c.id AND c.completed_at IS NOT NULL) AS order_id \
         FROM carts c WHERE c.store_id = $1 AND c.id = $2"
    );
    let row = tx
        .conn()
        .query_one_raw(sql::query(tx, &sql, vec![cart_id.into()]))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("not_found", "cart was not found"))?;
    let items = load_lines(tx, cart_id).await?;
    let email: Option<String> = row.try_get("", "email").ok();
    let ship_address_id = opt_uuid(dialect, &row, "ship_address_id").map_err(parse_err)?;
    let delivery_method_id = opt_uuid(dialect, &row, "delivery_method_id").map_err(parse_err)?;
    let total = money_text(dialect, &row, "total")?;
    let currency: String = row.try_get("", "currency").map_err(db_err)?;
    let item_total = money_text(dialect, &row, "item_total")?;
    let discount_total = sum_money(
        &money_text(dialect, &row, "discount_total")?,
        &money_text(dialect, &row, "manual_discount_total")?,
    );
    let shipping_total = money_text(dialect, &row, "delivery_total")?;
    let tax_total = sum_money(
        &money_text(dialect, &row, "included_tax_total")?,
        &money_text(dialect, &row, "additional_tax_total")?,
    );
    let customer_id = opt_uuid(dialect, &row, "customer_id").map_err(parse_err)?;
    let company_id = opt_uuid(dialect, &row, "company_id").map_err(parse_err)?;
    let priced_company = price_company(tx, ports, customer_id, company_id).await?;
    let company_lost = company_id.is_some() && priced_company.is_none() && customer_id.is_some();
    let completed_at: Option<String> = row.try_get("", "completed_at").map_err(db_err)?;
    let channel_id = parse_uuid(dialect, &row, "channel_id").map_err(parse_err)?;
    let catalog = completed_at
        .is_none()
        .then_some((ports, channel_id, currency.as_str()));
    let mut requirements = evaluate(
        tx,
        ports,
        catalog,
        cart_id,
        email.as_deref(),
        ship_address_id,
        delivery_method_id,
        &items,
        &total,
        completing,
        &currency,
        &item_total,
        &discount_total,
        &shipping_total,
        &tax_total,
        customer_id,
        priced_company,
    )
    .await?;
    if company_lost {
        requirements.insert(0, req("cart", "company_not_purchasable"));
    }
    let order_id = opt_uuid(dialect, &row, "order_id").map_err(parse_err)?;
    let fulfillments = delivery::cart_fulfillments(tx, ports, cart_id, order_id).await?;
    let current_step = current_step(&requirements);
    let completed_steps = completed_steps(&current_step);
    let shipping_address = match ship_address_id {
        Some(id) => load_address(tx, id).await?,
        None => None,
    };
    let version = row.try_get("", "lock_version").map_err(db_err)?;
    let body = CartBody {
        id: cart_id,
        email,
        currency,
        item_total: money_text(dialect, &row, "item_total")?,
        delivery_total: money_text(dialect, &row, "delivery_total")?,
        total,
        total_quantity: row.try_get("", "total_quantity").map_err(db_err)?,
        delivery_method_id,
        preferred_stock_location_id: opt_uuid(dialect, &row, "preferred_stock_location_id").map_err(parse_err)?,
        ship_address_id,
        customer_id: opt_uuid(dialect, &row, "customer_id").map_err(parse_err)?,
        company_id,
        channel_id,
        po_number: row.try_get("", "po_number").ok(),
        po_number_required: match priced_company {
            Some(id) => match &ports.company {
                Some(port) => port.po_number_required(tx, id).await.unwrap_or(false),
                None => false,
            },
            None => false,
        },
        current_step,
        completed_steps,
        requirements,
        items,
        shipping_address,
        totals_stale: sql::flag(&row, "totals_stale").map_err(parse_err)?,
        order_id,
        fulfillments,
        totals: purchase_totals(tx, &*ports.pricing, ecom_kernel::ports::dto::PurchaseRef::Cart(cart_id)).await?,
        completed_at,
    };
    Ok((body, version))
}

/// The order's shipping address and its id.
pub async fn order_shipping_address(tx: &Tx, order_id: Uuid) -> Result<Option<(Uuid, AddressInput)>, WorkflowError> {
    let row = tx
        .conn()
        .query_one_raw(sql::query(tx, "SELECT ship_address_id FROM orders WHERE store_id = $1 AND id = $2", vec![order_id.into()]))
        .await
        .map_err(db_err)?;
    let Some(row) = row else { return Ok(None) };
    let Some(id) = opt_uuid(tx.dialect(), &row, "ship_address_id").map_err(parse_err)? else {
        return Ok(None);
    };
    Ok(load_address(tx, id).await?.map(|address| (id, address)))
}

async fn load_address(tx: &Tx, id: Uuid) -> Result<Option<AddressInput>, WorkflowError> {
    let sql = "SELECT first_name, last_name, address1, address2, city, postal_code, country_code, state_code \
               FROM addresses WHERE store_id = $1 AND id = $2";
    let Some(row) = tx
        .conn()
        .query_one_raw(sql::query(tx, sql, vec![id.into()]))
        .await
        .map_err(db_err)?
    else {
        return Ok(None);
    };
    let text = |col| text(&row, col);
    Ok(Some(AddressInput {
        first_name: text("first_name")?,
        last_name: text("last_name")?,
        address1: text("address1")?,
        address2: text("address2")?,
        city: row.try_get("", "city").map_err(db_err)?,
        postal_code: text("postal_code")?,
        country_code: row.try_get("", "country_code").map_err(db_err)?,
        state_code: text("state_code")?,
    }))
}

/// An optional text column, with the empty string written for absence read back as `None`.
fn text(row: &sea_orm::QueryResult, col: &str) -> Result<Option<String>, WorkflowError> {
    let value: Option<String> = row.try_get("", col).map_err(db_err)?;
    Ok(value.filter(|value| !value.is_empty()))
}

async fn load_lines(tx: &Tx, cart_id: Uuid) -> Result<Vec<LineBody>, WorkflowError> {
    let sql = "SELECT id, variant_id, product_id, quantity, price, name, sku, options_text FROM line_items \
               WHERE store_id = $1 AND cart_id = $2 ORDER BY id";
    let rows = tx
        .conn()
        .query_all_raw(sql::query(tx, sql, vec![cart_id.into()]))
        .await
        .map_err(db_err)?;
    rows.iter().map(|row| line_body(tx.dialect(), row)).collect()
}

fn line_body(dialect: Dialect, row: &sea_orm::QueryResult) -> Result<LineBody, WorkflowError> {
    let quantity: i32 = row.try_get("", "quantity").map_err(db_err)?;
    let price = money_text(dialect, row, "price")?;
    let unit = Decimal::from_str(&price).unwrap_or(Decimal::ZERO);
    Ok(LineBody {
        id: parse_uuid(dialect, row, "id").map_err(parse_err)?,
        variant_id: parse_uuid(dialect, row, "variant_id").map_err(parse_err)?,
        product_id: parse_uuid(dialect, row, "product_id").map_err(parse_err)?,
        quantity,
        amount: trim_amount(&(unit * Decimal::from(quantity)).to_string()),
        price,
        name: row.try_get("", "name").map_err(db_err)?,
        sku: text(row, "sku")?,
        options_text: text(row, "options_text")?.unwrap_or_default(),
        seller_id: None,
    })
}

/// `catalog` is set for open carts, whose lines must still be orderable.
async fn evaluate(
    tx: &Tx,
    ports: &Ports,
    catalog: Option<(&Ports, Uuid, &str)>,
    cart_id: Uuid,
    email: Option<&str>,
    ship_address_id: Option<Uuid>,
    delivery_method_id: Option<Uuid>,
    items: &[LineBody],
    total: &str,
    completing: bool,
    currency: &str,
    item_total: &str,
    discount_total: &str,
    shipping_total: &str,
    tax_total: &str,
    customer_id: Option<Uuid>,
    company_id: Option<Uuid>,
) -> Result<Vec<RequirementView>, WorkflowError> {
    let mut out = Vec::new();
    if items.is_empty() {
        out.push(req("cart", "line_items_required"));
    }
    if let Some((ports, channel_id, currency)) = catalog {
        let ids: Vec<Uuid> = items.iter().map(|item| item.variant_id).collect();
        let quantities: Vec<i32> = items.iter().map(|item| item.quantity).collect();
        let orderable = orderable_variants(
            tx,
            ports,
            channel_id,
            currency,
            &ids,
            &quantities,
            customer_id,
            company_id,
        )
        .await?;
        if ids.iter().any(|id| !orderable.contains_key(id)) {
            out.push(req("cart", "not_orderable"));
        }
        let mut summed: HashMap<Uuid, i32> = HashMap::new();
        for item in items {
            *summed.entry(item.variant_id).or_default() += item.quantity;
        }
        for (variant_id, quantity) in summed {
            match ports
                .pricing
                .quantity_allowed(
                    tx,
                    &price_request(variant_id, currency, quantity, customer_id, company_id),
                    variant_id,
                    quantity,
                )
                .await
            {
                Ok(()) => {}
                Err(err) if err.code == "not_orderable" => {
                    if !out.iter().any(|row| row.code == "not_orderable") {
                        out.push(req("cart", "not_orderable"));
                    }
                }
                Err(err) if err.code == "quantity_below_catalog_rule" => {
                    out.push(req("cart", "quantity_below_catalog_rule"));
                    break;
                }
                Err(err) => return Err(err),
            }
        }
    }
    if let (Some(company_id), Some(port)) = (company_id, ports.company.as_ref())
        && port.po_number_required(tx, company_id).await.unwrap_or(false)
    {
        let row = tx
            .conn()
            .query_one_raw(sql::query(
                tx,
                "SELECT po_number FROM carts WHERE store_id = $1 AND id = $2",
                vec![cart_id.into()],
            ))
            .await
            .map_err(db_err)?;
        let po: Option<String> = row.and_then(|row| row.try_get("", "po_number").ok());
        if po.as_deref().is_none_or(|value| value.trim().is_empty()) {
            out.push(req("address", "po_number_required"));
        }
    }
    if email.is_none_or(|value| value.trim().is_empty()) {
        out.push(req("address", "email_required"));
    }
    if let Some((ports, _, _)) = catalog
        && !items.is_empty()
    {
        out.extend(delivery::delivery_requirements(tx, ports, cart_id, delivery_method_id).await?);
    }
    let amount = Decimal::from_str(total).unwrap_or(Decimal::ZERO);
    // A zero total needs no payment; completion reports it as not_required.
    let amount = if amount > Decimal::ZERO { amount - stored_value::applied(tx, cart_id).await? } else { amount };
    if amount > Decimal::ZERO {
        let (chosen, held) = checkout_payment(tx, cart_id).await?;
        if !chosen {
            out.push(req("payment", "payment_required"));
        }
        // Money already taken pays the cart even after its methods were turned off.
        if !held && !has_payment_method(tx).await? {
            out.push(req("payment", "payment_method_unavailable"));
        }
    }
    if completing || ship_address_id.is_some() || email.is_some_and(|value| !value.is_empty()) {
        let anywhere = unplaced(tx, cart_id).await?;
        let held = match catalog {
            Some((ports, _, _)) => Some(ports.fulfillment.stock_lines(tx, cart_id).await?),
            None => None,
        };
        for item in items {
            if held
                .as_ref()
                .is_some_and(|h| !h.iter().any(|s| s.variant_id == item.variant_id))
            {
                continue;
            }
            if stock_short(tx, cart_id, item.variant_id, item.quantity, anywhere).await? {
                out.push(req("cart", "out_of_stock"));
                break;
            }
        }
    }
    // Plugin requirements are appended. A plugin cannot drop a core requirement.
    let tenant = TenantContext::new(tx.store_id(), "checkout");
    let lines: Vec<serde_json::Value> = items
        .iter()
        .map(|item| {
            serde_json::json!({
                "id": item.id.to_string(),
                "variant_id": item.variant_id.to_string(),
                "product_id": item.product_id.to_string(),
                "sku": item.sku,
                "name": item.name,
                "quantity": item.quantity,
                "unit_price": { "amount": item.price, "currency": currency },
                "subtotal": { "amount": item.amount, "currency": currency },
                "discount": { "amount": "0", "currency": currency },
                "custom_fields": "{}",
                "metadata": "{}",
            })
        })
        .collect();
    let cart = serde_json::json!({
        "id": cart_id.to_string(),
        "kind": "cart",
        "customer_id": customer_id.map(|id| id.to_string()),
        "email": email,
        "currency": currency,
        "lines": lines,
        "item_total": { "amount": item_total, "currency": currency },
        "discount_total": { "amount": discount_total, "currency": currency },
        "shipping_total": { "amount": shipping_total, "currency": currency },
        "tax_total": { "amount": tax_total, "currency": currency },
        "total": { "amount": total, "currency": currency },
        "custom_fields": "{}",
        "metadata": "{}",
    });
    let enabled = enabled_plugins(tx).await?;
    let call = ecom_kernel::PluginCall {
        surface: "store".into(),
        actor_kind: if customer_id.is_some() {
            "customer".into()
        } else {
            "guest".into()
        },
        actor_id: customer_id.map(|id| id.to_string()),
        currency: currency.to_string(),
    };
    let extra = ecom_kernel::with_plugin_call(
        call,
        ecom_kernel::with_enabled_plugins(
            enabled.clone(),
            ecom_kernel::with_held_tx(
                tx,
                ports.plugins.checkout_requirements(&tenant, cart, completing),
            ),
        ),
    )
    .await
    .map_err(|err| WorkflowError::new(err.code, err.message))?;
    for row in extra {
        let code = row.get("code").and_then(|v| v.as_str()).unwrap_or("plugin_required");
        let step = row.get("step").and_then(|v| v.as_str()).unwrap_or("confirm");
        // The host returns a requirement only for a plugin this call ran, including
        // a suspended plugin whose half-open probe just succeeded. That plugin was
        // not in the enabled list loaded before the probe.
        if out.iter().any(|existing| existing.code == code) {
            continue;
        }
        out.push(RequirementView {
            code: code.into(),
            step: step.into(),
        });
    }
    Ok(out)
}

async fn enabled_plugins(tx: &Tx) -> Result<Vec<String>, WorkflowError> {
    let sql = "SELECT i.key AS key FROM store_plugins sp \
               JOIN plugin_installations i ON i.id = sp.plugin_id \
               WHERE sp.store_id = $1 AND sp.status = 'enabled'";
    let rows = tx
        .conn()
        .query_all_raw(sql::query(tx, sql, vec![]))
        .await
        .map_err(db_err)?;
    rows.iter()
        .map(|row| row.try_get("", "key").map_err(db_err))
        .collect()
}

fn req(step: &str, code: &str) -> RequirementView {
    RequirementView {
        code: code.into(),
        step: step.into(),
    }
}

fn current_step(requirements: &[RequirementView]) -> String {
    let Some(first) = requirements.first() else {
        return "confirm".into();
    };
    if first.step == "cart" {
        "address".into()
    } else {
        first.step.clone()
    }
}

fn completed_steps(current: &str) -> Vec<String> {
    let order = ["address", "delivery", "payment", "confirm"];
    order
        .iter()
        .take_while(|step| **step != current)
        .map(|step| (*step).to_string())
        .collect()
}

/// Whether the cart has a usable payment and whether one already holds money.
async fn checkout_payment(tx: &Tx, cart_id: Uuid) -> Result<(bool, bool), WorkflowError> {
    // Prepare moves the payment onto the draft, so cart_id is null and order_id is set.
    // A payment not yet taken needs its method to still be offered.
    let rows = tx
        .conn()
        .query_all_raw(sql::query(
            tx,
            "SELECT p.status FROM payments p JOIN payment_methods m ON m.store_id = p.store_id AND m.id = p.payment_method_id \
             WHERE p.store_id = $1 AND p.store_credit_id IS NULL AND (p.status IN ('pending', 'processing', 'completed') \
               OR (p.status IN ('checkout', 'failed') AND m.active AND m.storefront_visible AND m.deleted_at IS NULL)) \
             AND (p.cart_id = $2 OR p.order_id IN ( \
               SELECT o.id FROM orders o WHERE o.store_id = $1 AND o.cart_id = $2))",
            vec![cart_id.into()],
        ))
        .await
        .map_err(db_err)?;
    let mut held = false;
    for row in &rows {
        let status: String = row.try_get("", "status").map_err(db_err)?;
        held |= matches!(status.as_str(), "pending" | "completed");
    }
    Ok((!rows.is_empty(), held))
}

async fn has_payment_method(tx: &Tx) -> Result<bool, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM payment_methods WHERE store_id = $1::uuid AND active AND storefront_visible AND deleted_at IS NULL LIMIT 1"
        }
        Dialect::Sqlite => {
            "SELECT id FROM payment_methods WHERE store_id = ? AND active = 1 AND storefront_visible = 1 AND deleted_at IS NULL LIMIT 1"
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
    Ok(row.is_some())
}

/// Whether the cart has neither a shipping address nor a pickup location.
async fn unplaced(tx: &Tx, cart_id: Uuid) -> Result<bool, WorkflowError> {
    exists(
        tx,
        sql::query(
            tx,
            "SELECT id FROM carts WHERE store_id = $1 AND id = $2 \
             AND ship_address_id IS NULL AND preferred_stock_location_id IS NULL",
            vec![cart_id.into()],
        ),
    )
    .await
}

/// With `anywhere`, a cart without a destination may draw on the best open pickup location.
async fn stock_short(
    tx: &Tx,
    cart_id: Uuid,
    variant_id: Uuid,
    quantity: i32,
    anywhere: bool,
) -> Result<bool, WorkflowError> {
    // One statement, so expired and live holds are judged against the same timestamp.
    // Expired cart holds stay counted in reserved_count until their level is next locked.
    let pickup = if anywhere {
        " OR (s.active AND s.pickup_enabled \
           AND NOT EXISTS (SELECT 1 FROM carts c WHERE c.store_id = $1 AND c.id = $3 AND c.ship_address_id IS NOT NULL) \
           AND EXISTS (SELECT 1 FROM delivery_method_stock_locations p JOIN delivery_methods m \
             ON m.store_id = p.store_id AND m.id = p.delivery_method_id \
             WHERE p.store_id = s.store_id AND p.stock_location_id = s.id \
             AND m.fulfillment_type = 'pickup' AND m.active AND m.storefront_visible AND m.deleted_at IS NULL))"
    } else {
        ""
    };
    let sql = format!(
        "SELECT COALESCE(MAX(t.free), 0)::bigint AS available, \
         (SELECT COUNT(*) FROM variants v WHERE v.store_id = $1 AND v.id = $2 \
           AND NOT v.track_inventory)::bigint AS untracked \
         FROM (SELECT SUM(l.count_on_hand - l.allocated_count - l.reserved_count + COALESCE(( \
           SELECT SUM(r.quantity) FROM stock_reservations r \
           WHERE r.store_id = l.store_id AND r.stock_level_id = l.id \
           AND r.cart_id IS NOT NULL AND r.order_id IS NULL \
           AND (r.expires_at <= now() OR r.cart_id = $3) \
         ), 0)) AS free \
         FROM stock_levels l JOIN stock_locations s \
         ON s.store_id = l.store_id AND s.id = l.stock_location_id \
         WHERE l.store_id = $1 AND l.variant_id = $2 AND l.deleted_at IS NULL \
         AND s.seller_id IS NULL AND s.deleted_at IS NULL \
         AND CASE WHEN EXISTS (SELECT 1 FROM carts c WHERE c.store_id = $1 AND c.id = $3 AND c.preferred_stock_location_id IS NOT NULL) \
           THEN s.id = (SELECT c.preferred_stock_location_id FROM carts c WHERE c.store_id = $1 AND c.id = $3) AND s.active \
           ELSE s.is_default{pickup} END GROUP BY s.id) t"
    );
    let row = tx
        .conn()
        .query_one_raw(sql::query(
            tx,
            &sql,
            vec![variant_id.into(), cart_id.into()],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("internal_error", "stock sum missing"))?;
    let untracked: i64 = row.try_get("", "untracked").map_err(db_err)?;
    let available: i64 = row.try_get("", "available").map_err(db_err)?;
    Ok(untracked == 0 && available < i64::from(quantity))
}

fn money_bind(dialect: Dialect, amount: Decimal) -> Result<sea_orm::Value, WorkflowError> {
    match dialect {
        Dialect::Postgres => Ok(amount.to_string().into()),
        Dialect::Sqlite => {
            let stored = DbDecimal::<4>::new(amount)
                .and_then(|d| d.sqlite_integer())
                .map_err(|e| WorkflowError::new("validation_error", e))?;
            Ok(stored.into())
        }
    }
}

fn sum_money(left: &str, right: &str) -> String {
    let left = Decimal::from_str(left).unwrap_or(Decimal::ZERO);
    let right = Decimal::from_str(right).unwrap_or(Decimal::ZERO);
    (left + right).normalize().to_string()
}

fn money_text(
    dialect: Dialect,
    row: &sea_orm::QueryResult,
    col: &str,
) -> Result<String, WorkflowError> {
    match dialect {
        Dialect::Postgres => {
            let raw = row
                .try_get::<String>("", col)
                .or_else(|_| {
                    row.try_get::<Decimal>("", col)
                        .map(|d| d.normalize().to_string())
                })
                .map_err(db_err)?;
            Ok(trim_amount(&raw))
        }
        Dialect::Sqlite => {
            let stored: i64 = row.try_get("", col).map_err(db_err)?;
            Ok(trim_amount(
                &DbDecimal::<4>::from_sqlite_integer(stored)
                    .0
                    .normalize()
                    .to_string(),
            ))
        }
    }
}

fn trim_amount(raw: &str) -> String {
    let parsed = Decimal::from_str(raw).unwrap_or(Decimal::ZERO);
    let mut text = parsed.normalize().to_string();
    if !text.contains('.') {
        text.push_str(".00");
    }
    text
}

#[async_trait::async_trait]
impl CartPort for Checkout {
    async fn release_gift_card(&self, tx: &mut Tx, cart: Uuid, gift_card: Uuid) -> Result<(), WorkflowError> {
        stored_value::take_gift_card(tx, &*self.fulfillment, &*self.pricing, &*self.payment, cart, Some(gift_card)).await
    }

    async fn lose_stored_value(&self, tx: &mut Tx, cart: Uuid) -> Result<(), WorkflowError> {
        stored_value::lose(tx, cart).await
    }

    async fn detach_customer(&self, tx: &mut Tx, customer: Uuid) -> Result<(), WorkflowError> {
        let lock = if tx.dialect() == Dialect::Postgres { " FOR UPDATE" } else { "" };
        let sql = format!("SELECT id FROM carts WHERE store_id = $1 AND customer_id = $2 ORDER BY id{lock}");
        let rows = tx.conn().query_all_raw(sql::query(tx, &sql, vec![customer.into()])).await.map_err(db_err)?;
        for row in &rows {
            let cart = parse_uuid(tx.dialect(), row, "id").map_err(parse_err)?;
            let (draft, claimed) = checkout_state(tx, cart).await?;
            if let Some(order) = draft {
                lock_order(tx, order).await?;
                if order_status(tx, order).await? != "draft" || draft_is_live(tx, cart, order).await? {
                    return Err(has_orders());
                }
                rollback_draft(tx, &*self.fulfillment, &*self.pricing, &*self.payment, cart, order).await?;
                if checkout_state(tx, cart).await?.0.is_some() {
                    return Err(has_orders());
                }
            } else if claimed {
                if claim_is_fresh(tx, cart).await? {
                    return Err(has_orders());
                }
                clear_claim(tx, cart).await?;
            }
            stored_value::release(tx, &*self.pricing, &*self.payment, cart).await?;
        }
        let sql = "UPDATE carts SET customer_id = NULL, updated_at = now() WHERE store_id = $1 AND customer_id = $2";
        tx.conn().execute_raw(sql::query(tx, sql, vec![customer.into()])).await.map_err(db_err)?;
        Ok(())
    }

    async fn has_customer_carts(&self, tx: &Tx, customer: Uuid) -> Result<bool, WorkflowError> {
        exists(tx, sql::query(tx, "SELECT id FROM carts WHERE store_id = $1 AND customer_id = $2 LIMIT 1", vec![customer.into()])).await
    }

    async fn live_checkouts(&self, tx: &Tx, customers: &[Uuid]) -> Result<std::collections::HashSet<Uuid>, WorkflowError> {
        let mut live = std::collections::HashSet::new();
        if customers.is_empty() {
            return Ok(live);
        }
        let ids: Vec<String> = (0..customers.len()).map(|i| format!("${}", i + 2)).collect();
        let sql = format!(
            "SELECT c.id, c.customer_id FROM carts c WHERE c.store_id = $1 AND c.customer_id IN ({}) AND c.completed_at IS NULL \
             AND (c.completing_at IS NOT NULL OR EXISTS (SELECT 1 FROM orders o WHERE o.store_id = c.store_id AND o.cart_id = c.id))",
            ids.join(", ")
        );
        let rows = tx.conn().query_all_raw(sql::query(tx, &sql, customers.iter().map(|c| (*c).into()).collect())).await.map_err(db_err)?;
        for row in &rows {
            let cart = parse_uuid(tx.dialect(), row, "id").map_err(parse_err)?;
            let busy = match checkout_state(tx, cart).await? {
                (Some(order), _) => match order_status(tx, order).await {
                    // A draft discarded since it was found no longer holds the cart.
                    Err(err) if err.code == "not_found" => claim_is_fresh(tx, cart).await?,
                    status => status? != "draft" || draft_is_live(tx, cart, order).await?,
                },
                (None, true) => claim_is_fresh(tx, cart).await?,
                (None, false) => false,
            };
            if busy {
                live.insert(parse_uuid(tx.dialect(), row, "customer_id").map_err(parse_err)?);
            }
        }
        Ok(live)
    }

    async fn cart(&self, tx: &Tx, id: Uuid) -> Result<PurchaseView, WorkflowError> {
        // Internal view for other domains; it carries no requirements.
        let cart = load_access(tx, id)
            .await?
            .ok_or_else(|| WorkflowError::new("not_found", "cart was not found"))?;
        Ok(PurchaseView {
            id,
            currency: cart.currency,
            email: cart.email,
            company_id: cart.company_id,
            lines: Vec::new(),
        })
    }

    async fn lock(&self, tx: &mut Tx, id: Uuid) -> Result<PurchaseView, WorkflowError> {
        lock_cart(tx, id).await?;
        self.cart(tx, id).await
    }

    async fn lock_for_edit(&self, tx: &mut Tx, id: Uuid) -> Result<PurchaseView, WorkflowError> {
        guard_edit(tx, &*self.fulfillment, &*self.pricing, &*self.payment, id).await?;
        self.cart(tx, id).await
    }

    async fn requirements(
        &self,
        tx: &Tx,
        ports: &Ports,
        purchase: &PurchaseView,
        completing: bool,
    ) -> Result<Vec<Requirement>, WorkflowError> {
        let body = load_body(tx, ports, purchase.id, completing).await?;
        Ok(body
            .requirements
            .into_iter()
            .map(|row| Requirement { code: row.code })
            .collect())
    }

    async fn complete_after_payment(
        &self,
        db: &Db,
        ports: &Ports,
        ctx: &TenantContext,
        id: Uuid,
    ) -> Result<(), WorkflowError> {
        complete_as(db, ports, ctx, id, None, Expected::default(), None).await.map(|_| ())
    }

    async fn complete_with_payment(
        &self,
        db: &Db,
        ports: &Ports,
        ctx: &TenantContext,
        id: Uuid,
        payment: Uuid,
    ) -> Result<(), WorkflowError> {
        complete_as(db, ports, ctx, id, None, Expected::default(), Some(payment)).await.map(|_| ())
    }

    async fn settle_totals(&self, db: &Db, ports: &Ports, ctx: &TenantContext, id: Uuid) -> Result<(), WorkflowError> {
        let tx = db.begin_read(ctx).await.map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        let owed = totals::is_stale(&tx, id).await?;
        tx.commit().await.map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        if owed {
            refresh_delivery(db, ports, ctx, id).await?;
        }
        Ok(())
    }

    async fn checkout_blockers(&self, tx: &Tx, ports: &Ports, id: Uuid) -> Result<Vec<Requirement>, WorkflowError> {
        let body = load_body(tx, ports, id, true).await?;
        // A paid cart keeps the delivery it was priced with when its quote went stale.
        let requoted = body.requirements.iter().any(|r| r.code == "delivery_unavailable")
            && ports.fulfillment.is_stale(tx, id).await?
            && delivery::editable(tx, ports, id).await?;
        let kept = body.requirements.iter().any(|r| delivery::drifted(&r.code))
            && ports.fulfillment.keeps_quote(tx, id).await?;
        let mut out: Vec<Requirement> = body
            .requirements
            .into_iter()
            .filter(|r| r.code != "payment_required" && !(requoted && r.code == "delivery_unavailable"))
            .filter(|r| !(kept && (delivery::drifted(&r.code) || r.code == "delivery_method_required")))
            .map(|r| Requirement { code: r.code })
            .collect();
        if requoted && body.delivery_method_id.is_none() {
            out.push(Requirement { code: "delivery_method_required".into() });
        }
        // A cart holding a payment cannot be recalculated.
        if body.totals_stale && body.completed_at.is_none() && !delivery::editable(tx, ports, id).await? {
            out.push(Requirement { code: "totals_stale".into() });
        }
        Ok(out)
    }
}

#[derive(Clone, Debug)]
pub struct CompletedOrder {
    pub order_id: Uuid,
    pub number: String,
    pub status: String,
    pub total: String,
    pub currency: String,
}

/// Replay, preflight, prepare, pay outside a transaction, then finalize.
pub async fn complete(
    db: &Db,
    ports: &Ports,
    ctx: &TenantContext,
    cart_id: Uuid,
    token: Option<&str>,
    customer_id: Option<Uuid>,
    expected_total: Option<&str>,
) -> Result<CompletedOrder, WorkflowError> {
    complete_expecting(db, ports, ctx, cart_id, token, customer_id, Expected { total: expected_total, amount_due: None }).await
}

/// What the shopper saw before completing.
#[derive(Clone, Copy, Default)]
pub struct Expected<'a> {
    pub total: Option<&'a str>,
    pub amount_due: Option<&'a str>,
}

/// Like `complete`, also refusing when the amount due after stored value differs.
pub async fn complete_expecting(
    db: &Db,
    ports: &Ports,
    ctx: &TenantContext,
    cart_id: Uuid,
    token: Option<&str>,
    customer_id: Option<Uuid>,
    expected: Expected<'_>,
) -> Result<CompletedOrder, WorkflowError> {
    complete_as(db, ports, ctx, cart_id, Some((token, customer_id)), expected, None).await
}

/// Require that `payment` still holds money for this cart or its order.
async fn holds_payment(tx: &Tx, cart_id: Uuid, payment: Uuid) -> Result<(), WorkflowError> {
    let held = sql::query(
        tx,
        "SELECT p.id FROM payments p WHERE p.store_id = $1 AND p.id = $3 AND p.status IN ('pending', 'completed') \
         AND p.unapplied_at IS NULL AND (p.cart_id = $2 OR p.order_id IN \
         (SELECT o.id FROM orders o WHERE o.store_id = $1 AND o.cart_id = $2))",
        vec![cart_id.into(), payment.into()],
    );
    if exists(tx, held).await? {
        Ok(())
    } else {
        Err(WorkflowError::new("payment_superseded", "the payment no longer pays this cart"))
    }
}

/// The shopper's cart token and customer. `None` is a trusted caller such as a payment webhook.
type Shopper<'a> = Option<(Option<&'a str>, Option<Uuid>)>;

async fn authorize_shopper(tx: &Tx, cart_id: Uuid, shopper: Shopper<'_>) -> Result<(), WorkflowError> {
    match shopper {
        Some((token, customer_id)) => authorize(tx, cart_id, token, customer_id).await,
        None => load_access(tx, cart_id)
            .await?
            .map(|_| ())
            .ok_or_else(|| WorkflowError::new("not_found", "cart was not found")),
    }
}

async fn complete_as(
    db: &Db,
    ports: &Ports,
    ctx: &TenantContext,
    cart_id: Uuid,
    shopper: Shopper<'_>,
    expected: Expected<'_>,
    payment: Option<Uuid>,
) -> Result<CompletedOrder, WorkflowError> {
    let changed = || WorkflowError::new("cart_changed", "cart delivery keeps changing");
    let internal = |e: ecom_db::DbError| WorkflowError::new("internal_error", e.to_string());
    let tx = db.begin(ctx).await.map_err(internal)?;
    authorize_shopper(&tx, cart_id, shopper).await?;
    // Read before the refresh, so a sibling's decline during it is still noticed.
    let seen = cart_payment(&tx, cart_id).await?;
    let open = exists(
        &tx,
        sql::query(
            &tx,
            "SELECT id FROM carts WHERE store_id = $1 AND id = $2 AND completed_at IS NULL",
            vec![cart_id.into()],
        ),
    )
    .await?;
    tx.commit().await.map_err(internal)?;
    // A session payment pays the total its session was opened with.
    if open {
        settle_company(db, ports, ctx, cart_id).await?;
    }
    if open && payment.is_none() && let Err(err) = refresh_totals(db, ports, ctx, cart_id).await {
        let tx = db.begin(ctx).await.map_err(internal)?;
        let settled = !matches!(replay_complete(&tx, ports, cart_id).await, Ok(Replay::None));
        tx.commit().await.map_err(internal)?;
        // An overlapping complete that settled this cart is replayed below.
        if !settled {
            return Err(if err.code == "concurrent_update" {
                changed()
            } else {
                err
            });
        }
    }
    let mut seen = Some(seen);
    for _ in 0..4 {
        let attempt = complete_once(db, ports, ctx, cart_id, shopper, expected, payment, seen.take()).await;
        match attempt {
            Err(err) if err.code == delivery::STALE => {
                match refresh_delivery(db, ports, ctx, cart_id).await {
                    Err(err) if err.code == "concurrent_update" => return Err(changed()),
                    other => other?,
                }
            }
            other => return other,
        }
    }
    Err(changed())
}

async fn complete_once(
    db: &Db,
    ports: &Ports,
    ctx: &TenantContext,
    cart_id: Uuid,
    shopper: Shopper<'_>,
    expected: Expected<'_>,
    payment: Option<Uuid>,
    seen: Option<Option<PaymentAttempt>>,
) -> Result<CompletedOrder, WorkflowError> {
    let tx = db
        .begin(ctx)
        .await
        .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
    if let Err(err) = authorize_shopper(&tx, cart_id, shopper).await {
        let _ = tx.rollback().await;
        return Err(err);
    }
    let seen = match seen {
        Some(seen) => seen,
        None => cart_payment(&tx, cart_id).await?,
    };
    let mut tx = tx;
    if let Some(payment) = payment {
        // Decide under the cart lock whether this payment still pays the cart.
        lock_cart(&mut tx, cart_id).await?;
        holds_payment(&tx, cart_id, payment).await?;
    }
    match replay_complete(&tx, ports, cart_id).await {
        Ok(Replay::Placed(placed)) => {
            tx.commit()
                .await
                .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
            return Ok(placed);
        }
        Ok(Replay::Resume(order_id)) => {
            tx.commit()
                .await
                .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
            return finish_order(db, ports, ctx, cart_id, order_id).await;
        }
        Ok(Replay::None) => {}
        Err(err) => {
            let _ = tx.rollback().await;
            return Err(err);
        }
    }
    if stored_value::lost(&tx, cart_id).await? {
        lock_cart(&mut tx, cart_id).await?;
        authorize_shopper(&tx, cart_id, shopper).await?;
        if let Some(payment) = payment {
            holds_payment(&tx, cart_id, payment).await?;
        }
        if matches!(replay_complete(&tx, ports, cart_id).await?, Replay::None) && ports.order.for_cart(&tx, cart_id).await?.is_none() {
            if let Err(err) = stored_value::require_owner(&tx, ports, cart_id, shopper.and_then(|(_, c)| c)).await {
                if payment.is_some() && err.code == "authentication_required" {
                    return Err(refuse_draft(db, ports, ctx, tx, cart_id, err, shopper.is_some()).await);
                }
                return Err(err);
            }
            if stored_value::report_loss(&tx, cart_id, shopper.is_some()).await? {
                ports.payment.release_refused(&mut tx, cart_id).await?;
                tx.commit().await.map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
                return Err(stored_value::insufficient());
            }
        }
    }
    let body = match delivery::quoted_body(&tx, ports, cart_id).await {
        Ok(body) => body,
        Err(err) => {
            let _ = tx.rollback().await;
            return Err(err);
        }
    };
    if let Some(expected) = expected.total {
        if trim_amount(expected) != body.total {
            let _ = tx.rollback().await;
            return Err(WorkflowError::new("cart_changed", "cart total changed"));
        }
    }
    let mut requirements = body.requirements;
    if requirements.iter().any(|row| row.code == "not_orderable") {
        // Once a payment has started, the draft keeps its orderability decision.
        if let Some(draft) = ports.order.for_cart(&tx, cart_id).await? {
            if payment_started(&tx, draft.order_id).await? {
                requirements.retain(|row| row.code != "not_orderable");
            }
        }
    }
    if !requirements.is_empty() {
        // An overlapping complete may have finished this cart since the first replay check.
        match replay_complete(&tx, ports, cart_id).await {
            Ok(Replay::None) => {}
            Ok(Replay::Placed(placed)) => {
                let _ = tx.rollback().await;
                return Ok(placed);
            }
            Ok(Replay::Resume(order_id)) => {
                let _ = tx.rollback().await;
                return finish_order(db, ports, ctx, cart_id, order_id).await;
            }
            Err(err) => {
                let _ = tx.rollback().await;
                return Err(err);
            }
        }
        let _ = tx.rollback().await;
        return Err(WorkflowError::new(
            "checkout_incomplete",
            "checkout requirements are unmet",
        ));
    }
    tx.commit()
        .await
        .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;

    let mut tx = db
        .begin(ctx)
        .await
        .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
    lock_cart(&mut tx, cart_id).await?;
    authorize_shopper(&tx, cart_id, shopper).await?;
    if let Some(payment) = payment {
        holds_payment(&tx, cart_id, payment).await?;
    }
    match replay_complete(&tx, ports, cart_id).await? {
        Replay::Placed(placed) => {
            tx.commit()
                .await
                .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
            return Ok(placed);
        }
        Replay::Resume(order_id) => {
            tx.commit()
                .await
                .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
            return finish_order(db, ports, ctx, cart_id, order_id).await;
        }
        Replay::None => {}
    }
    let mut live = None;
    if let Some(existing) = ports.order.for_cart(&tx, cart_id).await? {
        if draft_is_live(&tx, cart_id, existing.order_id).await? {
            live = Some(existing);
        } else {
            rollback_draft(&mut tx, &*ports.fulfillment, &*ports.pricing, &*ports.payment, cart_id, existing.order_id).await?;
        }
    }
    let fresh = live.is_none();
    let draft = match live {
        Some(existing) => {
            // Resuming a draft whose payment never started would take that payment now.
            if tx.dialect() == Dialect::Postgres {
                tx.conn()
                    .query_all_raw(stmt(
                        &tx,
                        "SELECT id FROM payments WHERE store_id = $1::uuid AND order_id = $2::uuid FOR UPDATE",
                        "",
                        existing.order_id,
                    ))
                    .await
                    .map_err(db_err)?;
            }
            stored_value::require_owner(&tx, ports, cart_id, shopper.and_then(|(_, c)| c)).await?;
            stored_value::expect_due(&tx, cart_id, expected.amount_due).await?;
            if !payment_started(&tx, existing.order_id).await? {
                let locked = load_body(&tx, ports, cart_id, true).await?;
                if locked.requirements.iter().any(|row| row.code == "not_orderable") {
                    let _ = tx.rollback().await;
                    return Err(WorkflowError::new(
                        "checkout_incomplete",
                        "checkout requirements are unmet",
                    ));
                }
            }
            existing
        }
        None => {
            // An overlapping complete may have already failed this payment since preflight.
            if let Some(seen) = &seen {
                let now = cart_payment(&tx, cart_id).await?;
                if now.is_some_and(|now| now.failed_since(seen)) {
                    let _ = tx.rollback().await;
                    return Err(WorkflowError::new("payment_failed", "payment failed"));
                }
            }
            if let Err(err) = stored_value::require_owner(&tx, ports, cart_id, shopper.and_then(|(_, c)| c)).await {
                if payment.is_some() && err.code == "authentication_required" {
                    return Err(refuse_draft(db, ports, ctx, tx, cart_id, err, shopper.is_some()).await);
                }
                return Err(err);
            }
            if stored_value::report_loss(&tx, cart_id, shopper.is_some()).await? {
                ports.payment.release_refused(&mut tx, cart_id).await?;
                tx.commit().await.map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
                let _ = refresh_delivery(db, ports, ctx, cart_id).await;
                return Err(stored_value::insufficient());
            }
            // Edits may have landed between preflight and this lock.
            let locked = delivery::quoted_body(&tx, ports, cart_id).await?;
            if locked.total != body.total {
                let _ = tx.rollback().await;
                return Err(WorkflowError::new("cart_changed", "cart total changed"));
            }
            stored_value::expect_due(&tx, cart_id, expected.amount_due).await?;
            if !locked.requirements.is_empty() {
                let _ = tx.rollback().await;
                return Err(WorkflowError::new(
                    "checkout_incomplete",
                    "checkout requirements are unmet",
                ));
            }
            if locked.totals_stale {
                let err = WorkflowError::new("cart_changed", "cart totals are owed");
                return Err(refuse_draft(db, ports, ctx, tx, cart_id, err, shopper.is_some()).await);
            }
            let view = ports.cart.cart(&tx, cart_id).await?;
            mark_completing(&mut tx, cart_id).await?;
            let draft = ports.order.create_from_cart(&mut tx, &view).await?;
            ports.fulfillment.transfer_owner(&mut tx, cart_id, draft.order_id).await?;
            draft
        }
    };
    if let Err(err) = ports.payment.sync_owner(&mut tx, draft.order_id).await {
        if fresh && matches!(err.code, "cart_changed" | "payment_failed" | "checkout_incomplete") {
            return Err(refuse_draft(db, ports, ctx, tx, cart_id, err, shopper.is_some()).await);
        }
        return Err(err);
    }
    if fresh && let Err(err) = totals::copy_to_draft(&mut tx, ports, cart_id, draft.order_id).await {
        if matches!(err.code, "promotion_limit_reached" | "coupon_code_unavailable" | "validation_error" | "insufficient_store_credit") {
            return Err(refuse_draft(db, ports, ctx, tx, cart_id, err, shopper.is_some()).await);
        }
        let _ = tx.rollback().await;
        return Err(err);
    }
    tx.commit()
        .await
        .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;

    // Payments owns the claim and outcome transactions and holds none during the provider call.
    let mut backoff = Duration::from_millis(50);
    let outcome = loop {
        let outcome = match ports.payment.process(ctx, draft.order_id).await {
            Ok(outcome) => outcome,
            Err(err) if err.code == "payment_failed" || err.code == "insufficient_store_credit" => {
                abandon_draft(db, ports, ctx, cart_id, draft.order_id).await?;
                if err.code == "insufficient_store_credit" {
                    refit_refused(db, ports, ctx, cart_id, shopper.is_some()).await?;
                }
                return Err(err);
            }
            Err(err) if err.code == "no_payment_found" => {
                // Another complete of this draft saw the payment fail and discarded it.
                if abandon_draft(db, ports, ctx, cart_id, draft.order_id).await? {
                    return Err(err);
                }
                return Err(WorkflowError::new("payment_failed", "payment failed"));
            }
            Err(err) => return Err(err),
        };
        if outcome.status != "processing" || outcome.outcome_unknown {
            break outcome;
        }
        // Another complete holds this claim. Wait with no transaction or pooled connection,
        // until it settles or payments turns an abandoned claim into an unknown outcome.
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(1));
    };
    if outcome.outcome_unknown {
        return Err(WorkflowError::new(
            "provider_outcome_unknown",
            "payment outcome is unknown",
        ));
    }
    let free = outcome.status == "not_required" && Decimal::from_str(&body.total).is_ok_and(|t| t.is_zero());
    if !free && outcome.status != "pending" && outcome.status != "completed" && outcome.status != "covered" {
        abandon_draft(db, ports, ctx, cart_id, draft.order_id).await?;
        return Err(WorkflowError::new("payment_failed", "payment failed"));
    }

    finish_order(db, ports, ctx, cart_id, draft.order_id).await
}

/// Abandon a draft the cart can never become. A session payment on the cart goes back to the shopper.
async fn refuse_draft(
    db: &Db,
    ports: &Ports,
    ctx: &TenantContext,
    tx: Tx,
    cart_id: Uuid,
    err: WorkflowError,
    seen_by_shopper: bool,
) -> WorkflowError {
    let internal = |e: ecom_db::DbError| WorkflowError::new("internal_error", e.to_string());
    let held = cart_payment(&tx, cart_id).await;
    let _ = tx.rollback().await;
    let release = async {
        let mut tx = db.begin(ctx).await.map_err(internal)?;
        lock_cart(&mut tx, cart_id).await?;
        let now = cart_payment(&tx, cart_id).await?;
        let same = held?.zip(now).is_some_and(|(a, b)| a.id == b.id);
        if same && ports.order.for_cart(&tx, cart_id).await?.is_none() {
            ports.payment.release_refused(&mut tx, cart_id).await?;
        }
        if matches!(err.code, "promotion_limit_reached" | "coupon_code_unavailable" | "insufficient_store_credit")
            && delivery::editable(&tx, ports, cart_id).await?
        {
            // Show the shopper the total without the lost discount.
            totals::mark_stale(&tx, cart_id).await?;
        }
        tx.commit().await.map_err(internal)
    };
    if let Err(failed) = release.await {
        return failed;
    }
    if err.code == "insufficient_store_credit" {
        return match refit_refused(db, ports, ctx, cart_id, seen_by_shopper).await {
            Ok(()) => err,
            Err(failed) => failed,
        };
    }
    // The next read of the cart retries a recalculation that fails here.
    let _ = refresh_delivery(db, ports, ctx, cart_id).await;
    err
}

/// Save the refitted stored value of a cart this completion refused, so the next attempt proceeds.
async fn refit_refused(db: &Db, ports: &Ports, ctx: &TenantContext, cart_id: Uuid, seen_by_shopper: bool) -> Result<(), WorkflowError> {
    let internal = |e: ecom_db::DbError| WorkflowError::new("internal_error", e.to_string());
    if !seen_by_shopper {
        // A background refusal leaves the loss for the shopper's next attempt.
        let mut tx = db.begin(ctx).await.map_err(internal)?;
        lock_cart(&mut tx, cart_id).await?;
        stored_value::lose(&tx, cart_id).await?;
        tx.commit().await.map_err(internal)?;
        let _ = refresh_totals(db, ports, ctx, cart_id).await;
        return Ok(());
    }
    if refresh_totals(db, ports, ctx, cart_id).await.is_err() {
        // The next attempt refits the cart and reports the loss.
        return Ok(());
    }
    let mut tx = db.begin(ctx).await.map_err(internal)?;
    lock_cart(&mut tx, cart_id).await?;
    if !totals::is_stale(&tx, cart_id).await? && ports.order.for_cart(&tx, cart_id).await?.is_none() {
        stored_value::acknowledge(&tx, cart_id).await?;
    }
    tx.commit().await.map_err(internal)
}

/// Roll back a failed draft. Returns whether the draft still existed.
async fn abandon_draft(
    db: &Db,
    ports: &Ports,
    ctx: &TenantContext,
    cart_id: Uuid,
    order_id: Uuid,
) -> Result<bool, WorkflowError> {
    let mut tx = db
        .begin(ctx)
        .await
        .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
    lock_cart(&mut tx, cart_id).await?;
    let found = exists(
        &tx,
        stmt(
            &tx,
            "SELECT id FROM orders WHERE store_id = $1::uuid AND id = $2::uuid",
            "SELECT id FROM orders WHERE store_id = ? AND id = ?",
            order_id,
        ),
    )
    .await?;
    rollback_draft(&mut tx, &*ports.fulfillment, &*ports.pricing, &*ports.payment, cart_id, order_id).await?;
    tx.commit()
        .await
        .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
    Ok(found)
}

enum Replay {
    None,
    Placed(CompletedOrder),
    Resume(Uuid),
}

async fn finish_order(
    db: &Db,
    ports: &Ports,
    ctx: &TenantContext,
    cart_id: Uuid,
    order_id: Uuid,
) -> Result<CompletedOrder, WorkflowError> {
    let mut tx = db
        .begin(ctx)
        .await
        .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
    lock_cart(&mut tx, cart_id).await?;
    lock_order(&mut tx, order_id).await?;
    let status = order_status(&tx, order_id).await?;
    if status == "placed" || status == "canceled" {
        let placed = load_placed(&tx, order_id).await?;
        tx.commit()
            .await
            .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        return Ok(placed);
    }
    if stored_value::uncovered(&tx, order_id).await? {
        return Err(WorkflowError::new("payment_failed", "payment does not cover the order total"));
    }
    if let Err(err) = totals::consume(&mut tx, ports, order_id).await {
        let _ = tx.rollback().await;
        if matches!(err.code, "promotion_limit_reached" | "coupon_code_unavailable") {
            release_unfillable_draft(db, ports, ctx, cart_id, order_id).await?;
        }
        return Err(err);
    }
    let items = ports.fulfillment.stock_lines(&tx, order_id).await?;
    if let Err(err) = ports.inventory.allocate(&mut tx, order_id, &items).await {
        let _ = tx.rollback().await;
        if err.code == "insufficient_stock" {
            release_unfillable_draft(db, ports, ctx, cart_id, order_id).await?;
        }
        return Err(err);
    }
    ports.fulfillment.finalize(&mut tx, order_id).await?;
    ports.order.complete(&mut tx, order_id).await?;
    ports.order.refresh_status(&mut tx, ports, order_id).await?;
    finalize_cart(&mut tx, cart_id).await?;
    let placed = load_placed(&tx, order_id).await?;
    tx.commit()
        .await
        .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
    Ok(placed)
}

/// Discard a draft that ran out of stock and return the session payment that paid for it.
async fn release_unfillable_draft(
    db: &Db,
    ports: &Ports,
    ctx: &TenantContext,
    cart_id: Uuid,
    order_id: Uuid,
) -> Result<(), WorkflowError> {
    let mut tx = db
        .begin(ctx)
        .await
        .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
    lock_cart(&mut tx, cart_id).await?;
    match lock_order(&mut tx, order_id).await {
        Err(err) if err.code == "not_found" => return Ok(()),
        locked => locked?,
    }
    match order_status(&tx, order_id).await {
        Ok(status) if status == "draft" => {}
        Ok(_) => return Ok(()),
        Err(err) if err.code == "not_found" => return Ok(()),
        Err(err) => return Err(err),
    }
    if ports.payment.unapply_session_payment(&mut tx, order_id).await? || stored_value::only_credit(&tx, order_id).await? {
        rollback_draft(&mut tx, &*ports.fulfillment, &*ports.pricing, &*ports.payment, cart_id, order_id).await?;
    }
    tx.commit()
        .await
        .map_err(|e| WorkflowError::new("internal_error", e.to_string()))
}

async fn replay_complete(tx: &Tx, ports: &Ports, cart_id: Uuid) -> Result<Replay, WorkflowError> {
    let Some(found) = ports.order.for_cart(tx, cart_id).await? else {
        return Ok(Replay::None);
    };
    let status = match order_status(tx, found.order_id).await {
        // An unlocked read can lose the draft to another request; the locked path decides.
        Err(err) if err.code == "not_found" => return Ok(Replay::None),
        status => status?,
    };
    if status == "placed" || status == "canceled" {
        return Ok(Replay::Placed(load_placed(tx, found.order_id).await?));
    }
    if payment_unknown(tx, found.order_id).await? {
        return Err(WorkflowError::new(
            "provider_outcome_unknown",
            "payment outcome is unknown",
        ));
    }
    if status == "draft" && payment_succeeded(tx, found.order_id).await? {
        return Ok(Replay::Resume(found.order_id));
    }
    Ok(Replay::None)
}

struct PaymentAttempt {
    id: Uuid,
    attempt: i32,
    failed: bool,
}

impl PaymentAttempt {
    fn failed_since(&self, seen: &PaymentAttempt) -> bool {
        self.id == seen.id && self.failed && (self.attempt > seen.attempt || !seen.failed)
    }
}

/// The cart's current payment and its latest attempt, whether on the cart or its draft.
async fn cart_payment(tx: &Tx, cart_id: Uuid) -> Result<Option<PaymentAttempt>, WorkflowError> {
    let dialect = tx.dialect();
    let store = uuid_val(dialect, tx.store_id());
    let cart = uuid_val(dialect, cart_id);
    let statement = match dialect {
        Dialect::Postgres => Statement::from_sql_and_values(
            backend(dialect),
            "SELECT p.id, p.attempt, p.status FROM payments p \
             WHERE p.store_id = $1::uuid AND p.status <> 'void' \
             AND (p.cart_id = $2::uuid OR p.order_id IN ( \
               SELECT o.id FROM orders o WHERE o.store_id = $1::uuid AND o.cart_id = $2::uuid \
             )) ORDER BY CASE WHEN p.store_credit_id IS NULL THEN 0 ELSE 1 END, p.created_at DESC, p.id DESC LIMIT 1",
            [store, cart],
        ),
        Dialect::Sqlite => Statement::from_sql_and_values(
            backend(dialect),
            "SELECT p.id, p.attempt, p.status FROM payments p \
             WHERE p.store_id = ? AND p.status <> 'void' \
             AND (p.cart_id = ? OR p.order_id IN ( \
               SELECT o.id FROM orders o WHERE o.store_id = ? AND o.cart_id = ? \
             )) ORDER BY CASE WHEN p.store_credit_id IS NULL THEN 0 ELSE 1 END, p.created_at DESC, p.id DESC LIMIT 1",
            [store.clone(), cart.clone(), store, cart],
        ),
    };
    let Some(row) = tx.conn().query_one_raw(statement).await.map_err(db_err)? else {
        return Ok(None);
    };
    let status: String = row.try_get("", "status").map_err(db_err)?;
    Ok(Some(PaymentAttempt {
        id: parse_uuid(dialect, &row, "id").map_err(parse_err)?,
        attempt: row.try_get("", "attempt").map_err(db_err)?,
        failed: status == "failed",
    }))
}

async fn payment_failed(tx: &Tx, order_id: Uuid) -> Result<bool, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM payments WHERE store_id = $1::uuid AND order_id = $2::uuid AND status = 'failed' LIMIT 1"
        }
        Dialect::Sqlite => {
            "SELECT id FROM payments WHERE store_id = ? AND order_id = ? AND status = 'failed' LIMIT 1"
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
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(row.is_some())
}

async fn order_status(tx: &Tx, order_id: Uuid) -> Result<String, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT status FROM orders WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        Dialect::Sqlite => "SELECT status FROM orders WHERE store_id = ? AND id = ?",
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
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("not_found", "order was not found"))?;
    row.try_get("", "status").map_err(db_err)
}

async fn lock_order(tx: &mut Tx, order_id: Uuid) -> Result<(), WorkflowError> {
    // SQLite lock_cart is a plain SELECT, so finalize takes a write on the order row.
    if tx.dialect() == Dialect::Sqlite {
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend(tx.dialect()),
                "UPDATE orders SET updated_at = updated_at WHERE store_id = ? AND id = ?",
                [
                    uuid_val(tx.dialect(), tx.store_id()),
                    uuid_val(tx.dialect(), order_id),
                ],
            ))
            .await
            .map_err(db_err)?;
        return Ok(());
    }
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            "SELECT id FROM orders WHERE store_id = $1::uuid AND id = $2::uuid FOR UPDATE",
            [
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), order_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    if row.is_none() {
        return Err(WorkflowError::new("not_found", "order was not found"));
    }
    Ok(())
}

/// Whether the draft's taken payments cover it.
async fn payment_succeeded(tx: &Tx, order_id: Uuid) -> Result<bool, WorkflowError> {
    stored_value::covered(tx, order_id).await
}

/// Whether a payment other than store credit holds money on the draft.
async fn money_held(tx: &Tx, order_id: Uuid) -> Result<bool, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM payments WHERE store_id = $1::uuid AND order_id = $2::uuid AND status IN ('pending', 'completed') AND store_credit_id IS NULL LIMIT 1"
        }
        Dialect::Sqlite => {
            "SELECT id FROM payments WHERE store_id = ? AND order_id = ? AND status IN ('pending', 'completed') AND store_credit_id IS NULL LIMIT 1"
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
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(row.is_some())
}

async fn payment_unknown(tx: &Tx, order_id: Uuid) -> Result<bool, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM payments WHERE store_id = $1::uuid AND order_id = $2::uuid AND status = 'processing' AND outcome_unknown LIMIT 1"
        }
        Dialect::Sqlite => {
            "SELECT id FROM payments WHERE store_id = ? AND order_id = ? AND status = 'processing' AND outcome_unknown = 1 LIMIT 1"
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
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(row.is_some())
}

async fn mark_completing(tx: &mut Tx, cart_id: Uuid) -> Result<(), WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "UPDATE carts SET completing_at = now(), updated_at = now() WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        Dialect::Sqlite => {
            "UPDATE carts SET completing_at = datetime('now'), updated_at = datetime('now') WHERE store_id = ? AND id = ?"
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

async fn finalize_cart(tx: &mut Tx, cart_id: Uuid) -> Result<(), WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "UPDATE carts SET completed_at = now(), completing_at = NULL, updated_at = now() \
             WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        Dialect::Sqlite => {
            "UPDATE carts SET completed_at = datetime('now'), completing_at = NULL, updated_at = datetime('now') \
             WHERE store_id = ? AND id = ?"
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

async fn load_placed(tx: &Tx, order_id: Uuid) -> Result<CompletedOrder, WorkflowError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT number, status, total, currency FROM orders WHERE store_id = $1::uuid AND id = $2::uuid"
        }
        Dialect::Sqlite => {
            "SELECT number, status, total, currency FROM orders WHERE store_id = ? AND id = ?"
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
            ],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("not_found", "order was not found"))?;
    Ok(CompletedOrder {
        order_id,
        number: row.try_get("", "number").map_err(db_err)?,
        status: row.try_get("", "status").map_err(db_err)?,
        total: money_text(tx.dialect(), &row, "total")?,
        currency: row.try_get("", "currency").map_err(db_err)?,
    })
}
