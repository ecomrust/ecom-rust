//! Stored discounts, fees, and tax lines of carts and orders.

use std::collections::HashMap;

use ecom_kernel::Tx;
use ecom_kernel::ports::Ports;
use ecom_kernel::ports::dto::{
    AdjustmentTarget, Adjustments, AttachedCode, DiscountLine, FeeLine, PromotionDiscount,
    PromotionPurchase, PurchaseRef, TaxLine, TaxTarget, WorkflowError,
};
use ecom_types::{CurrencyCode, Money, parse_canonical_amount};
use rust_decimal::Decimal;
use sea_orm::QueryResult;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::discounts::{owner, read_money};
use crate::promotions::nullable;
use crate::sql::{
    Arg, Result, all, amount, args, begin_write, db_err, exec, flag, get, id, insert_all, one,
    opt_id, rate, rate_text, ts,
};
use crate::tax::required;
use crate::{MoneyInput, currency_code, parse_money, store_currency};

const SOURCE: &str = "store";
const SURCHARGE: &str = "order_surcharge";
const FEE_KINDS: [&str; 6] = [
    "surcharge",
    "handling",
    "gift_wrap",
    "cod",
    "payment",
    "duty",
];

fn stored(tx: &Tx, row: &QueryResult, col: &str, currency: CurrencyCode) -> Result<Money> {
    crate::sql::money(tx, row, col, currency)?.ok_or_else(|| db_err(format!("{col} is null")))
}

fn row_currency(row: &QueryResult) -> Result<CurrencyCode> {
    currency_code(&get::<String>(row, "currency")?)
}

fn negate(money: Money) -> Money {
    Money {
        amount: -money.amount,
        currency: money.currency,
    }
}

pub(crate) async fn store_discounts(
    tx: &Tx,
    purchase: PurchaseRef,
    currency: &str,
    discounts: &[PromotionDiscount],
) -> Result<()> {
    begin_write(tx).await?;
    let code = currency_code(currency)?;
    let (col, owner_id) = owner(purchase);
    exec(
        tx,
        &format!("DELETE FROM discounts WHERE store_id = $1 AND {col} = $2 AND kind = 'promotion'"),
        args![owner_id],
    )
    .await?;
    let rows = discounts
        .iter()
        .map(|d| {
            let (line, fulfillment) = match d.target {
                AdjustmentTarget::Line(id) => (Some(id), None),
                AdjustmentTarget::Fulfillment(id) => (None, Some(id)),
            };
            let value = d
                .value
                .as_deref()
                .map(|v| {
                    let v = parse_canonical_amount(v)
                        .map_err(db_err)?
                        .round_dp(4)
                        .normalize();
                    Money::new(v, code).map_err(db_err)
                })
                .transpose()?;
            Ok(args![
                Uuid::now_v7(),
                owner_id,
                line,
                fulfillment,
                "promotion",
                d.scope.as_str(),
                d.promotion_id,
                d.promotion_action_id,
                d.label.as_str(),
                &d.code,
                code.as_str(),
                negate(read_money(&d.amount, code)?),
                value,
                &d.value_type,
            ])
        })
        .collect::<Result<Vec<_>>>()?;
    insert_all(
        tx,
        "discounts",
        &format!(
            "id, {col}, line_item_id, fulfillment_id, kind, scope, promotion_id, promotion_action_id, \
             label, code, currency, amount, value, value_type"
        ),
        rows,
    )
    .await
}

/// The store's optional surcharge on every cart.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OrderSurcharge {
    pub label: String,
    pub amount: Money,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderSurchargeInput {
    pub label: String,
    pub amount: MoneyInput,
}

fn fee_amount(field: &'static str, input: &MoneyInput, currency: CurrencyCode) -> Result<Money> {
    if let Some(given) = &input.currency
        && given.trim().to_ascii_uppercase() != currency.as_str()
    {
        return Err(WorkflowError::new(
            "currency_mismatch",
            "fee currency must match",
        ));
    }
    parse_money(&input.amount, currency)
        .ok()
        .filter(|m| m.amount >= Decimal::ZERO)
        .ok_or_else(|| {
            WorkflowError::invalid(
                field,
                "must be a non-negative amount at the currency's decimals",
            )
        })
}

pub async fn order_surcharge(tx: &Tx) -> Result<Option<OrderSurcharge>> {
    let Some(row) = one(
        tx,
        "SELECT label, currency, amount FROM order_surcharges WHERE store_id = $1",
        vec![],
    )
    .await?
    else {
        return Ok(None);
    };
    Ok(Some(OrderSurcharge {
        label: get(&row, "label")?,
        amount: stored(tx, &row, "amount", row_currency(&row)?)?,
    }))
}

pub async fn set_order_surcharge(
    tx: &mut Tx,
    input: Option<OrderSurchargeInput>,
) -> Result<Option<OrderSurcharge>> {
    begin_write(tx).await?;
    let Some(input) = input else {
        exec(
            tx,
            "DELETE FROM order_surcharges WHERE store_id = $1",
            vec![],
        )
        .await?;
        return Ok(None);
    };
    let currency = store_currency(tx).await?;
    let label = required("order_surcharge", Some(&input.label), 255)?;
    let value = fee_amount("order_surcharge", &input.amount, currency)?;
    if value.amount.is_zero() {
        return Err(WorkflowError::invalid(
            "order_surcharge",
            "amount must be above zero",
        ));
    }
    exec(
        tx,
        "INSERT INTO order_surcharges (id, store_id, label, currency, amount, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, now(), now()) ON CONFLICT (store_id) DO UPDATE SET \
         label = excluded.label, currency = excluded.currency, amount = excluded.amount, updated_at = excluded.updated_at",
        args![Uuid::now_v7(), label, currency.as_str(), value],
    )
    .await?;
    order_surcharge(tx).await
}

async fn fee_lines(tx: &Tx, purchase: PurchaseRef) -> Result<Vec<FeeLine>> {
    let (col, owner_id) = owner(purchase);
    all(
        tx,
        &format!("SELECT id, label, currency, amount, taxable, tax_category_id FROM fees WHERE store_id = $1 AND {col} = $2 ORDER BY id"),
        args![owner_id],
    )
    .await?
    .iter()
    .map(|r| {
        Ok(FeeLine {
            id: id(r, "id")?,
            label: get(r, "label")?,
            amount: amount(stored(tx, r, "amount", row_currency(r)?)?),
            taxable: flag(r, "taxable")?,
            tax_category_id: opt_id(r, "tax_category_id")?,
        })
    })
    .collect()
}

pub(crate) async fn fees(tx: &Tx, purchase: &PromotionPurchase) -> Result<Vec<FeeLine>> {
    begin_write(tx).await?;
    let currency = currency_code(&purchase.currency)?;
    let (col, owner_id) = owner(purchase.owner);
    let wanted = order_surcharge(tx)
        .await?
        .filter(|s| s.amount.currency == currency && !purchase.lines.is_empty());
    match wanted {
        Some(s) => {
            exec(
                tx,
                &format!(
                    "INSERT INTO fees (id, store_id, {col}, kind, label, currency, amount, source_plugin, source_key, created_at, updated_at) \
                     VALUES ($2, $1, $3, 'surcharge', $4, $5, $6, '{SOURCE}', '{SURCHARGE}', now(), now()) \
                     ON CONFLICT (store_id, {col}, source_plugin, source_key) WHERE {col} IS NOT NULL AND source_plugin IS NOT NULL \
                     DO UPDATE SET label = excluded.label, currency = excluded.currency, amount = excluded.amount, updated_at = excluded.updated_at"
                ),
                args![Uuid::now_v7(), owner_id, s.label, currency.as_str(), s.amount],
            )
            .await?;
        }
        None => {
            exec(
                tx,
                &format!("DELETE FROM fees WHERE store_id = $1 AND {col} = $2 AND source_plugin = '{SOURCE}'"),
                args![owner_id],
            )
            .await?;
        }
    }
    fee_lines(tx, purchase.owner).await
}

pub(crate) async fn adjustments(tx: &Tx, purchase: PurchaseRef) -> Result<Adjustments> {
    let (col, owner_id) = owner(purchase);
    let discounts = all(
        tx,
        &format!(
            "SELECT id, promotion_id, line_item_id, fulfillment_id, label, code, currency, amount FROM discounts \
             WHERE store_id = $1 AND {col} = $2 ORDER BY id"
        ),
        args![owner_id],
    )
    .await?
    .iter()
    .map(|r| {
        let target = match opt_id(r, "line_item_id")? {
            Some(line) => AdjustmentTarget::Line(line),
            None => AdjustmentTarget::Fulfillment(id(r, "fulfillment_id")?),
        };
        Ok(DiscountLine {
            id: id(r, "id")?,
            promotion_id: opt_id(r, "promotion_id")?,
            target,
            label: get(r, "label")?,
            code: get(r, "code")?,
            amount: amount(negate(stored(tx, r, "amount", row_currency(r)?)?)),
        })
    })
    .collect::<Result<_>>()?;
    let taxes = all(
        tx,
        &format!(
            "SELECT id, line_item_id, fulfillment_id, fee_id, label, rate, currency, amount, included FROM tax_lines \
             WHERE store_id = $1 AND {col} = $2 AND post_sale_id IS NULL ORDER BY id"
        ),
        args![owner_id],
    )
    .await?
    .iter()
    .map(|r| {
        let target = if let Some(line) = opt_id(r, "line_item_id")? {
            TaxTarget::Line(line)
        } else if let Some(f) = opt_id(r, "fulfillment_id")? {
            TaxTarget::Fulfillment(f)
        } else {
            TaxTarget::Fee(id(r, "fee_id")?)
        };
        Ok(TaxLine {
            id: id(r, "id")?,
            target,
            name: get(r, "label")?,
            rate: rate_text(rate(tx, r, "rate")?),
            amount: amount(stored(tx, r, "amount", row_currency(r)?)?),
            included: flag(r, "included")?,
        })
    })
    .collect::<Result<_>>()?;
    Ok(Adjustments {
        discounts,
        fees: fee_lines(tx, purchase).await?,
        taxes,
    })
}

pub(crate) async fn codes(tx: &Tx, purchase: PurchaseRef) -> Result<Vec<AttachedCode>> {
    let (col, owner_id) = owner(purchase);
    all(
        tx,
        &format!(
            "SELECT promotion_id, code, status FROM purchase_promotions \
             WHERE store_id = $1 AND {col} = $2 AND code IS NOT NULL ORDER BY id"
        ),
        args![owner_id],
    )
    .await?
    .iter()
    .map(|r| {
        Ok(AttachedCode {
            promotion_id: id(r, "promotion_id")?,
            code: get(r, "code")?,
            status: get(r, "status")?,
        })
    })
    .collect()
}

pub(crate) async fn clear(tx: &Tx, purchase: PurchaseRef) -> Result<()> {
    begin_write(tx).await?;
    let (col, owner_id) = owner(purchase);
    for table in ["tax_lines", "fees", "discounts"] {
        exec(
            tx,
            &format!("DELETE FROM {table} WHERE store_id = $1 AND {col} = $2"),
            args![owner_id],
        )
        .await?;
    }
    Ok(())
}

/// Copy `from`'s rows onto `to`. A target that already holds rows is a replay and stays as is.
pub(crate) async fn copy(
    tx: &Tx,
    from: PurchaseRef,
    to: PurchaseRef,
    lines: &HashMap<Uuid, Uuid>,
) -> Result<()> {
    let (src, source) = owner(from);
    let (dst, target) = owner(to);
    for table in ["discounts", "fees", "tax_lines"] {
        if one(
            tx,
            &format!("SELECT id FROM {table} WHERE store_id = $1 AND {dst} = $2 LIMIT 1"),
            args![target],
        )
        .await?
        .is_some()
        {
            return Ok(());
        }
    }
    let line_of = |row: &QueryResult| -> Result<Option<Uuid>> {
        opt_id(row, "line_item_id")?
            .map(|line| {
                lines
                    .get(&line)
                    .copied()
                    .ok_or_else(|| db_err("copied line is missing"))
            })
            .transpose()
    };

    let mut rows = Vec::new();
    for r in all(
        tx,
        &format!(
            "SELECT line_item_id, fulfillment_id, kind, scope, promotion_id, promotion_action_id, label, code, \
             currency, amount, value, value_type FROM discounts WHERE store_id = $1 AND {src} = $2 ORDER BY id"
        ),
        args![source],
    )
    .await?
    {
        let c = row_currency(&r)?;
        rows.push(args![
            Uuid::now_v7(),
            target,
            line_of(&r)?,
            opt_id(&r, "fulfillment_id")?,
            get::<String>(&r, "kind")?,
            get::<String>(&r, "scope")?,
            opt_id(&r, "promotion_id")?,
            opt_id(&r, "promotion_action_id")?,
            get::<String>(&r, "label")?,
            get::<Option<String>>(&r, "code")?,
            c.as_str(),
            stored(tx, &r, "amount", c)?,
            crate::sql::money(tx, &r, "value", c)?,
            get::<Option<String>>(&r, "value_type")?,
        ]);
    }
    insert_all(
        tx,
        "discounts",
        &format!(
            "id, {dst}, line_item_id, fulfillment_id, kind, scope, promotion_id, promotion_action_id, \
             label, code, currency, amount, value, value_type"
        ),
        rows,
    )
    .await?;

    let mut fees = HashMap::new();
    let mut rows = Vec::new();
    for r in all(
        tx,
        &format!(
            "SELECT id, line_item_id, fulfillment_id, kind, label, currency, amount, taxable, tax_category_id, \
             source_plugin, source_key FROM fees WHERE store_id = $1 AND {src} = $2 ORDER BY id"
        ),
        args![source],
    )
    .await?
    {
        let c = row_currency(&r)?;
        let copy = Uuid::now_v7();
        fees.insert(id(&r, "id")?, copy);
        rows.push(args![
            copy,
            target,
            line_of(&r)?,
            opt_id(&r, "fulfillment_id")?,
            get::<String>(&r, "kind")?,
            get::<String>(&r, "label")?,
            c.as_str(),
            stored(tx, &r, "amount", c)?,
            flag(&r, "taxable")?,
            opt_id(&r, "tax_category_id")?,
            get::<Option<String>>(&r, "source_plugin")?,
            get::<Option<String>>(&r, "source_key")?,
        ]);
    }
    insert_all(
        tx,
        "fees",
        &format!(
            "id, {dst}, line_item_id, fulfillment_id, kind, label, currency, amount, taxable, tax_category_id, source_plugin, source_key"
        ),
        rows,
    )
    .await?;

    let mut rows = Vec::new();
    for r in all(
        tx,
        &format!(
            "SELECT target_type, line_item_id, fulfillment_id, fee_id, tax_rate_id, currency, amount, rate, label, \
             included, taxability_reason, country_code, state_code, provider FROM tax_lines \
             WHERE store_id = $1 AND {src} = $2 AND post_sale_id IS NULL ORDER BY id"
        ),
        args![source],
    )
    .await?
    {
        let c = row_currency(&r)?;
        let fee = opt_id(&r, "fee_id")?
            .map(|f| fees.get(&f).copied().ok_or_else(|| db_err("copied fee is missing")))
            .transpose()?;
        rows.push(args![
            Uuid::now_v7(),
            target,
            get::<String>(&r, "target_type")?,
            line_of(&r)?,
            opt_id(&r, "fulfillment_id")?,
            fee,
            opt_id(&r, "tax_rate_id")?,
            c.as_str(),
            stored(tx, &r, "amount", c)?,
            Arg::Rate(rate(tx, &r, "rate")?),
            get::<String>(&r, "label")?,
            flag(&r, "included")?,
            get::<String>(&r, "taxability_reason")?,
            get::<Option<String>>(&r, "country_code")?,
            get::<Option<String>>(&r, "state_code")?,
            get::<String>(&r, "provider")?,
        ]);
    }
    insert_all(
        tx,
        "tax_lines",
        &format!(
            "id, {dst}, target_type, line_item_id, fulfillment_id, fee_id, tax_rate_id, currency, amount, rate, \
             label, included, taxability_reason, country_code, state_code, provider"
        ),
        rows,
    )
    .await
}

/// A fee on an order as staff see it.
#[derive(Clone, Debug, Serialize)]
pub struct Fee {
    pub id: Uuid,
    pub order_id: Uuid,
    pub kind: String,
    pub label: String,
    pub amount: Money,
    pub taxable: bool,
    pub tax_category_id: Option<Uuid>,
    pub source_plugin: Option<String>,
    pub source_key: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeeInput {
    pub label: Option<String>,
    pub amount: Option<MoneyInput>,
    pub kind: Option<String>,
    pub taxable: Option<bool>,
    #[serde(default, deserialize_with = "nullable")]
    pub tax_category_id: Option<Option<Uuid>>,
}

fn fee_columns(tx: &Tx) -> String {
    format!(
        "id, order_id, kind, label, currency, amount, taxable, tax_category_id, source_plugin, source_key, {}, {}",
        ts(tx, "created_at"),
        ts(tx, "updated_at")
    )
}

fn read_fee(tx: &Tx, r: &QueryResult) -> Result<Fee> {
    Ok(Fee {
        id: id(r, "id")?,
        order_id: id(r, "order_id")?,
        kind: get(r, "kind")?,
        label: get(r, "label")?,
        amount: stored(tx, r, "amount", row_currency(r)?)?,
        taxable: flag(r, "taxable")?,
        tax_category_id: opt_id(r, "tax_category_id")?,
        source_plugin: get(r, "source_plugin")?,
        source_key: get(r, "source_key")?,
        created_at: get(r, "created_at")?,
        updated_at: get(r, "updated_at")?,
    })
}

pub async fn list_fees(tx: &Tx, order: Uuid) -> Result<Vec<Fee>> {
    all(
        tx,
        &format!(
            "SELECT {} FROM fees WHERE store_id = $1 AND order_id = $2 ORDER BY id",
            fee_columns(tx)
        ),
        args![order],
    )
    .await?
    .iter()
    .map(|r| read_fee(tx, r))
    .collect()
}

pub async fn get_fee(tx: &Tx, order: Uuid, fee: Uuid) -> Result<Fee> {
    let row = one(
        tx,
        &format!(
            "SELECT {} FROM fees WHERE store_id = $1 AND order_id = $2 AND id = $3",
            fee_columns(tx)
        ),
        args![order, fee],
    )
    .await?
    .ok_or_else(|| WorkflowError::new("not_found", "fee was not found"))?;
    read_fee(tx, &row)
}

async fn lock_placed(tx: &mut Tx, ports: &Ports, order: Uuid) -> Result<CurrencyCode> {
    let state = ports.order.lock(tx, order).await?;
    if state.status != "placed" {
        return Err(WorkflowError::new(
            "not_editable",
            "fees change only on placed orders",
        ));
    }
    currency_code(&ports.order.order(tx, order).await?.currency)
}

fn editable(fee: &Fee) -> Result<()> {
    if fee.source_plugin.is_some() {
        return Err(WorkflowError::new(
            "plugin_fee_not_editable",
            "this fee was added automatically",
        ));
    }
    Ok(())
}

async fn save_fee(
    tx: &mut Tx,
    ports: &Ports,
    mut fee: Fee,
    input: FeeInput,
    create: bool,
) -> Result<Fee> {
    let currency = fee.amount.currency;
    if create || input.label.is_some() {
        fee.label = required("label", input.label.as_deref(), 255)?;
    }
    match &input.amount {
        Some(value) => fee.amount = fee_amount("amount", value, currency)?,
        None if create => return Err(WorkflowError::invalid("amount", "is required")),
        None => {}
    }
    if let Some(kind) = input.kind {
        let kind = kind.trim();
        if !FEE_KINDS.contains(&kind) {
            return Err(WorkflowError::invalid("kind", "is not a fee kind"));
        }
        if create && kind == "duty" {
            fee.taxable = false;
        }
        fee.kind = kind.into();
    }
    if let Some(taxable) = input.taxable {
        fee.taxable = taxable;
    }
    if let Some(category) = input.tax_category_id {
        if let Some(category) = category {
            crate::tax::require_tax_category(tx, category).await?;
        }
        fee.tax_category_id = category;
    }
    let sql = if create {
        "INSERT INTO fees (id, store_id, order_id, kind, label, currency, amount, taxable, tax_category_id, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, $7, $8, $9, now(), now())"
    } else {
        "UPDATE fees SET kind = $4, label = $5, currency = $6, amount = $7, taxable = $8, tax_category_id = $9, updated_at = now() \
         WHERE store_id = $1 AND id = $2 AND order_id = $3"
    };
    exec(
        tx,
        sql,
        args![
            fee.id,
            fee.order_id,
            fee.kind,
            fee.label,
            currency.as_str(),
            fee.amount,
            fee.taxable,
            fee.tax_category_id
        ],
    )
    .await?;
    ports.order.resum(tx, ports, fee.order_id).await?;
    get_fee(tx, fee.order_id, fee.id).await
}

pub async fn create_fee(tx: &mut Tx, ports: &Ports, order: Uuid, input: FeeInput) -> Result<Fee> {
    let currency = lock_placed(tx, ports, order).await?;
    let blank = Fee {
        id: Uuid::now_v7(),
        order_id: order,
        kind: "surcharge".into(),
        label: String::new(),
        amount: Money::zero(currency),
        taxable: true,
        tax_category_id: None,
        source_plugin: None,
        source_key: None,
        created_at: String::new(),
        updated_at: String::new(),
    };
    save_fee(tx, ports, blank, input, true).await
}

pub async fn update_fee(
    tx: &mut Tx,
    ports: &Ports,
    order: Uuid,
    fee: Uuid,
    input: FeeInput,
) -> Result<Fee> {
    lock_placed(tx, ports, order).await?;
    let current = get_fee(tx, order, fee).await?;
    editable(&current)?;
    save_fee(tx, ports, current, input, false).await
}

pub async fn destroy_fee(tx: &mut Tx, ports: &Ports, order: Uuid, fee: Uuid) -> Result<()> {
    lock_placed(tx, ports, order).await?;
    editable(&get_fee(tx, order, fee).await?)?;
    exec(
        tx,
        "DELETE FROM tax_lines WHERE store_id = $1 AND order_id = $2 AND fee_id = $3",
        args![order, fee],
    )
    .await?;
    exec(
        tx,
        "DELETE FROM fees WHERE store_id = $1 AND order_id = $2 AND id = $3",
        args![order, fee],
    )
    .await?;
    ports.order.resum(tx, ports, order).await
}
