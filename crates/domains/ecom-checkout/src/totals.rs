//! Post-commit recalculation of a cart's discounts, fees, and taxes.

use std::collections::HashMap;
use std::str::FromStr;

use ecom_kernel::ports::Ports;
use ecom_kernel::ports::dto::{
    AdjustmentTarget, Adjustments, AttachedCode, CopyMaps, DiscountLine, FeeLine,
    PromotionPurchase, PurchaseRef,
    TargetTotals, TaxDestination, TaxQuote, TaxRequest, TaxTarget, TaxableItem, WorkflowError,
};
use ecom_kernel::{Db, TenantContext, Tx};
use ecom_types::{CurrencyCode, Money};
use rust_decimal::Decimal;
use sea_orm::{ConnectionTrait, QueryResult};
use uuid::Uuid;

use crate::sql::{Arg, opt_uuid, parse_uuid, query};
use crate::{
    CartBody, db_err, load_access, load_address, load_body, load_lines, lock_cart, money_text,
    parse_err,
};

type Result<T> = std::result::Result<T, WorkflowError>;

/// The stored components and rows behind a cart's or order's total.
#[derive(Clone, Debug, Default)]
pub struct Totals {
    pub discount_total: String,
    pub fee_total: String,
    pub included_tax_total: String,
    pub additional_tax_total: String,
    pub adjustments: Adjustments,
    pub codes: Vec<AttachedCode>,
    pub gift_card: Option<ecom_kernel::ports::dto::HeldGiftCard>,
}

fn invalid(err: ecom_types::MoneyError) -> WorkflowError {
    WorkflowError::new("validation_error", err.to_string())
}

fn internal(err: ecom_db::DbError) -> WorkflowError {
    WorkflowError::new("internal_error", err.to_string())
}

fn money(raw: &str, currency: CurrencyCode) -> Result<Money> {
    let value = Decimal::from_str(raw).map_err(|e| parse_err(e.to_string()))?;
    Money::new(value.normalize(), currency)
        .and_then(Money::round)
        .map_err(invalid)
}

fn text(money: Money) -> String {
    let mut value = money.amount.normalize();
    value.rescale(money.currency.exponent());
    value.to_string()
}

fn sum(currency: CurrencyCode, values: impl IntoIterator<Item = Money>) -> Result<Money> {
    values
        .into_iter()
        .try_fold(Money::zero(currency), Money::checked_add)
        .map_err(invalid)
}

async fn row(tx: &Tx, sql: &str, args: Vec<Arg>) -> Result<QueryResult> {
    tx.conn()
        .query_one_raw(query(tx, sql, args))
        .await
        .map_err(db_err)?
        .ok_or_else(|| WorkflowError::new("not_found", "cart was not found"))
}

async fn exec(tx: &Tx, sql: &str, args: Vec<Arg>) -> Result<()> {
    tx.conn()
        .execute_raw(query(tx, sql, args))
        .await
        .map_err(db_err)?;
    Ok(())
}

/// The totals components of a cart or order.
pub async fn purchase_totals(
    tx: &Tx,
    pricing: &dyn crate::PricingPort,
    owner: PurchaseRef,
) -> Result<Totals> {
    let (table, id) = match owner {
        PurchaseRef::Cart(id) => ("carts", id),
        PurchaseRef::Order(id) => ("orders", id),
    };
    let r = row(
        tx,
        &format!(
            "SELECT currency, discount_total, fee_total, included_tax_total, additional_tax_total \
             FROM {table} WHERE store_id = $1 AND id = $2"
        ),
        vec![id.into()],
    )
    .await?;
    let currency = CurrencyCode::parse(&r.try_get::<String>("", "currency").map_err(db_err)?)
        .map_err(invalid)?;
    let col = |name: &str| {
        Ok::<_, WorkflowError>(text(money(&money_text(tx.dialect(), &r, name)?, currency)?))
    };
    Ok(Totals {
        discount_total: col("discount_total")?,
        fee_total: col("fee_total")?,
        included_tax_total: col("included_tax_total")?,
        additional_tax_total: col("additional_tax_total")?,
        adjustments: pricing.adjustments(tx, owner).await?,
        codes: pricing.codes(tx, owner).await?,
        gift_card: pricing.held_gift_card(tx, owner).await?,
    })
}

/// Mark the cart's totals as owed. The caller holds the cart lock.
pub(crate) async fn mark_stale(tx: &Tx, cart_id: Uuid) -> Result<()> {
    exec(
        tx,
        "UPDATE carts SET totals_stale = TRUE, lock_version = lock_version + 1, updated_at = now() \
         WHERE store_id = $1 AND id = $2",
        vec![cart_id.into()],
    )
    .await
}

pub(crate) async fn is_stale(tx: &Tx, cart_id: Uuid) -> Result<bool> {
    crate::exists(
        tx,
        query(
            tx,
            "SELECT id FROM carts WHERE store_id = $1 AND id = $2 AND totals_stale",
            vec![cart_id.into()],
        ),
    )
    .await
}

pub(crate) async fn version(tx: &Tx, cart_id: Uuid) -> Result<i32> {
    row(
        tx,
        "SELECT lock_version FROM carts WHERE store_id = $1 AND id = $2",
        vec![cart_id.into()],
    )
    .await?
    .try_get("", "lock_version")
    .map_err(db_err)
}

async fn promotion_purchase(
    tx: &Tx,
    ports: &Ports,
    cart_id: Uuid,
    currency: &str,
) -> Result<PromotionPurchase> {
    let fulfillments = ports
        .fulfillment
        .fulfillments(tx, cart_id)
        .await?
        .into_iter()
        .filter(|f| f.selected_delivery_rate_id.is_some())
        .collect();
    Ok(PromotionPurchase {
        owner: PurchaseRef::Cart(cart_id),
        currency: currency.into(),
        lines: load_lines(tx, cart_id).await?,
        fulfillments,
    })
}

#[derive(Clone, Copy)]
struct Parts {
    discount: Money,
    fee: Money,
    included: Money,
    additional: Money,
}

impl Parts {
    fn zero(c: CurrencyCode) -> Self {
        let z = Money::zero(c);
        Self {
            discount: z,
            fee: z,
            included: z,
            additional: z,
        }
    }

    fn adjustment(&self) -> Result<Money> {
        self.fee
            .checked_add(self.additional)
            .and_then(|a| a.checked_sub(self.discount))
            .map_err(invalid)
    }
}

fn add(a: &mut Money, b: Money) -> Result<()> {
    *a = a.checked_add(b).map_err(invalid)?;
    Ok(())
}

fn parts_of(rows: &Adjustments, c: CurrencyCode) -> Result<HashMap<TaxTarget, Parts>> {
    let mut out: HashMap<TaxTarget, Parts> = HashMap::new();
    for d in &rows.discounts {
        let target = match d.target {
            AdjustmentTarget::Line(id) => TaxTarget::Line(id),
            AdjustmentTarget::Fulfillment(id) => TaxTarget::Fulfillment(id),
        };
        add(
            &mut out.entry(target).or_insert(Parts::zero(c)).discount,
            money(&d.amount, c)?,
        )?;
    }
    for t in &rows.taxes {
        let parts = out.entry(t.target).or_insert(Parts::zero(c));
        let slot = if t.included {
            &mut parts.included
        } else {
            &mut parts.additional
        };
        add(slot, money(&t.amount, c)?)?;
    }
    Ok(out)
}

fn discounted(base: Money, parts: &Parts) -> Result<Money> {
    let left = base.checked_sub(parts.discount).map_err(invalid)?;
    Ok(if left.amount < Decimal::ZERO {
        Money::zero(base.currency)
    } else {
        left
    })
}

/// Fold the stored rows into the cart's totals.
async fn fold(
    tx: &Tx,
    cart_id: Uuid,
    c: CurrencyCode,
    rows: &Adjustments,
) -> Result<()> {
    let r = row(
        tx,
        "SELECT item_total, delivery_total FROM carts WHERE store_id = $1 AND id = $2",
        vec![cart_id.into()],
    )
    .await?;
    let item = money(&money_text(tx.dialect(), &r, "item_total")?, c)?;
    let delivery = money(&money_text(tx.dialect(), &r, "delivery_total")?, c)?;
    let list = |values: Vec<&String>| {
        values
            .into_iter()
            .map(|v| money(v, c))
            .collect::<Result<Vec<_>>>()
    };
    let discounts = list(rows.discounts.iter().map(|d| &d.amount).collect())?;
    let fees = list(rows.fees.iter().map(|f| &f.amount).collect())?;
    let exclusive = list(
        rows.taxes
            .iter()
            .filter(|t| !t.included)
            .map(|t| &t.amount)
            .collect(),
    )?;
    let included = sum(
        c,
        list(
            rows.taxes
                .iter()
                .filter(|t| t.included)
                .map(|t| &t.amount)
                .collect(),
        )?,
    )?;
    let folded = ecom_types::fold_totals(item, delivery, &discounts, &fees, &exclusive, included)
        .map_err(invalid)?;
    let parts = Parts {
        discount: sum(c, discounts)?,
        fee: sum(c, fees)?,
        included: folded.included_tax,
        additional: sum(c, exclusive)?,
    };
    exec(
        tx,
        "UPDATE carts SET discount_total = $3, fee_total = $4, included_tax_total = $5, additional_tax_total = $6, \
             adjustment_total = $7, total = $8, totals_stale = FALSE, lock_version = lock_version + 1, updated_at = now() \
         WHERE store_id = $1 AND id = $2",
        vec![
            cart_id.into(),
            parts.discount.into(),
            parts.fee.into(),
            parts.included.into(),
            parts.additional.into(),
            parts.adjustment()?.into(),
            folded.total.into(),
        ],
    )
    .await
}

/// Everything a tax quote was computed from.
#[derive(Clone, PartialEq, Eq)]
struct TaxInputs {
    request: TaxRequest,
    categories: Vec<(Uuid, Option<Uuid>)>,
    delivery: (String, Vec<(Uuid, String, Option<Uuid>)>),
    discounts: Vec<DiscountLine>,
    fees: Vec<FeeLine>,
}

async fn tax_inputs(
    tx: &Tx,
    ports: &Ports,
    cart_id: Uuid,
    purchase: &PromotionPurchase,
    rows: &Adjustments,
    c: CurrencyCode,
) -> Result<TaxInputs> {
    let cart = load_access(tx, cart_id)
        .await?
        .ok_or_else(|| WorkflowError::new("not_found", "cart was not found"))?;
    let variants: Vec<Uuid> = purchase.lines.iter().map(|l| l.variant_id).collect();
    let found = ports.catalog_domain.tax_categories(tx, &variants).await?;
    let parts = parts_of(rows, c)?;
    let off = |target| text(parts.get(&target).map_or(Money::zero(c), |p| p.discount));
    let mut items = Vec::new();
    let mut categories = Vec::new();
    for line in &purchase.lines {
        let category = found.get(&line.variant_id).copied();
        categories.push((line.id, category));
        let target = TaxTarget::Line(line.id);
        items.push(TaxableItem {
            target,
            product_id: Some(line.product_id),
            sku: line.sku.clone(),
            quantity: line.quantity,
            amount: text(money(&line.amount, c)?),
            discount: off(target),
            tax_category_id: category,
        });
    }
    for f in &purchase.fulfillments {
        let target = TaxTarget::Fulfillment(f.id);
        items.push(TaxableItem {
            target,
            product_id: None,
            sku: None,
            quantity: 1,
            amount: text(money(&f.cost, c)?),
            discount: off(target),
            tax_category_id: None,
        });
    }
    for fee in rows.fees.iter().filter(|f| f.taxable) {
        items.push(TaxableItem {
            target: TaxTarget::Fee(fee.id),
            product_id: None,
            sku: None,
            quantity: 1,
            amount: fee.amount.clone(),
            discount: text(Money::zero(c)),
            tax_category_id: fee.tax_category_id,
        });
    }
    items.retain(|item| item.amount.bytes().any(|b| (b'1'..=b'9').contains(&b)));
    let pickup = ports.fulfillment.pickup_destination(tx, cart_id).await?;
    let destination = match cart.ship_address_id {
        Some(id) => load_address(tx, id).await?.map(|a| TaxDestination {
            country_code: a.country_code,
            state_code: a.state_code,
            city: a.city,
            postal_code: a.postal_code,
        }),
        None => None,
    };
    let destination = pickup.or(destination);
    let r = row(
        tx,
        "SELECT delivery_total FROM carts WHERE store_id = $1 AND id = $2",
        vec![cart_id.into()],
    )
    .await?;
    let fulfillments = purchase
        .fulfillments
        .iter()
        .map(|f| (f.id, f.cost.clone(), f.selected_delivery_rate_id))
        .collect();
    // Every recalculation stores new discount ids, and no tax line points at them.
    let mut discounts: Vec<DiscountLine> = rows
        .discounts
        .iter()
        .map(|d| DiscountLine {
            id: Uuid::nil(),
            ..d.clone()
        })
        .collect();
    discounts.sort_by_cached_key(|d| format!("{d:?}"));
    Ok(TaxInputs {
        request: TaxRequest {
            owner: purchase.owner,
            currency: cart.currency,
            destination,
            items,
        },
        categories,
        delivery: (money_text(tx.dialect(), &r, "delivery_total")?, fulfillments),
        discounts,
        fees: rows.fees.clone(),
    })
}

impl TaxInputs {
    /// The ids `now` gives this quote's fees, or `None` when any input changed.
    fn fees_in(&self, now: &TaxInputs) -> Option<HashMap<Uuid, Uuid>> {
        let fees: HashMap<Uuid, Uuid> = self
            .fees
            .iter()
            .zip(&now.fees)
            .map(|(old, new)| (old.id, new.id))
            .collect();
        let mut moved = self.clone();
        for fee in &mut moved.fees {
            fee.id = *fees.get(&fee.id)?;
        }
        for item in &mut moved.request.items {
            if let TaxTarget::Fee(id) = item.target {
                item.target = TaxTarget::Fee(*fees.get(&id)?);
            }
        }
        (moved == *now).then_some(fees)
    }
}

/// Store the cart's discounts and fees and return what its tax is computed from.
async fn adjust(
    tx: &mut Tx,
    ports: &Ports,
    cart_id: Uuid,
    c: CurrencyCode,
) -> Result<(PromotionPurchase, TaxInputs)> {
    let owner = PurchaseRef::Cart(cart_id);
    let purchase = promotion_purchase(tx, ports, cart_id, c.as_str()).await?;
    let discounts = ports.pricing.promotions(tx, &purchase).await?;
    ports
        .pricing
        .store_discounts(tx, owner, c.as_str(), &discounts)
        .await?;
    ports.pricing.fees(tx, &purchase).await?;
    let rows = ports.pricing.adjustments(tx, owner).await?;
    let inputs = tax_inputs(tx, ports, cart_id, &purchase, &rows, c).await?;
    Ok((purchase, inputs))
}

/// Recalculate a cart whose totals are stale. Callers hold no transaction.
pub async fn recalculate(db: &Db, ports: &Ports, ctx: &TenantContext, cart_id: Uuid) -> Result<()> {
    recalculate_with(db, ports, ctx, cart_id, false).await
}

/// With `force`, recalculates even when the stored totals are current.
pub(crate) async fn recalculate_with(
    db: &Db,
    ports: &Ports,
    ctx: &TenantContext,
    cart_id: Uuid,
    force: bool,
) -> Result<()> {
    for _ in 0..3 {
        let read = db.begin_read(ctx).await.map_err(internal)?;
        let owed = (force || is_stale(&read, cart_id).await?)
            && crate::delivery::editable(&read, ports, cart_id).await?;
        read.commit().await.map_err(internal)?;
        if !owed {
            return Ok(());
        }

        let mut tx = db.begin(ctx).await.map_err(internal)?;
        lock_cart(&mut tx, cart_id).await?;
        if !(force || is_stale(&tx, cart_id).await?)
            || !crate::delivery::editable(&tx, ports, cart_id).await?
        {
            return tx.commit().await.map_err(internal);
        }
        if ports.fulfillment.is_stale(&tx, cart_id).await? {
            tx.rollback().await.map_err(internal)?;
            return Err(WorkflowError::new(
                crate::delivery::STALE,
                "delivery quote is out of date",
            ));
        }
        // An abandoned draft was priced with the old totals.
        if let Some(draft) = ports.order.for_cart(&tx, cart_id).await? {
            crate::rollback_draft(
                &mut tx,
                &*ports.fulfillment,
                &*ports.pricing,
                &*ports.payment,
                cart_id,
                draft.order_id,
            )
            .await?;
            if ports.order.for_cart(&tx, cart_id).await?.is_some() {
                return tx.rollback().await.map_err(internal);
            }
            tx.commit().await.map_err(internal)?;
            tx = db.begin(ctx).await.map_err(internal)?;
            lock_cart(&mut tx, cart_id).await?;
            if !(force || is_stale(&tx, cart_id).await?)
                || !crate::delivery::editable(&tx, ports, cart_id).await?
            {
                return tx.commit().await.map_err(internal);
            }
        }
        let cart = load_access(&tx, cart_id)
            .await?
            .ok_or_else(|| WorkflowError::new("not_found", "cart was not found"))?;
        let c = CurrencyCode::parse(&cart.currency).map_err(invalid)?;
        let owner = PurchaseRef::Cart(cart_id);
        let (_, inputs) = adjust(&mut tx, ports, cart_id, c).await?;
        let held = version(&tx, cart_id).await?;
        // The cart keeps its finished totals while tax is quoted, so a payment settling now sees them.
        tx.rollback().await.map_err(internal)?;

        let mut quotes = ports.pricing.taxes(ctx, &inputs.request).await?;

        let mut tx = db.begin(ctx).await.map_err(internal)?;
        lock_cart(&mut tx, cart_id).await?;
        if !crate::delivery::editable(&tx, ports, cart_id).await? {
            return tx.commit().await.map_err(internal);
        }
        if version(&tx, cart_id).await? != held {
            // An overlapping recalculation may have finished the newer version.
            let done = !is_stale(&tx, cart_id).await?;
            tx.rollback().await.map_err(internal)?;
            if done {
                return Ok(());
            }
            continue;
        }
        if ports.fulfillment.is_stale(&tx, cart_id).await? {
            tx.rollback().await.map_err(internal)?;
            return Err(WorkflowError::new(
                crate::delivery::STALE,
                "delivery quote is out of date",
            ));
        }
        if ports.order.for_cart(&tx, cart_id).await?.is_some() {
            tx.rollback().await.map_err(internal)?;
            continue;
        }
        let (purchase, now) = adjust(&mut tx, ports, cart_id, c).await?;
        let Some(fees) = inputs.fees_in(&now) else {
            tx.rollback().await.map_err(internal)?;
            continue;
        };
        for quote in &mut quotes {
            if let TaxTarget::Fee(id) = quote.target {
                let fee = fees.get(&id).ok_or_else(|| {
                    WorkflowError::new("tax_calculation_refused", "tax could not be calculated")
                })?;
                quote.target = TaxTarget::Fee(*fee);
            }
        }
        for (line, category) in &now.categories {
            exec(
                &tx,
                "UPDATE line_items SET tax_category_id = $3 WHERE store_id = $1 AND id = $2",
                vec![(*line).into(), (*category).into()],
            )
            .await?;
        }
        ports
            .pricing
            .store_taxes(&mut tx, owner, &cart.currency, &quotes)
            .await?;
        let rows = ports.pricing.adjustments(&tx, owner).await?;
        fold(&tx, cart_id, c, &rows).await?;
        write_lines(&tx, &purchase, c, &rows, &quotes).await?;
        crate::stored_value::resize(&mut tx, ports, cart_id).await?;
        return tx.commit().await.map_err(internal);
    }
    let read = db.begin_read(ctx).await.map_err(internal)?;
    let owed = is_stale(&read, cart_id).await?;
    read.commit().await.map_err(internal)?;
    if !owed && !force {
        return Ok(());
    }
    Err(WorkflowError::new(
        "concurrent_update",
        "cart keeps changing",
    ))
}

async fn write_lines(
    tx: &Tx,
    purchase: &PromotionPurchase,
    c: CurrencyCode,
    rows: &Adjustments,
    quotes: &[TaxQuote],
) -> Result<()> {
    let parts = parts_of(rows, c)?;
    let pre_tax: HashMap<TaxTarget, &str> = quotes
        .iter()
        .map(|q| (q.target, q.pre_tax_amount.as_str()))
        .collect();
    for line in &purchase.lines {
        let target = TaxTarget::Line(line.id);
        let p = parts.get(&target).copied().unwrap_or(Parts::zero(c));
        let before = match pre_tax.get(&target) {
            Some(raw) => money(raw, c)?,
            None => discounted(money(&line.amount, c)?, &p)?,
        };
        exec(
            tx,
            "UPDATE line_items SET discount_total = $3, fee_total = $4, included_tax_total = $5, additional_tax_total = $6, \
             adjustment_total = $7, pre_tax_amount = $8 WHERE store_id = $1 AND id = $2",
            vec![
                line.id.into(),
                p.discount.into(),
                p.fee.into(),
                p.included.into(),
                p.additional.into(),
                p.adjustment()?.into(),
                before.into(),
            ],
        )
        .await?;
    }
    Ok(())
}

fn promotions_of(rows: &Adjustments) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = rows
        .discounts
        .iter()
        .filter_map(|d| d.promotion_id)
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// Copy the cart's discounts, fees, and taxes onto its new draft and reserve promotion usage.
pub(crate) async fn copy_to_draft(
    tx: &mut Tx,
    ports: &Ports,
    cart_id: Uuid,
    order_id: Uuid,
) -> Result<()> {
    let cart = ports
        .pricing
        .adjustments(tx, PurchaseRef::Cart(cart_id))
        .await?;
    let copied = tx
        .conn()
        .query_all_raw(query(
            tx,
            "SELECT id, source_line_item_id FROM line_items WHERE store_id = $1 AND order_id = $2",
            vec![order_id.into()],
        ))
        .await
        .map_err(db_err)?;
    let mut lines = HashMap::new();
    for r in &copied {
        if let Some(source) = opt_uuid(tx.dialect(), r, "source_line_item_id").map_err(parse_err)? {
            lines.insert(
                source,
                parse_uuid(tx.dialect(), r, "id").map_err(parse_err)?,
            );
        }
    }
    let maps = CopyMaps {
        lines,
        promotions: promotions_of(&cart),
    };
    ports
        .pricing
        .copy_purchase(
            tx,
            PurchaseRef::Cart(cart_id),
            PurchaseRef::Order(order_id),
            &maps,
        )
        .await?;
    let draws = ports.payment.store_credit_draws(tx, PurchaseRef::Order(order_id)).await?;
    if !draws.is_empty() {
        ports.pricing.check_store_credit(tx, &draws).await?;
    }

    let fulfillments = ports.fulfillment.fulfillments(tx, order_id).await?;
    for f in fulfillments {
        let c = CurrencyCode::parse(&f.currency).map_err(invalid)?;
        let target = TaxTarget::Fulfillment(f.id);
        let p = parts_of(&cart, c)?
            .get(&target)
            .copied()
            .unwrap_or(Parts::zero(c));
        let before = discounted(money(&f.cost, c)?, &p)?
            .checked_sub(p.included)
            .map_err(invalid)?;
        let totals = TargetTotals {
            discount_total: text(p.discount),
            fee_total: text(p.fee),
            included_tax_total: text(p.included),
            additional_tax_total: text(p.additional),
            pre_tax_amount: text(before),
        };
        ports
            .fulfillment
            .write_totals(tx, order_id, f.id, &totals)
            .await?;
    }
    Ok(())
}

pub(crate) async fn consume(tx: &mut Tx, ports: &Ports, order_id: Uuid) -> Result<()> {
    let rows = ports
        .pricing
        .adjustments(tx, PurchaseRef::Order(order_id))
        .await?;
    ports
        .pricing
        .consume(tx, order_id, &promotions_of(&rows))
        .await
}

/// Attach a coupon code to the cart. The caller commits and recalculates.
pub async fn apply_code(tx: &mut Tx, ports: &Ports, cart_id: Uuid, code: &str) -> Result<CartBody> {
    apply_code_as(tx, ports, cart_id, code, None).await
}

/// Attach a coupon code or gift card for `shopper`, the signed-in customer if any.
pub async fn apply_code_as(tx: &mut Tx, ports: &Ports, cart_id: Uuid, code: &str, shopper: Option<Uuid>) -> Result<CartBody> {
    let holder = crate::stored_value::lock_with_holder(tx, ports, cart_id, code).await?;
    crate::guard_edit(tx, &*ports.fulfillment, &*ports.pricing, &*ports.payment, cart_id).await?;
    if crate::stored_value::apply_gift_card(tx, ports, cart_id, code, shopper, holder).await? {
        return load_body(tx, ports, cart_id, false).await;
    }
    let owner = PurchaseRef::Cart(cart_id);
    let before = ports.pricing.codes(tx, owner).await?;
    let promotion = ports.pricing.apply_code(tx, owner, code).await?;
    if before.iter().any(|c| c.promotion_id == promotion) {
        return Err(WorkflowError::new(
            "coupon_code_already_applied",
            "coupon code is already applied",
        ));
    }
    let cart = load_access(tx, cart_id)
        .await?
        .ok_or_else(|| WorkflowError::new("not_found", "cart was not found"))?;
    let purchase = promotion_purchase(tx, ports, cart_id, &cart.currency).await?;
    let discounts = ports.pricing.promotions(tx, &purchase).await?;
    if !discounts.iter().any(|d| d.promotion_id == promotion)
        && ports.pricing.eligible(tx, &purchase, promotion).await?
    {
        return Err(WorkflowError::new(
            "coupon_code_better_exists",
            "a better discount is already applied",
        ));
    }
    mark_stale(tx, cart_id).await?;
    load_body(tx, ports, cart_id, false).await
}

/// Detach a coupon code from the cart. The caller commits and recalculates.
pub async fn remove_code(
    tx: &mut Tx,
    ports: &Ports,
    cart_id: Uuid,
    code: &str,
) -> Result<CartBody> {
    crate::guard_edit(tx, &*ports.fulfillment, &*ports.pricing, &*ports.payment, cart_id).await?;
    if crate::stored_value::remove_gift_card(tx, ports, cart_id, code).await? {
        return load_body(tx, ports, cart_id, false).await;
    }
    ports
        .pricing
        .remove_code(tx, PurchaseRef::Cart(cart_id), code)
        .await?;
    mark_stale(tx, cart_id).await?;
    load_body(tx, ports, cart_id, false).await
}
