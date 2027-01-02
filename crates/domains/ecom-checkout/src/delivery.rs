//! Delivery quotes applied to carts through the fulfillment port.

use std::str::FromStr;

use ecom_db::Dialect;
use ecom_kernel::ports::Ports;
use ecom_kernel::ports::dto::{FulfillmentView, WorkflowError};
use ecom_kernel::{Db, TenantContext, Tx};
use rust_decimal::Decimal;
use sea_orm::{ConnectionTrait, Statement};
use uuid::Uuid;

use crate::sql::{backend, opt_uuid, query, uuid_val};
use crate::{
    CartBody, RequirementView, claim_is_fresh, db_err, guard_edit, load_body, lock_cart,
    money_bind, money_text, parse_err, req,
};

fn internal(err: ecom_db::DbError) -> WorkflowError {
    WorkflowError::new("internal_error", err.to_string())
}

/// Whether the cart is open and no completion holds it.
pub(crate) async fn editable(tx: &Tx, ports: &Ports, cart_id: Uuid) -> Result<bool, WorkflowError> {
    let busy = query(
        tx,
        "SELECT id FROM carts WHERE store_id = $1 AND id = $2 AND (completed_at IS NOT NULL \
         OR EXISTS (SELECT 1 FROM payments p WHERE p.store_id = $1 AND p.cart_id = $2 \
           AND p.status IN ('processing', 'pending', 'completed')))",
        vec![cart_id.into()],
    );
    if crate::exists(tx, busy).await? {
        return Ok(false);
    }
    match ports.order.for_cart(tx, cart_id).await? {
        Some(draft) => match crate::order_status(tx, draft.order_id).await {
            Ok(status) => {
                Ok(status == "draft" && !crate::draft_is_live(tx, cart_id, draft.order_id).await?)
            }
            Err(err) if err.code == "not_found" => Ok(false),
            Err(err) => Err(err),
        },
        None => Ok(!claim_is_fresh(tx, cart_id).await?),
    }
}

/// Quotes delivery when the stored quote is out of date, then recalculates stale totals.
/// Callers hold no transaction.
pub async fn refresh_delivery(
    db: &Db,
    ports: &Ports,
    ctx: &TenantContext,
    cart_id: Uuid,
) -> Result<(), WorkflowError> {
    refresh(db, ports, ctx, cart_id, false).await
}

async fn refresh(
    db: &Db,
    ports: &Ports,
    ctx: &TenantContext,
    cart_id: Uuid,
    force: bool,
) -> Result<(), WorkflowError> {
    for _ in 0..3 {
        quote_delivery(db, ports, ctx, cart_id).await?;
        match crate::totals::recalculate_with(db, ports, ctx, cart_id, force).await {
            Err(err) if err.code == STALE => continue,
            done => return done,
        }
    }
    Err(WorkflowError::new("concurrent_update", "cart keeps changing"))
}

/// Recomputes an editable cart's totals so tax, promotion, and surcharge changes apply.
/// Completed carts and carts a completion holds are left alone. Callers hold no transaction.
pub async fn refresh_totals(
    db: &Db,
    ports: &Ports,
    ctx: &TenantContext,
    cart_id: Uuid,
) -> Result<(), WorkflowError> {
    // The stored totals stay valid meanwhile, so a payment session can still settle against them.
    refresh(db, ports, ctx, cart_id, true).await
}

async fn quote_delivery(
    db: &Db,
    ports: &Ports,
    ctx: &TenantContext,
    cart_id: Uuid,
) -> Result<(), WorkflowError> {
    for _ in 0..3 {
        let tx = db.begin_read(ctx).await.map_err(internal)?;
        let stale = editable(&tx, ports, cart_id).await?
            && ports.fulfillment.is_stale(&tx, cart_id).await?;
        let view = ports.cart.cart(&tx, cart_id).await?;
        tx.commit().await.map_err(internal)?;
        if !stale {
            return Ok(());
        }
        let plan = ports.fulfillment.quote(ctx, &view).await?;

        let mut tx = db.begin(ctx).await.map_err(internal)?;
        lock_cart(&mut tx, cart_id).await?;
        if !editable(&tx, ports, cart_id).await?
            || !ports.fulfillment.is_stale(&tx, cart_id).await?
        {
            tx.commit().await.map_err(internal)?;
            return Ok(());
        }
        // An abandoned draft was priced with the old quote.
        if let Some(draft) = ports.order.for_cart(&tx, cart_id).await? {
            crate::rollback_draft(&mut tx, &*ports.fulfillment, &*ports.pricing, &*ports.payment, cart_id, draft.order_id).await?;
            if ports.order.for_cart(&tx, cart_id).await?.is_some() {
                tx.rollback().await.map_err(internal)?;
                return Ok(());
            }
        }
        let row = tx
            .conn()
            .query_one_raw(query(
                &tx,
                "SELECT delivery_method_id, ship_address_id, preferred_stock_location_id, total_quantity FROM carts WHERE store_id = $1 AND id = $2",
                vec![cart_id.into()],
            ))
            .await
            .map_err(db_err)?
            .ok_or_else(|| WorkflowError::new("not_found", "cart was not found"))?;
        let method = opt_uuid(tx.dialect(), &row, "delivery_method_id").map_err(parse_err)?;
        let pickup = opt_uuid(tx.dialect(), &row, "preferred_stock_location_id").map_err(parse_err)?;
        let addressed = pickup.is_some()
            || opt_uuid(tx.dialect(), &row, "ship_address_id")
                .map_err(parse_err)?
                .is_some();
        let quantity: i32 = row.try_get("", "total_quantity").map_err(db_err)?;
        // A digital method left from a digital-only cart does not carry over.
        let method = method.filter(|id| {
            !plan.parcels.iter().any(|p| p.fulfillment_type == "digital" && p.rates.iter().any(|r| r.delivery_method_id == *id))
        });
        let chosen = match ports
            .fulfillment
            .plan(&mut tx, cart_id, &plan, method)
            .await
        {
            Err(err) if err.code == "stale_object" => {
                tx.rollback().await.map_err(internal)?;
                continue;
            }
            chosen => chosen?,
        };
        match chosen {
            Some(rate) => {
                set_delivery(&mut tx, cart_id, Some(rate.delivery_method_id), &rate.cost).await?
            }
            None if addressed && quantity > 0 => {
                // A pickup method waits for its location.
                let waiting = match method {
                    Some(_) if pickup.is_none() => ports
                        .fulfillment
                        .requirements(&tx, cart_id)
                        .await?
                        .iter()
                        .any(|r| r.code == "pickup_location_required"),
                    _ => false,
                };
                set_delivery(&mut tx, cart_id, method.filter(|_| waiting), "0").await?
            }
            None => set_delivery(&mut tx, cart_id, method, "0").await?,
        }
        return tx.commit().await.map_err(internal);
    }
    Err(WorkflowError::new(
        "concurrent_update",
        "cart keeps changing",
    ))
}

async fn set_delivery(
    tx: &mut Tx,
    cart_id: Uuid,
    method: Option<Uuid>,
    cost: &str,
) -> Result<(), WorkflowError> {
    let d = tx.dialect();
    let row = tx
        .conn()
        .query_one_raw(query(
            tx,
            "SELECT item_total, currency FROM carts WHERE store_id = $1 AND id = $2",
            vec![cart_id.into()],
        ))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("not_found", "cart was not found"))?;
    let parse = |raw: &str| Decimal::from_str(raw).map_err(|e| parse_err(e.to_string()));
    let delivery = parse(cost)?;
    let total = parse(&money_text(d, &row, "item_total")?)? + delivery;
    let currency: String = row.try_get("", "currency").map_err(db_err)?;
    ecom_db::dialect::bound_money_amount(total, &currency)
        .map_err(|e| WorkflowError::new("validation_error", e))?;
    let (sql, method): (&str, sea_orm::Value) = match d {
        Dialect::Postgres => (
            "UPDATE carts SET delivery_method_id = $1::uuid, delivery_total = CAST($2 AS numeric), \
             total = CAST($3 AS numeric), totals_stale = TRUE, lock_version = lock_version + 1, updated_at = now() \
             WHERE store_id = $4::uuid AND id = $5::uuid",
            method.map(|id| id.to_string()).into(),
        ),
        Dialect::Sqlite => (
            "UPDATE carts SET delivery_method_id = ?, delivery_total = ?, total = ?, totals_stale = 1, lock_version = lock_version + 1, \
             updated_at = datetime('now') WHERE store_id = ? AND id = ?",
            method.map(|id| id.as_bytes().to_vec()).into(),
        ),
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(d),
            sql,
            [
                method,
                money_bind(d, delivery)?,
                money_bind(d, total)?,
                uuid_val(d, tx.store_id()),
                uuid_val(d, cart_id),
            ],
        ))
        .await
        .map_err(db_err)?;
    Ok(())
}

async fn select_delivery_rate(
    tx: &mut Tx,
    ports: &Ports,
    cart_id: Uuid,
    fulfillment_id: Uuid,
    rate_id: Uuid,
) -> Result<CartBody, WorkflowError> {
    guard_edit(tx, &*ports.fulfillment, &*ports.pricing, &*ports.payment, cart_id).await?;
    let rate = ports
        .fulfillment
        .select_rate(tx, cart_id, fulfillment_id, rate_id)
        .await?;
    set_delivery(tx, cart_id, Some(rate.delivery_method_id), &rate.cost).await?;
    load_body(tx, ports, cart_id, true).await
}

/// Choose a cart fulfillment's rate, its pickup location, or both.
pub async fn choose_fulfillment(
    tx: &mut Tx,
    ports: &Ports,
    cart_id: Uuid,
    fulfillment_id: Uuid,
    rate_id: Option<Uuid>,
    pickup: Option<Uuid>,
) -> Result<CartBody, WorkflowError> {
    let Some(pickup) = pickup else {
        let rate = rate_id.ok_or_else(|| WorkflowError::invalid("selected_delivery_rate_id", "is required"))?;
        return select_delivery_rate(tx, ports, cart_id, fulfillment_id, rate).await;
    };
    guard_edit(tx, &*ports.fulfillment, &*ports.pricing, &*ports.payment, cart_id).await?;
    let view = ports
        .fulfillment
        .fulfillments(tx, cart_id)
        .await?
        .into_iter()
        .find(|f| f.id == fulfillment_id)
        .ok_or_else(|| WorkflowError::new("not_found", "fulfillment was not found"))?;
    if view.fulfillment_type == "digital" {
        return Err(WorkflowError::invalid("pickup_location_id", "digital delivery has no pickup location"));
    }
    let method = match rate_id {
        Some(rate) => Some(
            view.delivery_rates
                .iter()
                .find(|r| r.id == rate)
                .ok_or_else(|| WorkflowError::new("rate_not_on_fulfillment", "rate is not on this fulfillment"))?
                .delivery_method_id,
        ),
        None => None,
    };
    let patch = crate::UpdateCart {
        company_id: None,
        po_number: None,
        delivery_method_id: method,
        preferred_stock_location_id: Some(Some(pickup)),
        ..Default::default()
    };
    crate::update(tx, ports, cart_id, patch).await
}

pub(crate) async fn cart_fulfillments(
    tx: &Tx,
    ports: &Ports,
    cart_id: Uuid,
    order_id: Option<Uuid>,
) -> Result<Vec<FulfillmentView>, WorkflowError> {
    let found = ports
        .fulfillment
        .fulfillments(tx, order_id.unwrap_or(cart_id))
        .await?;
    if found.is_empty() && order_id.is_none() {
        // A draft order holds the cart's fulfillment while checkout runs.
        let draft = tx
            .conn()
            .query_one_raw(query(
                tx,
                "SELECT id FROM orders WHERE store_id = $1 AND cart_id = $2",
                vec![cart_id.into()],
            ))
            .await
            .map_err(db_err)?;
        if let Some(row) = draft {
            let id = crate::sql::parse_uuid(tx.dialect(), &row, "id").map_err(parse_err)?;
            return ports.fulfillment.fulfillments(tx, id).await;
        }
    }
    Ok(found)
}

/// Codes a staff edit of a product or method can raise on a cart that was already quoted.
pub(crate) fn drifted(code: &str) -> bool {
    matches!(code, "ship_address_required" | "pickup_location_required")
}

/// The address and delivery requirements the fulfillment port reports for the cart.
pub(crate) async fn delivery_requirements(
    tx: &Tx,
    ports: &Ports,
    cart_id: Uuid,
    method: Option<Uuid>,
) -> Result<Vec<RequirementView>, WorkflowError> {
    let found = ports.fulfillment.requirements(tx, cart_id).await?;
    // A completion in flight keeps the delivery it was priced with.
    if found.iter().any(|r| r.code == "delivery_unavailable") && !editable(tx, ports, cart_id).await? {
        return Ok(method.map_or_else(|| vec![req("delivery", "delivery_method_required")], |_| Vec::new()));
    }
    if found.iter().any(|r| drifted(&r.code))
        && !editable(tx, ports, cart_id).await?
        && ports.fulfillment.keeps_quote(tx, cart_id).await?
    {
        return Ok(Vec::new());
    }
    Ok(found
        .into_iter()
        .map(|r| req(if r.code == "ship_address_required" { "address" } else { "delivery" }, &r.code))
        .collect())
}

/// Signals `complete` to release its transaction and requote.
pub(crate) const STALE: &str = "delivery_quote_stale";

/// Whether an editable cart is waiting for a new delivery quote or totals.
pub async fn delivery_stale(tx: &Tx, ports: &Ports, cart_id: Uuid) -> Result<bool, WorkflowError> {
    Ok((crate::totals::is_stale(tx, cart_id).await? || ports.fulfillment.is_stale(tx, cart_id).await?)
        && editable(tx, ports, cart_id).await?)
}

/// Whether `body` was read stale or the cart is stale now.
pub async fn body_stale(tx: &Tx, ports: &Ports, body: &CartBody) -> Result<bool, WorkflowError> {
    if body.totals_stale {
        return editable(tx, ports, body.id).await;
    }
    delivery_stale(tx, ports, body.id).await
}

/// The cart as completion sees it, or `STALE` when its delivery quote is out of date.
pub(crate) async fn quoted_body(
    tx: &Tx,
    ports: &Ports,
    cart_id: Uuid,
) -> Result<CartBody, WorkflowError> {
    let stale = || WorkflowError::new(STALE, "delivery quote is out of date");
    if delivery_stale(tx, ports, cart_id).await? {
        return Err(stale());
    }
    let body = load_body(tx, ports, cart_id, true).await?;
    if body.totals_stale && editable(tx, ports, cart_id).await? {
        return Err(stale());
    }
    if body
        .requirements
        .iter()
        .any(|r| r.code == "delivery_unavailable")
    {
        // An edit may have landed and been requoted while this body was read.
        if delivery_stale(tx, ports, cart_id).await? {
            return Err(stale());
        }
        let body = load_body(tx, ports, cart_id, true).await?;
        if delivery_stale(tx, ports, cart_id).await? {
            return Err(stale());
        }
        return Ok(body);
    }
    Ok(body)
}
