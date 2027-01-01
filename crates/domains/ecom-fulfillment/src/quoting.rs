//! Cart delivery quotes and the rates stored for them.

use std::time::{SystemTime, UNIX_EPOCH};

use ecom_kernel::ports::dto::{
    DeliveryPlan, DeliveryRateView, FulfillmentView, Parcel, PurchaseView, RateQuote, Requirement,
    StockLine, WorkflowError,
};
use ecom_kernel::{ProviderCall, TenantContext, Tx};
use ecom_types::{CurrencyCode, Money};
use rust_decimal::Decimal;
use sea_orm::QueryResult;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::Fulfillment;
use crate::calculator::{Load, compute};
use crate::config::{self, Method};
use crate::sql::{self, Result, all, exec, one};

struct Line {
    id: Uuid,
    variant_id: Uuid,
    quantity: i32,
    price: Decimal,
}

struct Address {
    line1: String,
    city: String,
    region: Option<String>,
    postal_code: Option<String>,
    country: String,
}

/// Everything a quote depends on.
struct Inputs {
    cart: Uuid,
    currency: CurrencyCode,
    address: Option<Address>,
    /// Physical lines.
    lines: Vec<Line>,
    digital: Option<(Method, Money)>,
    downloads: Vec<Uuid>,
    method: Option<Uuid>,
    /// The pickup location the shopper chose.
    pickup: Option<Uuid>,
    location: Option<Uuid>,
    profile: Option<Uuid>,
    offers: Vec<(Method, Money)>,
    fingerprint: String,
    stored: Option<String>,
    today: i64,
}

impl Inputs {
    /// Whether there is something to deliver and somewhere to deliver it.
    fn quotable(&self) -> bool {
        !self.lines.is_empty() && (self.pickup.is_some() || self.address.is_some())
    }
}

fn fits_total(item_total: Decimal, cost: Money) -> bool {
    item_total
        .checked_add(cost.amount)
        .is_some_and(|total| Money::new(total, cost.currency).is_ok())
}

async fn inputs(tx: &Tx, cart: Uuid) -> Result<Inputs> {
    let row = one(
        tx,
        "SELECT currency, ship_address_id, preferred_stock_location_id, delivery_quote_fingerprint, \
         (SELECT m.id FROM delivery_methods m WHERE m.store_id = carts.store_id AND m.id = carts.delivery_method_id \
           AND m.fulfillment_type <> 'digital') AS delivery_method_id \
         FROM carts WHERE store_id = $1 AND id = $2",
        vec![cart.into()],
    )
    .await?
    .ok_or_else(|| WorkflowError::new("not_found", "cart was not found"))?;
    let currency = CurrencyCode::parse(&sql::text(&row, "currency")?).map_err(sql::db_err)?;
    let address_id = sql::opt_id(&row, "ship_address_id")?;
    let preferred = sql::opt_id(&row, "preferred_stock_location_id")?;
    let stored = sql::opt_text(&row, "delivery_quote_fingerprint")?;
    let method = sql::opt_id(&row, "delivery_method_id")?;

    let address = match address_id {
        Some(id) => one(
            tx,
            "SELECT address1, city, state_code, postal_code, country_code FROM addresses \
             WHERE store_id = $1 AND id = $2",
            vec![id.into()],
        )
        .await?
        .map(|row| -> Result<Address> {
            let opt =
                |col| Ok::<_, WorkflowError>(sql::opt_text(&row, col)?.filter(|v| !v.is_empty()));
            Ok(Address {
                line1: opt("address1")?.unwrap_or_default(),
                city: sql::text(&row, "city")?,
                region: opt("state_code")?,
                postal_code: opt("postal_code")?,
                country: sql::text(&row, "country_code")?.trim().to_ascii_uppercase(),
            })
        })
        .transpose()?,
        None => None,
    };
    let (mut lines, mut downloads) = (Vec::new(), Vec::new());
    for row in all(
        tx,
        "SELECT l.id, l.variant_id, l.quantity, l.price, COALESCE(d.kind, 'shipping') AS kind FROM line_items l \
         LEFT JOIN products p ON p.store_id = l.store_id AND p.id = l.product_id \
         LEFT JOIN delivery_profiles d ON d.store_id = p.store_id AND d.id = p.delivery_profile_id \
         WHERE l.store_id = $1 AND l.cart_id = $2 ORDER BY l.id",
        vec![cart.into()],
    )
    .await?
    {
        let line = Line {
            id: sql::id(&row, "id")?,
            variant_id: sql::id(&row, "variant_id")?,
            quantity: sql::int(&row, "quantity")?,
            price: sql::money(tx, &row, "price")?,
        };
        if sql::text(&row, "kind")? == "digital" { downloads.push(line) } else { lines.push(line) }
    }
    let digital = if downloads.is_empty() {
        None
    } else {
        let load = Load {
            currency,
            quantity: downloads.iter().map(|l| i64::from(l.quantity)).sum(),
            item_total: downloads.iter().map(|l| l.price * Decimal::from(l.quantity)).sum(),
            digital: true,
        };
        config::methods(tx)
            .await?
            .into_iter()
            .find(|m| m.active && m.fulfillment_type == "digital")
            .and_then(|m| compute(&m.calculator_kind, &m.calculator_config, load).map(|cost| (m, cost)))
    };

    let locations = all(
        tx,
        "SELECT id FROM stock_locations WHERE store_id = $1 AND active AND deleted_at IS NULL \
         ORDER BY is_default DESC, id",
        vec![],
    )
    .await?
    .iter()
    .map(|row| sql::id(row, "id"))
    .collect::<Result<Vec<_>>>()?;
    let pickup = preferred;
    let location = preferred
        .filter(|id| locations.contains(id))
        .or_else(|| locations.first().copied());
    let profile = config::shipping_profile(tx).await?;

    let mut offers = Vec::new();
    let load = Load {
        currency,
        quantity: lines.iter().map(|l| i64::from(l.quantity)).sum(),
        item_total: lines
            .iter()
            .map(|l| l.price * Decimal::from(l.quantity))
            .sum(),
        digital: false,
    };
    if let Some(at) = pickup.filter(|_| !lines.is_empty()) {
        let open = crate::pickup::open_locations(tx).await?.iter().any(|l| l.id == at);
        for method in config::storefront_methods(tx, Some("pickup")).await? {
            if !open || !method.stock_location_ids.contains(&at) {
                continue;
            }
            if let Some(cost) = compute(&method.calculator_kind, &method.calculator_config, load)
                && fits_total(load.item_total, cost)
            {
                offers.push((method, cost));
            }
        }
    } else if let Some(address) = address.as_ref().filter(|_| !lines.is_empty()) {
        let zones = config::zones(tx).await?;
        for method in config::methods(tx).await? {
            let serves = method.active
                && method.storefront_visible
                && method.fulfillment_type == "shipping"
                && (method.delivery_profile_id.is_none() || method.delivery_profile_id == profile)
                && method.delivery_zone_id.is_none_or(|zone| {
                    zones
                        .iter()
                        .any(|z| z.id == zone && z.members.contains(&address.country))
                });
            if !serves {
                continue;
            }
            if let Some(cost) = compute(&method.calculator_kind, &method.calculator_config, load)
                && fits_total(load.item_total, cost)
            {
                offers.push((method, cost));
            }
        }
    }

    let mut hash = Sha256::new();
    let mut put = |part: String| {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    };
    put(currency.to_string());
    put(format!("{address_id:?}{location:?}{profile:?}"));
    if let Some(at) = pickup {
        put(format!("pickup:{at}"));
    }
    for line in &lines {
        put(format!(
            "{}:{}:{}",
            line.id,
            line.quantity,
            line.price.normalize()
        ));
    }
    if let Some((method, cost)) = &digital {
        put(format!("digital:{}:{}", method.id, cost.amount.normalize()));
        for line in &downloads {
            put(format!("{}:{}", line.id, line.quantity));
        }
    }
    if digital.is_none() {
        for line in &downloads {
            put(format!("download:{}", line.id));
        }
    }
    for (method, cost) in &offers {
        put(format!(
            "{}:{}:{}:{:?}",
            method.id,
            method.name,
            cost.amount.normalize(),
            method.transit_max
        ));
    }
    let today = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_secs() / 86_400) as i64)
        .unwrap_or_default();
    // Estimated delivery dates move with the calendar.
    if offers
        .iter()
        .any(|(method, _)| method.transit_max.is_some())
    {
        put(today.to_string());
    }
    let fingerprint = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok(Inputs {
        cart,
        currency,
        address,
        lines,
        digital,
        downloads: downloads.iter().map(|l| l.id).collect(),
        method,
        pickup,
        location,
        profile,
        offers,
        fingerprint,
        stored,
        today,
    })
}

fn wire(money: Money) -> Value {
    json!({ "amount": sql::money_amount(money), "currency": money.currency.as_str() })
}

fn parcel_json(inputs: &Inputs, address: &Address) -> Value {
    let items: Vec<Value> = inputs
        .lines
        .iter()
        .map(|line| {
            json!({
                "line_item_id": line.id,
                "variant_id": line.variant_id,
                "quantity": line.quantity,
                "value": {
                    "amount": sql::money_amount(Money {
                        amount: line.price * Decimal::from(line.quantity),
                        currency: inputs.currency,
                    }),
                    "currency": inputs.currency.as_str(),
                },
            })
        })
        .collect();
    json!({
        "key": inputs.cart,
        "stock_location_id": inputs.location.unwrap_or_default(),
        "origin": { "line1": "", "city": "", "country": "" },
        "destination": {
            "line1": address.line1,
            "city": address.city,
            "region": address.region,
            "postal_code": address.postal_code,
            "country": address.country,
        },
        "items": items,
        "currency": inputs.currency.as_str(),
    })
}

/// Asks the delivery rate provider to price each offer. Falls back to the calculator amounts.
async fn estimates(
    f: &Fulfillment,
    tenant: &TenantContext,
    inputs: &Inputs,
    address: &Address,
) -> Vec<Money> {
    let fallback = || inputs.offers.iter().map(|(_, cost)| *cost).collect();
    let warn = |reason: &str| {
        tracing::warn!(
            store_id = %tenant.store_id(),
            cart_id = %inputs.cart,
            reason,
            "delivery rate provider failed; using calculator amounts"
        );
    };
    let Some(info) = f.plugins.provider_info("delivery_rate", "internal").await else {
        warn("provider is not installed");
        return fallback();
    };
    if !info
        .features
        .iter()
        .any(|feature| feature == "uses_calculator")
    {
        warn("provider does not use calculators");
        return fallback();
    }
    let parcel = parcel_json(inputs, address);
    let payload: Vec<Value> = inputs
        .offers
        .iter()
        .map(|(_, cost)| json!({ "parcel": parcel, "calculator_amount": wire(*cost) }))
        .collect();
    let call = ProviderCall {
        contract: "delivery_rate".into(),
        provider: format!("{}:{}", info.plugin_id, info.key),
        owner_id: Some(inputs.cart.to_string()),
        config: json!({}),
        operation: "estimates".into(),
        idempotency_key: inputs.fingerprint.clone(),
        payload: Value::Array(payload),
    };
    let answers = match f.plugins.invoke_provider(tenant, call).await {
        Ok(Value::Array(answers)) if answers.len() == inputs.offers.len() => answers,
        Ok(_) => {
            warn("provider answered with the wrong number of estimates");
            return fallback();
        }
        Err(err) => {
            warn(&err.to_string());
            return fallback();
        }
    };
    let item_total: Decimal = inputs
        .lines
        .iter()
        .map(|l| l.price * Decimal::from(l.quantity))
        .sum();
    answers
        .iter()
        .zip(&inputs.offers)
        .map(|(answer, (_, cost))| {
            let quoted = &answer[0]["cost"];
            quoted["amount"]
                .as_str()
                .filter(|_| quoted["currency"] == inputs.currency.as_str())
                .and_then(|amount| crate::calculator::parse(amount, inputs.currency))
                .filter(|money| fits_total(item_total, *money))
                .unwrap_or_else(|| {
                    warn("provider returned an unusable estimate");
                    *cost
                })
        })
        .collect()
}

/// The date `days` weekdays after `today`, both counted from 1970-01-01.
fn business_days_after(today: i64, days: i32) -> String {
    let mut day = today;
    let mut left = days;
    while left > 0 {
        day += 1;
        // 1970-01-01 was a Thursday.
        if (day + 3).rem_euclid(7) < 5 {
            left -= 1;
        }
    }
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

pub(crate) async fn quote(
    f: &Fulfillment,
    tenant: &TenantContext,
    purchase: &PurchaseView,
) -> Result<DeliveryPlan> {
    let tx = f.db.begin_read(tenant).await.map_err(sql::db_err)?;
    let mut inputs = inputs(&tx, purchase.id).await?;
    tx.commit().await.map_err(sql::db_err)?;
    if inputs.profile.is_none() {
        let mut tx = f.db.begin(tenant).await.map_err(sql::db_err)?;
        config::profiles(&mut tx).await?;
        inputs = self::inputs(&tx, purchase.id).await?;
        tx.commit().await.map_err(sql::db_err)?;
    }

    let mut plan = DeliveryPlan {
        fingerprint: inputs.fingerprint.clone(),
        ..DeliveryPlan::default()
    };
    let digital = inputs.digital.as_ref().map(|(method, cost)| Parcel {
        stock_location_id: inputs.location,
        delivery_profile_id: method.delivery_profile_id,
        fulfillment_type: "digital".into(),
        currency: inputs.currency.to_string(),
        rates: vec![RateQuote {
            delivery_method_id: method.id,
            name: method.name.clone(),
            cost: sql::amount(cost.amount),
            estimated_delivery_date: None,
        }],
    });
    if !inputs.quotable() {
        plan.parcels.extend(digital);
        return Ok(plan);
    }
    if inputs.offers.is_empty() {
        plan.undeliverable = inputs.lines.iter().map(|l| l.id).collect();
        plan.parcels.extend(digital);
        return Ok(plan);
    }
    let costs = match inputs.address.as_ref().filter(|_| inputs.pickup.is_none()) {
        Some(address) => estimates(f, tenant, &inputs, address).await,
        None => inputs.offers.iter().map(|(_, cost)| *cost).collect(),
    };
    let today = inputs.today;
    let mut rates: Vec<(Decimal, RateQuote)> = inputs
        .offers
        .iter()
        .zip(costs)
        .map(|((method, _), cost)| {
            (
                cost.amount,
                RateQuote {
                    delivery_method_id: method.id,
                    name: method.name.clone(),
                    cost: sql::amount(cost.amount),
                    estimated_delivery_date: method
                        .transit_max
                        .map(|d| business_days_after(today, d)),
                },
            )
        })
        .collect();
    rates.sort_by_key(|(cost, _)| *cost);
    plan.parcels.push(Parcel {
        stock_location_id: inputs.location,
        delivery_profile_id: inputs.profile,
        fulfillment_type: if inputs.pickup.is_some() { "pickup" } else { "shipping" }.into(),
        currency: inputs.currency.to_string(),
        rates: rates.into_iter().map(|(_, rate)| rate).collect(),
    });
    plan.parcels.extend(digital);
    Ok(plan)
}

pub(crate) async fn is_stale(tx: &Tx, cart: Uuid) -> Result<bool> {
    let inputs = inputs(tx, cart).await?;
    if inputs.stored.is_none() && inputs.digital.is_none() && !inputs.quotable() {
        return Ok(!fulfillments(tx, cart).await?.is_empty());
    }
    Ok(inputs.stored.as_deref() != Some(inputs.fingerprint.as_str()))
}

pub(crate) async fn require_method(tx: &Tx, cart: Uuid, method: Uuid) -> Result<()> {
    let offered = config::storefront_methods(tx, None).await?;
    let Some(chosen) = offered.iter().find(|m| m.id == method) else {
        return Err(WorkflowError::new(
            "delivery_method_required",
            "delivery method is unavailable",
        ));
    };
    let inputs = inputs(tx, cart).await?;
    // Before there is an address and something to ship, the choice is only remembered.
    if !inputs.quotable() || (chosen.fulfillment_type == "pickup" && inputs.pickup.is_none()) {
        return Ok(());
    }
    if inputs.offers.iter().any(|(m, _)| m.id == method) {
        Ok(())
    } else {
        Err(WorkflowError::new(
            "delivery_unavailable",
            "delivery method does not serve this cart",
        ))
    }
}

fn rate_view(tx: &Tx, row: &QueryResult) -> Result<DeliveryRateView> {
    Ok(DeliveryRateView {
        id: sql::id(row, "id")?,
        delivery_method_id: sql::id(row, "delivery_method_id")?,
        name: sql::text(row, "name")?,
        cost: sql::amount(sql::money(tx, row, "cost")?),
        selected: sql::flag(row, "selected")?,
        estimated_delivery_date: sql::opt_text(row, "estimated_delivery_date")?,
    })
}

pub(crate) async fn fulfillments(tx: &Tx, owner: Uuid) -> Result<Vec<FulfillmentView>> {
    let rows = all(
        tx,
        "SELECT id, fulfillment_id, delivery_method_id, name, cost, currency, selected, estimated_delivery_date, \
         fulfillment_type FROM delivery_rates WHERE store_id = $1 AND (cart_id = $2 OR order_id = $2) \
         ORDER BY fulfillment_id, cost, name, id",
        vec![owner.into()],
    )
    .await?;
    let mut out: Vec<FulfillmentView> = Vec::new();
    for row in &rows {
        let id = sql::id(row, "fulfillment_id")?;
        let rate = rate_view(tx, row)?;
        let kind = sql::text(row, "fulfillment_type")?;
        if out.last().is_none_or(|f| f.id != id) {
            out.push(FulfillmentView {
                id,
                fulfillment_type: kind.clone(),
                currency: sql::text(row, "currency")?,
                cost: "0.00".into(),
                selected_delivery_rate_id: None,
                delivery_rates: Vec::new(),
            });
        }
        let view = out.last_mut().expect("fulfillment");
        if rate.selected {
            view.fulfillment_type = kind;
            view.cost = rate.cost.clone();
            view.selected_delivery_rate_id = Some(rate.id);
        }
        view.delivery_rates.push(rate);
    }
    out.sort_by_key(|f| f.fulfillment_type == "digital");
    Ok(out)
}

pub(crate) async fn plan(
    tx: &mut Tx,
    cart: Uuid,
    plan: &DeliveryPlan,
    method: Option<Uuid>,
) -> Result<Option<DeliveryRateView>> {
    let inputs = inputs(tx, cart).await?;
    if inputs.fingerprint != plan.fingerprint {
        return Err(WorkflowError::new(
            "stale_object",
            "delivery quote is out of date",
        ));
    }
    // Reuse ids so a shopper's open choice survives a requote.
    let before = fulfillments(tx, cart).await?;
    exec(
        tx,
        "DELETE FROM delivery_rates WHERE store_id = $1 AND cart_id = $2",
        vec![cart.into()],
    )
    .await?;
    let (mut chosen, mut download) = (None, None);
    let meta = json!({ "lines": inputs.downloads });
    for parcel in &plan.parcels {
        let digital = parcel.fulfillment_type == "digital";
        let previous = before.iter().find(|f| (f.fulfillment_type == "digital") == digital);
        let fulfillment = previous.map_or_else(Uuid::now_v7, |f| f.id);
        for rate in &parcel.rates {
            let id = previous
                .and_then(|f| {
                    f.delivery_rates
                        .iter()
                        .find(|r| r.delivery_method_id == rate.delivery_method_id)
                })
                .map_or_else(Uuid::now_v7, |r| r.id);
            let cost = ecom_types::parse_canonical_amount(&rate.cost).map_err(sql::db_err)?;
            let selected = digital || method == Some(rate.delivery_method_id);
            exec(
                tx,
                "INSERT INTO delivery_rates (id, store_id, cart_id, fulfillment_id, stock_location_id, \
                 delivery_profile_id, delivery_method_id, name, cost, currency, selected, \
                 estimated_delivery_date, fulfillment_type, metadata, created_at, updated_at) \
                 VALUES ($2, $1, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, now(), now())",
                vec![
                    id.into(),
                    cart.into(),
                    fulfillment.into(),
                    parcel.stock_location_id.into(),
                    parcel.delivery_profile_id.into(),
                    rate.delivery_method_id.into(),
                    rate.name.as_str().into(),
                    cost.into(),
                    parcel.currency.as_str().into(),
                    selected.into(),
                    rate.estimated_delivery_date.clone().into(),
                    parcel.fulfillment_type.as_str().into(),
                    (&meta).into(),
                ],
            )
            .await?;
            if selected {
                let view = Some(DeliveryRateView {
                    id,
                    delivery_method_id: rate.delivery_method_id,
                    name: rate.name.clone(),
                    cost: rate.cost.clone(),
                    selected,
                    estimated_delivery_date: rate.estimated_delivery_date.clone(),
                });
                if digital { download = view } else { chosen = view }
            }
        }
    }
    exec(
        tx,
        "UPDATE carts SET delivery_quote_fingerprint = $3 WHERE store_id = $1 AND id = $2",
        vec![cart.into(), plan.fingerprint.as_str().into()],
    )
    .await?;
    // A cart with nothing to ship is delivered by its digital method.
    Ok(if inputs.lines.is_empty() { download } else { chosen })
}

pub(crate) async fn select_rate(
    tx: &mut Tx,
    cart: Uuid,
    fulfillment: Uuid,
    rate: Uuid,
) -> Result<DeliveryRateView> {
    let view = fulfillments(tx, cart)
        .await?
        .into_iter()
        .find(|f| f.id == fulfillment)
        .ok_or_else(|| WorkflowError::new("not_found", "fulfillment was not found"))?;
    if view.fulfillment_type == "digital" {
        return Err(WorkflowError::new("rate_not_on_fulfillment", "digital delivery is fixed"));
    }
    let mut chosen = view
        .delivery_rates
        .into_iter()
        .find(|r| r.id == rate)
        .ok_or_else(|| {
            WorkflowError::new("rate_not_on_fulfillment", "rate is not on this fulfillment")
        })?;
    if is_stale(tx, cart).await? {
        return Err(WorkflowError::new(
            "delivery_unavailable",
            "delivery options changed",
        ));
    }
    exec(
        tx,
        "UPDATE delivery_rates SET selected = $3, updated_at = now() \
         WHERE store_id = $1 AND cart_id = $2 AND fulfillment_id = $4 AND selected",
        vec![cart.into(), false.into(), fulfillment.into()],
    )
    .await?;
    exec(
        tx,
        "UPDATE delivery_rates SET selected = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
        vec![rate.into(), true.into()],
    )
    .await?;
    chosen.selected = true;
    Ok(chosen)
}

pub(crate) async fn requirements(tx: &Tx, cart: Uuid) -> Result<Vec<Requirement>> {
    let inputs = inputs(tx, cart).await?;
    let need = |code: &str| Requirement { code: code.into() };
    let stale = inputs.stored.as_deref() != Some(inputs.fingerprint.as_str());
    if inputs.lines.is_empty() {
        return Ok(if inputs.digital.is_some() && stale { vec![need("delivery_unavailable")] } else { Vec::new() });
    }
    if inputs.pickup.is_none()
        && let Some(method) = inputs.method
        && one(tx, "SELECT id FROM delivery_methods WHERE store_id = $1 AND id = $2 AND fulfillment_type = 'pickup'", vec![method.into()]).await?.is_some()
    {
        return Ok(vec![need("pickup_location_required")]);
    }
    if !inputs.quotable() {
        let mut out = vec![need("ship_address_required")];
        if inputs.method.is_none() {
            out.push(need("delivery_method_required"));
        }
        return Ok(out);
    }
    let code = if inputs.offers.is_empty() || stale {
        "delivery_unavailable"
    } else if fulfillments(tx, cart)
            .await?
            .iter()
            .any(|f| f.selected_delivery_rate_id.is_none())
    {
        "delivery_method_required"
    } else {
        return Ok(Vec::new());
    };
    Ok(vec![need(code)])
}

/// The cart lines a stored quote delivered digitally, or `None` without a snapshot.
pub(crate) async fn quoted_downloads(tx: &Tx, owner: Uuid) -> Result<Option<Vec<Uuid>>> {
    let Some(row) = one(
        tx,
        "SELECT metadata::text AS metadata FROM delivery_rates WHERE store_id = $1 \
         AND (cart_id = $2 OR order_id = $2) LIMIT 1",
        vec![owner.into()],
    )
    .await?
    else {
        return Ok(None);
    };
    let meta = sql::json(&row, "metadata")?;
    Ok(serde_json::from_value(meta["lines"].clone()).ok())
}

/// Whether the stored quote delivers every line of the cart to a known place.
pub(crate) async fn keeps_quote(tx: &Tx, cart: Uuid) -> Result<bool> {
    let Some(row) = one(
        tx,
        "SELECT ship_address_id, preferred_stock_location_id, delivery_method_id, \
         (SELECT o.id FROM orders o WHERE o.store_id = $1 AND o.cart_id = $2 LIMIT 1) AS draft \
         FROM carts WHERE store_id = $1 AND id = $2",
        vec![cart.into()],
    )
    .await?
    else {
        return Ok(false);
    };
    if sql::opt_id(&row, "delivery_method_id")?.is_none() {
        return Ok(false);
    }
    let owner = sql::opt_id(&row, "draft")?.unwrap_or(cart);
    let views = fulfillments(tx, owner).await?;
    if views.is_empty() || views.iter().any(|f| f.selected_delivery_rate_id.is_none()) {
        return Ok(false);
    }
    match views
        .iter()
        .find(|f| f.fulfillment_type != "digital")
        .map(|f| f.fulfillment_type.as_str())
    {
        Some("shipping") => Ok(sql::opt_id(&row, "ship_address_id")?.is_some()),
        Some("pickup") => Ok(sql::opt_id(&row, "preferred_stock_location_id")?.is_some()),
        Some(_) => Ok(false),
        None => {
            let downloads = quoted_downloads(tx, owner).await?.unwrap_or_default();
            for line in all(
                tx,
                "SELECT id FROM line_items WHERE store_id = $1 AND cart_id = $2",
                vec![cart.into()],
            )
            .await?
            {
                if !downloads.contains(&sql::id(&line, "id")?) {
                    return Ok(false);
                }
            }
            Ok(true)
        }
    }
}

pub(crate) async fn stock_lines(tx: &Tx, owner: Uuid) -> Result<Vec<StockLine>> {
    let at = one(
        tx,
        "SELECT preferred_stock_location_id AS at FROM carts WHERE store_id = $1 AND id = $2 \
         UNION ALL SELECT preferred_stock_location_id AS at FROM orders WHERE store_id = $1 AND id = $2",
        vec![owner.into()],
    )
    .await?
    .map(|row| sql::opt_id(&row, "at"))
    .transpose()?
    .flatten();
    let mut snapshot = quoted_downloads(tx, owner).await?;
    if snapshot.is_none()
        && let Some(draft) = one(tx, "SELECT id FROM orders WHERE store_id = $1 AND cart_id = $2 LIMIT 1", vec![owner.into()]).await?
    {
        snapshot = quoted_downloads(tx, sql::id(&draft, "id")?).await?;
    }
    let mut out = Vec::new();
    for row in all(
        tx,
        "SELECT l.id, l.order_id, l.source_line_item_id, l.variant_id, l.quantity, COALESCE(d.kind, 'shipping') AS kind FROM line_items l \
         LEFT JOIN products p ON p.store_id = l.store_id AND p.id = l.product_id \
         LEFT JOIN delivery_profiles d ON d.store_id = p.store_id AND d.id = p.delivery_profile_id \
         WHERE l.store_id = $1 AND (l.cart_id = $2 OR l.order_id = $2) ORDER BY l.id",
        vec![owner.into()],
    )
    .await?
    {
        let current = sql::text(&row, "kind")? == "digital";
        let digital = match (&snapshot, sql::opt_id(&row, "order_id")?) {
            (Some(lines), Some(_)) => match sql::opt_id(&row, "source_line_item_id")? {
                Some(source) => lines.contains(&source),
                None => current,
            },
            (Some(lines), None) => current || lines.contains(&sql::id(&row, "id")?),
            (None, _) => current,
        };
        if digital {
            continue;
        }
        out.push(StockLine {
            variant_id: sql::id(&row, "variant_id")?,
            quantity: sql::int(&row, "quantity")?,
            location_id: at,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn business_days_skip_weekends() {
        // 2026-12-25 is a Friday.
        assert_eq!(super::business_days_after(20_812, 1), "2026-12-28");
        assert_eq!(super::business_days_after(20_812, 5), "2027-01-01");
    }
}
