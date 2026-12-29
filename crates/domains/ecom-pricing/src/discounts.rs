//! Promotion eligibility, discounts, and redemptions on a purchase.

use std::collections::{HashMap, HashSet};

use ecom_kernel::Tx;
use ecom_kernel::ports::dto::{
    AdjustmentTarget, PromotionDiscount, PromotionPurchase, PurchaseRef, WorkflowError,
};
use ecom_types::{CurrencyCode, Money, MoneyError, parse_canonical_amount};
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::promotions::{
    Action, ActionSpec, Calc, Promotion, Rule, RuleSpec, Targets, load_children, lock,
    normalize_code, select,
};
use crate::sql::{Result, all, amount, args, begin_write, count, exec, get, id, one};

fn owner(owner: PurchaseRef) -> (&'static str, Uuid) {
    match owner {
        PurchaseRef::Cart(id) => ("cart_id", id),
        PurchaseRef::Order(id) => ("order_id", id),
    }
}

fn money_err(err: MoneyError) -> WorkflowError {
    WorkflowError::new("validation_error", err.to_string())
}

fn read_money(raw: &str, currency: CurrencyCode) -> Result<Money> {
    let value = parse_canonical_amount(raw).map_err(money_err)?.normalize();
    if value.is_sign_negative() && !value.is_zero() {
        return Err(money_err(MoneyError::InvalidAmount));
    }
    Money::new(value, currency)
        .and_then(Money::round)
        .map_err(money_err)
}

fn sum(currency: CurrencyCode, values: impl IntoIterator<Item = Money>) -> Result<Money> {
    values
        .into_iter()
        .try_fold(Money::zero(currency), Money::checked_add)
        .map_err(money_err)
}

fn min(a: Money, b: Money) -> Money {
    if a.amount <= b.amount { a } else { b }
}

fn calculate(calc: Calc, base: Money) -> Result<Money> {
    let value = match calc {
        Calc::FlatRate(flat) if flat.currency == base.currency => flat,
        Calc::FlatRate(_) => Money::zero(base.currency),
        Calc::Percent(percent) => base
            .mul_decimal(percent / Decimal::ONE_HUNDRED)
            .and_then(Money::round)
            .map_err(money_err)?,
    };
    Ok(min(value, base))
}

struct Line {
    id: Uuid,
    product: Uuid,
    base: Money,
    remaining: Money,
}

/// The lines a promotion may discount, or `None` when it is ineligible.
fn eligible(p: &Promotion, currency: CurrencyCode, lines: &[Line]) -> Result<Option<Vec<usize>>> {
    let matches = |rule: &Rule, line: &Line| rule.product_ids.binary_search(&line.product).is_ok();
    let exclusion = p
        .rules
        .iter()
        .find(|r| matches!(r.spec, RuleSpec::Product(Targets::None)));
    let counted: Vec<usize> = (0..lines.len())
        .filter(|&i| !exclusion.is_some_and(|r| matches(r, &lines[i])))
        .collect();
    if counted.is_empty() {
        return Ok(None);
    }
    let total = sum(currency, counted.iter().map(|&i| lines[i].base))?.amount;
    let present: HashSet<Uuid> = lines.iter().map(|l| l.product).collect();
    let passes = |rule: &Rule| match &rule.spec {
        RuleSpec::Currency(code) => *code == currency,
        RuleSpec::ItemTotal { min, max } => {
            min.0.holds(total, min.1) && max.is_none_or(|(op, limit)| op.holds(total, limit))
        }
        RuleSpec::Product(Targets::Any) => {
            rule.product_ids.is_empty() || rule.product_ids.iter().any(|t| present.contains(t))
        }
        RuleSpec::Product(Targets::All) => rule.product_ids.iter().all(|t| present.contains(t)),
        RuleSpec::Product(Targets::None) => true,
    };
    let rules: Vec<&Rule> = p
        .rules
        .iter()
        .filter(|r| !matches!(r.spec, RuleSpec::Product(Targets::None)))
        .collect();
    let chosen: Vec<&Rule> = if rules.is_empty() {
        Vec::new()
    } else if p.match_policy == "any" {
        match rules.into_iter().find(|r| passes(r)) {
            Some(rule) => vec![rule],
            None => return Ok(None),
        }
    } else if rules.iter().all(|r| passes(r)) {
        rules
    } else {
        return Ok(None);
    };
    let product = chosen
        .into_iter()
        .find(|r| matches!(r.spec, RuleSpec::Product(_)));
    let actionable: Vec<usize> = counted
        .into_iter()
        .filter(|&i| product.is_none_or(|r| matches(r, &lines[i])))
        .collect();
    Ok((!actionable.is_empty()).then_some(actionable))
}

fn discount(
    p: &Promotion,
    action: &Action,
    code: Option<&String>,
    target: AdjustmentTarget,
    value: Money,
) -> PromotionDiscount {
    let (scope, calc) = match action.spec {
        ActionSpec::Order(c) => ("order", Some(c)),
        ActionSpec::LineItem(c) => ("line_item", Some(c)),
        ActionSpec::FreeShipping => ("fulfillment", None),
    };
    let (snapshot, value_type) = match calc {
        Some(Calc::FlatRate(flat)) => (Some(amount(flat)), Some("flat".into())),
        Some(Calc::Percent(percent)) => (Some(percent.to_string()), Some("percent".into())),
        None => (None, None),
    };
    PromotionDiscount {
        promotion_id: p.id,
        promotion_action_id: action.id,
        target,
        scope: scope.into(),
        label: format!("Promotion ({})", p.name),
        code: code.cloned(),
        amount: amount(value),
        value: snapshot,
        value_type,
    }
}

/// Keep the largest discount; ties go to the newest action.
fn better(candidate: (Money, Uuid), best: Option<(Money, Uuid)>) -> bool {
    best.is_none_or(|(value, action)| (candidate.0.amount, candidate.1) > (value.amount, action))
}

async fn attached(tx: &Tx, purchase: PurchaseRef) -> Result<HashMap<Uuid, Option<String>>> {
    let (col, owner) = owner(purchase);
    let rows = all(
        tx,
        &format!(
            "SELECT promotion_id, code FROM purchase_promotions WHERE store_id = $1 AND {col} = $2"
        ),
        args![owner],
    )
    .await?;
    rows.iter()
        .map(|r| Ok((id(r, "promotion_id")?, get(r, "code")?)))
        .collect()
}

async fn attach(
    tx: &Tx,
    purchase: PurchaseRef,
    promotion: Uuid,
    code: Option<String>,
    status: &str,
) -> Result<()> {
    let (col, owner) = owner(purchase);
    exec(
        tx,
        &format!(
            "INSERT INTO purchase_promotions (id, store_id, {col}, promotion_id, code, status, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, $5, $6, now(), now()) \
             ON CONFLICT (store_id, {col}, promotion_id) WHERE {col} IS NOT NULL \
             DO UPDATE SET status = excluded.status, updated_at = excluded.updated_at"
        ),
        args![Uuid::now_v7(), owner, promotion, code, status],
    )
    .await?;
    Ok(())
}

async fn detach(tx: &Tx, purchase: PurchaseRef, promotion: Uuid) -> Result<()> {
    let (col, owner) = owner(purchase);
    exec(
        tx,
        &format!("DELETE FROM purchase_promotions WHERE store_id = $1 AND {col} = $2 AND promotion_id = $3"),
        args![owner, promotion],
    )
    .await?;
    Ok(())
}

/// Redemptions of `promotion` by checkouts other than `order`.
async fn usage_elsewhere(tx: &Tx, promotion: Uuid, order: Option<Uuid>) -> Result<i64> {
    let row = one(
        tx,
        "SELECT COUNT(*) AS n FROM promotion_redemptions WHERE store_id = $1 AND promotion_id = $2 AND order_id <> $3",
        args![promotion, order.unwrap_or(Uuid::nil())],
    )
    .await?
    .ok_or_else(|| crate::sql::db_err("count returned no row"))?;
    count(&row, "n")
}

async fn exhausted(tx: &Tx, p: &Promotion, purchase: PurchaseRef) -> Result<bool> {
    let Some(limit) = p.usage_limit else {
        return Ok(false);
    };
    if p.usage_count < i64::from(limit) {
        return Ok(false);
    }
    let order = match purchase {
        PurchaseRef::Order(id) => Some(id),
        PurchaseRef::Cart(_) => None,
    };
    Ok(usage_elsewhere(tx, p.id, order).await? >= i64::from(limit))
}

pub async fn promotions(
    tx: &mut Tx,
    purchase: &PromotionPurchase,
) -> Result<Vec<PromotionDiscount>> {
    begin_write(tx).await?;
    let currency = CurrencyCode::parse(&purchase.currency).map_err(money_err)?;
    let (col, owner_id) = owner(purchase.owner);
    let codes = attached(tx, purchase.owner).await?;
    let mut candidates = select(
        tx,
        &format!(
            "(kind = 'automatic' OR id IN (SELECT promotion_id FROM purchase_promotions \
             WHERE store_id = $1 AND {col} = $2 AND code IS NOT NULL))"
        ),
        args![owner_id],
    )
    .await?;
    let mut live = Vec::new();
    for p in candidates.drain(..) {
        if p.state == "active" && !exhausted(tx, &p, purchase.owner).await? {
            live.push(p);
        }
    }
    load_children(tx, &mut live).await?;

    let mut lines = Vec::with_capacity(purchase.lines.len());
    for line in &purchase.lines {
        let base = read_money(&line.amount, currency)?;
        lines.push(Line {
            id: line.id,
            product: line.product_id,
            base,
            remaining: base,
        });
    }
    let mut usable = Vec::new();
    for p in &live {
        if let Some(actionable) = eligible(p, currency, &lines)? {
            usable.push((p, actionable));
        }
    }
    let code_of = |p: &Promotion| codes.get(&p.id).and_then(Option::as_ref);
    let mut out = Vec::new();

    for i in 0..lines.len() {
        let mut best: Option<(&Promotion, &Action, Money)> = None;
        for (p, actionable) in &usable {
            if !actionable.contains(&i) {
                continue;
            }
            for action in &p.actions {
                let ActionSpec::LineItem(calc) = action.spec else {
                    continue;
                };
                let value = calculate(calc, lines[i].base)?;
                if !value.amount.is_zero()
                    && better((value, action.id), best.map(|(_, a, v)| (v, a.id)))
                {
                    best = Some((p, action, value));
                }
            }
        }
        if let Some((p, action, value)) = best {
            lines[i].remaining = lines[i].remaining.checked_sub(value).map_err(money_err)?;
            out.push(discount(
                p,
                action,
                code_of(p),
                AdjustmentTarget::Line(lines[i].id),
                value,
            ));
        }
    }

    let shipping = usable
        .iter()
        .flat_map(|(p, _)| p.actions.iter().map(move |a| (*p, a)))
        .filter(|(_, a)| matches!(a.spec, ActionSpec::FreeShipping))
        .max_by_key(|(_, a)| a.id);
    if let Some((p, action)) = shipping {
        for f in &purchase.fulfillments {
            let cost = read_money(&f.cost, currency)?;
            out.push(discount(
                p,
                action,
                code_of(p),
                AdjustmentTarget::Fulfillment(f.id),
                cost,
            ));
        }
    }

    let mut best: Option<(&Promotion, &Action, Money, &[usize])> = None;
    for (p, actionable) in &usable {
        let base = sum(currency, actionable.iter().map(|&i| lines[i].base))?;
        let remaining = sum(currency, actionable.iter().map(|&i| lines[i].remaining))?;
        for action in &p.actions {
            let ActionSpec::Order(calc) = action.spec else {
                continue;
            };
            let value = min(calculate(calc, base)?, remaining);
            if !value.amount.is_zero()
                && better((value, action.id), best.map(|(_, a, v, _)| (v, a.id)))
            {
                best = Some((p, action, value, actionable));
            }
        }
    }
    if let Some((p, action, value, actionable)) = best {
        let weights: Vec<Decimal> = actionable
            .iter()
            .map(|&i| lines[i].remaining.amount)
            .collect();
        let shares = value.allocate(&weights).map_err(money_err)?;
        for (&i, share) in actionable.iter().zip(shares) {
            if !share.amount.is_zero() {
                out.push(discount(
                    p,
                    action,
                    code_of(p),
                    AdjustmentTarget::Line(lines[i].id),
                    share,
                ));
            }
        }
    }

    let applied: HashSet<Uuid> = out.iter().map(|d| d.promotion_id).collect();
    let mut touched: Vec<Uuid> = codes.keys().chain(applied.iter()).copied().collect();
    touched.sort();
    touched.dedup();
    for promotion in touched {
        // Promotions lock before their attachments, as a delete does.
        match lock(tx, promotion).await {
            Ok(_) => {}
            Err(e) if e.code == "not_found" => {
                return Err(WorkflowError::new(
                    "concurrent_update",
                    "a promotion was deleted",
                ));
            }
            Err(e) => return Err(e),
        }
        let on = applied.contains(&promotion);
        match codes.get(&promotion) {
            Some(Some(code)) => {
                let status = if on { "applied" } else { "pending" };
                attach(tx, purchase.owner, promotion, Some(code.clone()), status).await?;
            }
            _ if on => attach(tx, purchase.owner, promotion, None, "applied").await?,
            _ => detach(tx, purchase.owner, promotion).await?,
        }
    }
    Ok(out)
}

pub async fn apply_code(tx: &mut Tx, purchase: PurchaseRef, code: &str) -> Result<Uuid> {
    begin_write(tx).await?;
    let code = normalize_code(code);
    let missing = || WorkflowError::new("coupon_code_not_found", "coupon code was not found");
    if code.is_empty() || code.contains('\0') {
        return Err(missing());
    }
    let row = one(
        tx,
        "SELECT id FROM promotions WHERE store_id = $1 AND code = $2",
        args![code.clone()],
    )
    .await?
    .ok_or_else(missing)?;
    let promotion = id(&row, "id")?;
    lock(tx, promotion)
        .await
        .map_err(|e| if e.code == "not_found" { missing() } else { e })?;
    let mut found = select(tx, "id = $2 AND code = $3", args![promotion, code.clone()]).await?;
    load_children(tx, &mut found).await?;
    let p = found.pop().ok_or_else(missing)?;
    if p.actions.is_empty() {
        return Err(missing());
    }
    if attached(tx, purchase).await?.contains_key(&promotion) {
        return Ok(promotion);
    }
    if p.state != "active" {
        return Err(WorkflowError::new(
            "coupon_code_expired",
            "coupon code is not active",
        ));
    }
    if exhausted(tx, &p, purchase).await? {
        return Err(WorkflowError::new(
            "coupon_code_max_usage",
            "coupon code is used up",
        ));
    }
    attach(tx, purchase, promotion, Some(code), "pending").await?;
    Ok(promotion)
}

pub async fn remove_code(tx: &mut Tx, purchase: PurchaseRef, code: &str) -> Result<()> {
    let (col, owner) = owner(purchase);
    exec(
        tx,
        &format!(
            "DELETE FROM purchase_promotions WHERE store_id = $1 AND {col} = $2 AND code = $3"
        ),
        args![owner, normalize_code(code)],
    )
    .await?;
    Ok(())
}

pub async fn copy_purchase(tx: &mut Tx, from: PurchaseRef, to: PurchaseRef) -> Result<()> {
    begin_write(tx).await?;
    let (col, source) = owner(from);
    let rows = all(
        tx,
        &format!(
            "SELECT promotion_id, code, status FROM purchase_promotions WHERE store_id = $1 AND {col} = $2 ORDER BY promotion_id"
        ),
        args![source],
    )
    .await?;
    for row in rows {
        let promotion = id(&row, "promotion_id")?;
        match lock(tx, promotion).await {
            Ok(_) => {}
            Err(e) if e.code == "not_found" => continue,
            Err(e) => return Err(e),
        }
        let status: String = get(&row, "status")?;
        attach(tx, to, promotion, get(&row, "code")?, &status).await?;
    }
    Ok(())
}

pub async fn consume(tx: &mut Tx, order: Uuid, promotions: &[Uuid]) -> Result<()> {
    begin_write(tx).await?;
    let mut ids = promotions.to_vec();
    ids.sort();
    ids.dedup();
    for promotion in ids {
        let limit = lock(tx, promotion).await.map_err(|e| {
            if e.code == "not_found" {
                WorkflowError::new("coupon_code_unavailable", "promotion no longer exists")
            } else {
                e
            }
        })?;
        let existing = one(
            tx,
            "SELECT id FROM promotion_redemptions WHERE store_id = $1 AND promotion_id = $2 AND order_id = $3",
            args![promotion, order],
        )
        .await?;
        if existing.is_some() {
            exec(
                tx,
                "UPDATE promotion_redemptions SET status = 'consumed', updated_at = now() \
                 WHERE store_id = $1 AND promotion_id = $2 AND order_id = $3 AND status <> 'consumed'",
                args![promotion, order],
            )
            .await?;
            continue;
        }
        if let Some(limit) = limit
            && usage_elsewhere(tx, promotion, Some(order)).await? >= i64::from(limit)
        {
            return Err(WorkflowError::new(
                "promotion_limit_reached",
                "promotion usage limit is reached",
            ));
        }
        exec(
            tx,
            "INSERT INTO promotion_redemptions (id, store_id, promotion_id, order_id, status, created_at, updated_at) \
             VALUES ($2, $1, $3, $4, 'consumed', now(), now())",
            args![Uuid::now_v7(), promotion, order],
        )
        .await?;
    }
    Ok(())
}

pub async fn release_purchase(tx: &mut Tx, purchase: PurchaseRef) -> Result<()> {
    begin_write(tx).await?;
    let (col, owner) = owner(purchase);
    exec(
        tx,
        &format!("DELETE FROM purchase_promotions WHERE store_id = $1 AND {col} = $2"),
        args![owner],
    )
    .await?;
    if let PurchaseRef::Order(order) = purchase {
        exec(
            tx,
            "DELETE FROM promotion_redemptions WHERE store_id = $1 AND order_id = $2",
            args![order],
        )
        .await?;
    }
    Ok(())
}
