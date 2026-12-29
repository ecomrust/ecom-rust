//! Promotion eligibility, discounts, and redemptions on a purchase.

use std::collections::{HashMap, HashSet};

use ecom_kernel::Tx;
use ecom_kernel::ports::dto::{
    AdjustmentTarget, CopyMaps, PromotionDiscount, PromotionPurchase, PurchaseRef, WorkflowError,
};
use ecom_types::{CurrencyCode, Money, MoneyError, parse_canonical_amount};
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::promotions::{
    Action, ActionSpec, Calc, Promotion, Rule, RuleSpec, Targets, load_children, normalize_code,
    select,
};
use crate::sql::{Result, all, amount, args, begin_write, count, exec, get, id, one};

pub(crate) fn owner(owner: PurchaseRef) -> (&'static str, Uuid) {
    match owner {
        PurchaseRef::Cart(id) => ("cart_id", id),
        PurchaseRef::Order(id) => ("order_id", id),
    }
}

pub(crate) fn money_err(err: MoneyError) -> WorkflowError {
    WorkflowError::new("validation_error", err.to_string())
}

pub(crate) fn read_money(raw: &str, currency: CurrencyCode) -> Result<Money> {
    let value = parse_canonical_amount(raw).map_err(money_err)?.normalize();
    if value.is_sign_negative() && !value.is_zero() {
        return Err(money_err(MoneyError::InvalidAmount));
    }
    Money::new(value, currency)
        .and_then(Money::round)
        .map_err(money_err)
}

pub(crate) fn sum(
    currency: CurrencyCode,
    values: impl IntoIterator<Item = Money>,
) -> Result<Money> {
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

/// Lock promotions in ascending id order, the one order every promotion write follows.
/// Returns the usage limit of each promotion that still exists.
async fn lock_all(tx: &Tx, ids: &[Uuid], exclusive: bool) -> Result<HashMap<Uuid, Option<i32>>> {
    let mut ids = ids.to_vec();
    ids.sort();
    ids.dedup();
    let mode = match (tx.dialect(), exclusive) {
        (ecom_db::Dialect::Sqlite, _) => "",
        (_, true) => " FOR UPDATE",
        (_, false) => " FOR SHARE",
    };
    let mut out = HashMap::new();
    for chunk in ids.chunks(500) {
        let mut q =
            crate::sql::Query::new("SELECT id, usage_limit FROM promotions WHERE store_id = $1");
        let list = q.ids(chunk);
        q.sql
            .push_str(&format!(" AND id IN ({list}) ORDER BY id{mode}"));
        for row in all(tx, &q.sql, q.args).await? {
            out.insert(id(&row, "id")?, get(&row, "usage_limit")?);
        }
    }
    Ok(out)
}

/// Share-lock every promotion an evaluation of `purchase` could touch, plus `extra`.
/// Code changes take the same set, so evaluating after them in one transaction keeps the order.
async fn share_candidates(
    tx: &mut Tx,
    purchase: PurchaseRef,
    extra: Option<Uuid>,
) -> Result<HashMap<Uuid, Option<i32>>> {
    let (col, owner_id) = owner(purchase);
    // A later call in this transaction keeps the set already held, so a promotion that
    // became automatic meanwhile cannot be locked out of order.
    if let Some(held) = tx.shared_promotions(owner_id) {
        let held = held.to_vec();
        if extra.is_none_or(|id| held.contains(&id)) {
            return lock_all(tx, &held, false).await;
        }
        return Err(WorkflowError::new(
            "concurrent_update",
            "apply one code per transaction",
        ));
    }
    let rows = all(
        tx,
        &format!(
            "SELECT id FROM promotions WHERE store_id = $1 AND (kind = 'automatic' OR id IN \
             (SELECT promotion_id FROM purchase_promotions WHERE store_id = $1 AND {col} = $2))"
        ),
        args![owner_id],
    )
    .await?;
    let mut ids = rows
        .iter()
        .map(|r| id(r, "id"))
        .collect::<Result<Vec<_>>>()?;
    ids.extend(extra);
    let locked = lock_all(tx, &ids, false).await?;
    tx.hold_shared_promotions(owner_id, locked.keys().copied().collect());
    Ok(locked)
}

pub async fn is_eligible(tx: &Tx, purchase: &PromotionPurchase, promotion: Uuid) -> Result<bool> {
    let currency = CurrencyCode::parse(&purchase.currency).map_err(money_err)?;
    let mut found = select(tx, "id = $2", args![promotion]).await?;
    load_children(tx, &mut found).await?;
    let Some(p) = found.pop() else {
        return Ok(false);
    };
    let lines = purchase
        .lines
        .iter()
        .map(|line| {
            let base = read_money(&line.amount, currency)?;
            Ok(Line {
                id: line.id,
                product: line.product_id,
                base,
                remaining: base,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    // A free-shipping code waits for a paid delivery rate to be chosen.
    let shipping_only = p
        .actions
        .iter()
        .all(|a| matches!(a.spec, ActionSpec::FreeShipping));
    if shipping_only {
        let mut paid = false;
        for f in &purchase.fulfillments {
            paid |= !read_money(&f.cost, currency)?.amount.is_zero();
        }
        if !paid {
            return Ok(false);
        }
    }
    Ok(p.state == "active" && eligible(&p, currency, &lines)?.is_some())
}

pub async fn promotions(
    tx: &mut Tx,
    purchase: &PromotionPurchase,
) -> Result<Vec<PromotionDiscount>> {
    begin_write(tx).await?;
    let currency = CurrencyCode::parse(&purchase.currency).map_err(money_err)?;
    let (col, owner_id) = owner(purchase.owner);
    let locked = share_candidates(tx, purchase.owner, None).await?;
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
        if locked.contains_key(&p.id)
            && p.state == "active"
            && !exhausted(tx, &p, purchase.owner).await?
        {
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
            if cost.amount.is_zero() {
                continue;
            }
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
        if !locked.contains_key(&promotion) {
            continue;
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
    if !share_candidates(tx, purchase, Some(promotion))
        .await?
        .contains_key(&promotion)
    {
        return Err(missing());
    }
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
    let code = normalize_code(code);
    if code.is_empty() || code.contains('\0') {
        return Ok(());
    }
    begin_write(tx).await?;
    share_candidates(tx, purchase, None).await?;
    let (col, owner) = owner(purchase);
    exec(
        tx,
        &format!(
            "DELETE FROM purchase_promotions WHERE store_id = $1 AND {col} = $2 AND code = $3"
        ),
        args![owner, code],
    )
    .await?;
    Ok(())
}

/// Record a redemption for `order` once. The caller holds the promotion's exclusive lock.
async fn redeem(
    tx: &Tx,
    promotion: Uuid,
    order: Uuid,
    limit: Option<i32>,
    status: &str,
) -> Result<()> {
    let existing = one(
        tx,
        "SELECT status FROM promotion_redemptions WHERE store_id = $1 AND promotion_id = $2 AND order_id = $3",
        args![promotion, order],
    )
    .await?;
    if let Some(row) = existing {
        if status == "consumed" && get::<String>(&row, "status")? != "consumed" {
            exec(
                tx,
                "UPDATE promotion_redemptions SET status = 'consumed', updated_at = now() \
                 WHERE store_id = $1 AND promotion_id = $2 AND order_id = $3",
                args![promotion, order],
            )
            .await?;
        }
        return Ok(());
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
         VALUES ($2, $1, $3, $4, $5, now(), now())",
        args![Uuid::now_v7(), promotion, order, status],
    )
    .await?;
    Ok(())
}

pub async fn copy_purchase(
    tx: &mut Tx,
    from: PurchaseRef,
    to: PurchaseRef,
    maps: &CopyMaps,
) -> Result<()> {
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
    let ids = rows
        .iter()
        .map(|r| id(r, "promotion_id"))
        .collect::<Result<Vec<_>>>()?;
    let order = match to {
        PurchaseRef::Order(order) => Some(order),
        PurchaseRef::Cart(_) => None,
    };
    let wanted: Vec<Uuid> = ids.iter().chain(&maps.promotions).copied().collect();
    let locked = lock_all(tx, &wanted, order.is_some()).await?;
    if let Some(order) = order {
        let mut used = maps.promotions.clone();
        used.sort();
        used.dedup();
        for promotion in used {
            let active = select(tx, "id = $2", args![promotion]).await?;
            if active.first().is_none_or(|p| p.state != "active") {
                return Err(WorkflowError::new(
                    "coupon_code_unavailable",
                    "promotion is no longer active",
                ));
            }
            let limit = *locked.get(&promotion).ok_or_else(|| {
                WorkflowError::new("coupon_code_unavailable", "promotion no longer exists")
            })?;
            redeem(tx, promotion, order, limit, "reserved").await?;
        }
    }
    for (row, promotion) in rows.iter().zip(ids) {
        let Some(&limit) = locked.get(&promotion) else {
            continue;
        };
        let status: String = get(row, "status")?;
        if let Some(order) = order
            && status == "applied"
        {
            redeem(tx, promotion, order, limit, "reserved").await?;
        }
        attach(tx, to, promotion, get(row, "code")?, &status).await?;
    }
    crate::totals::copy(tx, from, to, &maps.lines).await
}

async fn redeemed(tx: &Tx, order: Uuid) -> Result<Vec<Uuid>> {
    all(
        tx,
        "SELECT promotion_id FROM promotion_redemptions WHERE store_id = $1 AND order_id = $2",
        args![order],
    )
    .await?
    .iter()
    .map(|r| id(r, "promotion_id"))
    .collect()
}

pub async fn consume(tx: &mut Tx, order: Uuid, promotions: &[Uuid]) -> Result<()> {
    begin_write(tx).await?;
    let used: HashSet<Uuid> = promotions.iter().copied().collect();
    let mut ids: Vec<Uuid> = used
        .iter()
        .copied()
        .chain(redeemed(tx, order).await?)
        .collect();
    ids.sort();
    ids.dedup();
    let locked = lock_all(tx, &ids, true).await?;
    for promotion in ids {
        if used.contains(&promotion) {
            let limit = *locked.get(&promotion).ok_or_else(|| {
                WorkflowError::new("coupon_code_unavailable", "promotion no longer exists")
            })?;
            redeem(tx, promotion, order, limit, "consumed").await?;
        } else {
            exec(
                tx,
                "DELETE FROM promotion_redemptions WHERE store_id = $1 AND promotion_id = $2 \
                 AND order_id = $3 AND status = 'reserved'",
                args![promotion, order],
            )
            .await?;
        }
    }
    Ok(())
}

pub async fn release_purchase(tx: &mut Tx, purchase: PurchaseRef) -> Result<()> {
    begin_write(tx).await?;
    let (col, owner) = owner(purchase);
    // Freeing usage cannot exceed a limit, and the caller already holds the purchase lock.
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
