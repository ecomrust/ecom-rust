//! Gift cards and store credit applied to carts as payments.

use std::str::FromStr;

use ecom_kernel::Tx;
use ecom_kernel::ports::dto::{PurchaseRef, StoreCreditDraw, StoredValuePurchase, WorkflowError};
use ecom_kernel::ports::{PaymentPort, Ports, PricingPort};
use rust_decimal::Decimal;
use sea_orm::ConnectionTrait;
use uuid::Uuid;

use crate::sql::{opt_uuid, query};
use crate::{CartBody, db_err, guard_edit, load_access, load_body, money_text, parse_err};

type Result<T> = std::result::Result<T, WorkflowError>;

fn decimal(tx: &Tx, row: &sea_orm::QueryResult, col: &str) -> Result<Decimal> {
    Decimal::from_str(&money_text(tx.dialect(), row, col)?).map_err(|e| parse_err(e.to_string()))
}

async fn rows(tx: &Tx, sql: &str, id: Uuid) -> Result<Vec<sea_orm::QueryResult>> {
    tx.conn().query_all_raw(query(tx, sql, vec![id.into()])).await.map_err(db_err)
}

async fn purchase(tx: &Tx, cart: Uuid) -> Result<StoredValuePurchase> {
    let found = rows(tx, "SELECT total, currency, customer_id FROM carts WHERE store_id = $1 AND id = $2", cart).await?;
    let row = found.first().ok_or_else(|| WorkflowError::new("not_found", "cart was not found"))?;
    Ok(StoredValuePurchase {
        cart,
        total: money_text(tx.dialect(), row, "total")?,
        currency: row.try_get("", "currency").map_err(db_err)?,
        customer: opt_uuid(tx.dialect(), row, "customer_id").map_err(parse_err)?,
    })
}

async fn draws(tx: &Tx, payment: &dyn PaymentPort, cart: Uuid) -> Result<Vec<StoreCreditDraw>> {
    payment.store_credit_draws(tx, PurchaseRef::Cart(cart)).await
}

async fn set(tx: &mut Tx, payment: &dyn PaymentPort, cart: Uuid, draws: &[StoreCreditDraw]) -> Result<()> {
    payment.set_store_credit(tx, PurchaseRef::Cart(cart), draws).await?;
    tx.conn()
        .execute_raw(query(tx, "UPDATE carts SET lock_version = lock_version + 1, updated_at = now() WHERE store_id = $1 AND id = $2", vec![cart.into()]))
        .await
        .map_err(db_err)?;
    Ok(())
}

/// Apply `code` when it names a gift card. The caller holds the cart lock.
pub(crate) async fn apply_gift_card(tx: &mut Tx, ports: &Ports, cart: Uuid, code: &str, shopper: Option<Uuid>) -> Result<bool> {
    let held = ports.pricing.held_gift_card(tx, PurchaseRef::Cart(cart)).await?;
    let credited = held.is_none() && !draws(tx, &*ports.payment, cart).await?.is_empty();
    let p = purchase(tx, cart).await?;
    let applied = ports.pricing.apply_gift_card(tx, &p, code, shopper).await;
    match applied {
        Ok(None) => Ok(false),
        _ if credited => Err(WorkflowError::new("gift_card_using_store_credit", "store credit is applied")),
        Ok(Some(draw)) => {
            set(tx, &*ports.payment, cart, &[draw]).await?;
            Ok(true)
        }
        Err(e) => Err(e),
    }
}

pub(crate) async fn remove_gift_card(tx: &mut Tx, ports: &Ports, cart: Uuid, code: &str) -> Result<bool> {
    let held = ports.pricing.held_gift_card(tx, PurchaseRef::Cart(cart)).await?;
    if held.is_none_or(|h| h.code != code.trim().to_lowercase()) || !ports.pricing.remove_gift_card(tx, cart, Some(code)).await? {
        return Ok(false);
    }
    set(tx, &*ports.payment, cart, &[]).await?;
    Ok(true)
}

async fn owned(tx: &mut Tx, ports: &Ports, cart: Uuid, customer: Uuid) -> Result<StoredValuePurchase> {
    guard_edit(tx, &*ports.fulfillment, &*ports.pricing, &*ports.payment, cart).await?;
    let p = purchase(tx, cart).await?;
    if p.customer != Some(customer) {
        return Err(WorkflowError::new("not_found", "cart was not found"));
    }
    Ok(p)
}

/// Pay as much of the cart as the customer's store credit covers.
pub async fn apply_store_credit(tx: &mut Tx, ports: &Ports, cart: Uuid, customer: Uuid) -> Result<CartBody> {
    let p = owned(tx, ports, cart, customer).await?;
    if ports.pricing.held_gift_card(tx, PurchaseRef::Cart(cart)).await?.is_some() {
        return Err(WorkflowError::new("store_credit_using_gift_card", "a gift card is applied"));
    }
    let planned = ports.pricing.plan_store_credit(tx, &p).await?;
    if planned.is_empty() {
        return Err(WorkflowError::new("no_store_credit", "no store credit is available"));
    }
    set(tx, &*ports.payment, cart, &planned).await?;
    load_body(tx, ports, cart, false).await
}

pub async fn remove_store_credit(tx: &mut Tx, ports: &Ports, cart: Uuid, customer: Uuid) -> Result<CartBody> {
    owned(tx, ports, cart, customer).await?;
    if ports.pricing.held_gift_card(tx, PurchaseRef::Cart(cart)).await?.is_none() {
        set(tx, &*ports.payment, cart, &[]).await?;
    }
    load_body(tx, ports, cart, false).await
}

/// Fit applied stored value to the cart's new total. The caller holds the cart lock.
pub(crate) async fn resize(tx: &mut Tx, ports: &Ports, cart: Uuid) -> Result<()> {
    let current = draws(tx, &*ports.payment, cart).await?;
    let p = purchase(tx, cart).await?;
    let next = match ports.pricing.resize_gift_card(tx, &p).await? {
        Some(next) => next,
        None if current.is_empty() => return Ok(()),
        None => ports.pricing.plan_store_credit(tx, &p).await?,
    };
    if next != current {
        ports.payment.set_store_credit(tx, PurchaseRef::Cart(cart), &next).await?;
    }
    Ok(())
}

pub(crate) async fn release(tx: &mut Tx, pricing: &dyn PricingPort, payment: &dyn PaymentPort, cart: Uuid) -> Result<()> {
    let held = pricing.remove_gift_card(tx, cart, None).await?;
    if held || !draws(tx, payment, cart).await?.is_empty() {
        set(tx, payment, cart, &[]).await?;
    }
    Ok(())
}

/// Return a discarded draft's stored value to its cart.
pub(crate) async fn reopen(tx: &mut Tx, pricing: &dyn PricingPort, payment: &dyn PaymentPort, cart: Uuid, order: Uuid) -> Result<()> {
    let found = rows(tx, "SELECT id FROM payments WHERE store_id = $1 AND order_id = $2 AND store_credit_id IS NOT NULL AND status <> 'void'", order).await?;
    if !found.is_empty() {
        payment.reopen_store_credit(tx, order).await?;
    }
    pricing.return_gift_card(tx, order, cart).await?;
    let failed = tx
        .conn()
        .execute_raw(query(
            tx,
            "UPDATE payments SET previous_status = status, status = 'void', voided_at = now(), updated_at = now() \
             WHERE store_id = $1 AND order_id = $2 AND store_credit_id IS NOT NULL AND status = 'failed'",
            vec![order.into()],
        ))
        .await
        .map_err(db_err)?;
    if failed.rows_affected() > 0 {
        // The next read refits what is left to the balances now available.
        if pricing.remove_gift_card(tx, cart, None).await? {
            payment.set_store_credit(tx, PurchaseRef::Order(order), &[]).await?;
        }
        crate::totals::mark_stale(tx, cart).await?;
    }
    Ok(())
}

/// Store credit applied to a cart or its draft.
pub(crate) async fn applied(tx: &Tx, cart: Uuid) -> Result<Decimal> {
    let found = rows(
        tx,
        "SELECT p.amount FROM payments p WHERE p.store_id = $1 AND p.store_credit_id IS NOT NULL \
         AND p.status IN ('checkout', 'pending', 'completed') AND (p.cart_id = $2 OR p.order_id IN \
         (SELECT o.id FROM orders o WHERE o.store_id = $1 AND o.cart_id = $2))",
        cart,
    )
    .await?;
    found.iter().try_fold(Decimal::ZERO, |sum, r| Ok(sum + decimal(tx, r, "amount")?))
}

struct Taken {
    total: Decimal,
    held: Decimal,
    any: bool,
    credited: bool,
    regular: bool,
}

async fn taken(tx: &Tx, order: Uuid) -> Result<Taken> {
    let found = rows(
        tx,
        "SELECT o.total, p.amount, p.status, CASE WHEN p.store_credit_id IS NULL THEN 0 ELSE 1 END AS credit \
         FROM orders o JOIN payments p ON p.store_id = o.store_id AND p.order_id = o.id \
         WHERE o.store_id = $1 AND o.id = $2 AND p.status <> 'void' AND p.unapplied_at IS NULL",
        order,
    )
    .await?;
    let mut t = Taken { total: Decimal::ZERO, held: Decimal::ZERO, any: false, credited: false, regular: false };
    for r in &found {
        t.total = decimal(tx, r, "total")?;
        let credit = r.try_get::<i32>("", "credit").map_err(db_err)? == 1;
        t.credited |= credit;
        let status: String = r.try_get("", "status").map_err(db_err)?;
        if matches!(status.as_str(), "pending" | "completed") {
            t.held += decimal(tx, r, "amount")?;
            t.any = true;
            t.regular |= !credit;
        }
    }
    Ok(t)
}

/// Whether the sum of the draft's taken payments covers its total.
pub(crate) async fn covered(tx: &Tx, order: Uuid) -> Result<bool> {
    let t = taken(tx, order).await?;
    Ok(t.any && t.held >= t.total)
}

pub(crate) async fn uncovered(tx: &Tx, order: Uuid) -> Result<bool> {
    let t = taken(tx, order).await?;
    Ok(t.credited && t.held < t.total)
}

pub(crate) async fn only_credit(tx: &Tx, order: Uuid) -> Result<bool> {
    let t = taken(tx, order).await?;
    Ok(t.credited && t.any && !t.regular)
}

/// A customer's own stored value is spent only by that signed-in customer.
pub(crate) async fn require_owner(tx: &Tx, ports: &Ports, cart: Uuid, shopper: Option<Uuid>) -> Result<()> {
    if draws(tx, &*ports.payment, cart).await?.is_empty() {
        return Ok(());
    }
    // A hosted payment already taken was started by the shopper who applied the balance.
    let paid = rows(tx, "SELECT id FROM payments WHERE store_id = $1 AND cart_id = $2 AND payment_session_id IS NOT NULL AND status IN ('pending', 'completed')", cart).await?;
    if !paid.is_empty() {
        return Ok(());
    }
    let owner = match ports.pricing.held_gift_card(tx, PurchaseRef::Cart(cart)).await? {
        Some(held) => held.customer,
        None => load_access(tx, cart).await?.and_then(|c| c.customer_id),
    };
    match owner {
        Some(owner) if shopper != Some(owner) => Err(WorkflowError::new("authentication_required", "sign in to spend this balance")),
        _ => Ok(()),
    }
}
