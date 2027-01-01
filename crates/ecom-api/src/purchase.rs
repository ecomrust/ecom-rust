//! Cart, order and payment JSON shared by the store and admin surfaces.

use ecom_checkout::{CartBody, LineBody, RequirementView};
use ecom_kernel::Tx;
use ecom_payments::reads::PaymentBody;
use serde_json::{Value, json};

use crate::error::ApiError;

pub fn list(data: Vec<Value>) -> Value {
    json!({ "data": data, "meta": { "next_cursor": null, "has_more": false } })
}

pub fn requirements_json(requirements: &[RequirementView]) -> Value {
    requirements
        .iter()
        .map(|row| json!({ "code": row.code, "step": row.step }))
        .collect()
}

pub fn payment_json(payment: &PaymentBody) -> Value {
    json!({
        "id": payment.id,
        "payment_method_id": payment.payment_method_id,
        "status": payment.status,
        "amount": payment.amount,
        "currency": payment.currency,
        "outcome_unknown": payment.outcome_unknown,
        "payment_method": { "id": payment.payment_method_id, "name": payment.method_name },
    })
}

/// A payment as staff see it, with the actions it allows.
pub fn admin_payment_json(payment: &PaymentBody, actions: &[ecom_payments::lifecycle::Actions]) -> Value {
    let mut body = payment_json(payment);
    if let Some(a) = actions.iter().find(|a| a.payment_id == payment.id) {
        body["status"] = json!(a.status);
        body["needs_review"] = json!(a.needs_review);
        body["can_capture"] = json!(a.can_capture);
        body["can_void"] = json!(a.can_void);
        body["refundable_amount"] = json!(a.refundable_amount);
    }
    body
}

fn line_json(item: &LineBody) -> Value {
    json!({
        "id": item.id,
        "variant_id": item.variant_id,
        "product_id": item.product_id,
        "quantity": item.quantity,
        "price": item.price,
        "amount": item.amount,
        "name": item.name,
        "sku": item.sku,
        "options_text": item.options_text,
    })
}

fn fulfillment_json(fulfillment: &ecom_kernel::ports::dto::FulfillmentView) -> Value {
    let rates = fulfillment.delivery_rates.iter().map(|rate| {
        json!({
            "id": rate.id,
            "delivery_method_id": rate.delivery_method_id,
            "name": rate.name,
            "cost": rate.cost,
            "total": rate.cost,
            "selected": rate.selected,
            "estimated_delivery_date": rate.estimated_delivery_date,
        })
    });
    json!({
        "id": fulfillment.id,
        "fulfillment_type": fulfillment.fulfillment_type,
        "currency": fulfillment.currency,
        "cost": fulfillment.cost,
        "total": fulfillment.cost,
        "selected_delivery_rate_id": fulfillment.selected_delivery_rate_id,
        "delivery_rates": rates.collect::<Vec<_>>(),
    })
}

pub fn pickup_location_json(l: &ecom_fulfillment::PickupLocation) -> Value {
    json!({
        "id": l.id,
        "name": l.name,
        "address1": l.address1,
        "address2": l.address2,
        "city": l.city,
        "state_code": l.state_code,
        "postal_code": l.postal_code,
        "country_code": l.country_code,
        "phone": l.phone,
        "pickup_instructions": l.pickup_instructions,
        "pickup_ready_in_minutes": l.pickup_ready_in_minutes,
    })
}

async fn pickup_json(tx: &Tx, id: Option<uuid::Uuid>) -> Result<Value, ApiError> {
    let Some(id) = id else { return Ok(Value::Null) };
    let found = ecom_fulfillment::pickup_location(tx, id).await.map_err(ApiError::from_workflow)?;
    Ok(found.as_ref().map_or(Value::Null, pickup_location_json))
}

fn address_json(id: Option<uuid::Uuid>, a: &ecom_checkout::AddressInput) -> Value {
    json!({
        "id": id,
        "first_name": a.first_name,
        "last_name": a.last_name,
        "address1": a.address1,
        "address2": a.address2,
        "city": a.city,
        "state_code": a.state_code,
        "postal_code": a.postal_code,
        "country_code": a.country_code,
    })
}

pub fn order_fulfillment_json(f: &ecom_fulfillment::OrderFulfillment) -> Value {
    let items = f.items.iter().map(|item| {
        json!({
            "id": item.id,
            "line_item_id": item.line_item_id,
            "variant_id": item.variant_id,
            "name": item.name,
            "quantity": item.quantity,
            "status": item.status,
        })
    });
    let deliveries = f.deliveries.iter().map(|d| {
        json!({
            "id": d.id,
            "tracking_number": d.tracking_number,
            "carrier": d.carrier,
            "status": d.status,
            "delivered_at": d.delivered_at,
        })
    });
    let primary = f.deliveries.first();
    json!({
        "id": f.id,
        "number": f.number,
        "order_id": f.order_id,
        "status": f.status,
        "fulfillment_type": f.fulfillment_type,
        "stock_location_id": f.stock_location_id,
        "currency": f.currency,
        "cost": f.cost,
        "total": f.total,
        "delivery_method_name": f.delivery_method_name,
        "tracking_number": primary.map(|d| &d.tracking_number),
        "carrier": primary.and_then(|d| d.carrier.as_ref()),
        "items": items.collect::<Vec<_>>(),
        "deliveries": deliveries.collect::<Vec<_>>(),
        "fulfilled_at": f.fulfilled_at,
        "delivered_at": f.delivered_at,
        "canceled_at": f.canceled_at,
    })
}

fn money(raw: &str, currency: ecom_types::CurrencyCode) -> Result<ecom_types::Money, ApiError> {
    ecom_types::parse_canonical_amount(raw)
        .and_then(|v| ecom_types::Money::new(v.normalize(), currency))
        .map_err(|_| ApiError::internal())
}

fn amount(money: ecom_types::Money) -> String {
    let mut value = money.amount.normalize();
    value.rescale(money.currency.exponent());
    value.to_string()
}

/// Add the typed discount, fee, and tax lines and what is still owed to a cart or order body.
fn add_totals(
    body: &mut Value,
    totals: &ecom_checkout::Totals,
    currency: &str,
    total: &str,
    payments: &[PaymentBody],
    settled: bool,
) -> Result<(), ApiError> {
    let c = ecom_types::CurrencyCode::parse(currency).map_err(|_| ApiError::internal())?;
    let rows = &totals.adjustments;
    // One promotion spread over several lines shows as one row.
    let mut discounts: Vec<(&ecom_kernel::ports::dto::DiscountLine, ecom_types::Money)> = Vec::new();
    for d in &rows.discounts {
        let value = money(&d.amount, c)?;
        match discounts.iter_mut().find(|(seen, _)| d.promotion_id.is_some() && seen.promotion_id == d.promotion_id) {
            Some((_, sum)) => *sum = sum.checked_add(value).map_err(|_| ApiError::internal())?,
            None => discounts.push((d, value)),
        }
    }
    let mut taxes: Vec<(&ecom_kernel::ports::dto::TaxLine, ecom_types::Money)> = Vec::new();
    for t in &rows.taxes {
        let value = money(&t.amount, c)?;
        match taxes.iter_mut().find(|(seen, _)| seen.name == t.name && seen.rate == t.rate && seen.included == t.included) {
            Some((_, sum)) => *sum = sum.checked_add(value).map_err(|_| ApiError::internal())?,
            None => taxes.push((t, value)),
        }
    }
    let zero = ecom_types::Money::zero(c);
    let mut due = if settled { zero } else { money(total, c)? };
    let (mut gift, mut credit) = (zero, zero);
    let held = totals.gift_card.as_ref().map(|g| g.store_credit);
    for p in payments {
        let taken = matches!(p.status.as_str(), "pending" | "completed");
        if let Some(source) = p.store_credit_id
            && (taken || p.status == "checkout")
        {
            let sum = if Some(source) == held { &mut gift } else { &mut credit };
            *sum = sum.checked_add(money(&p.amount, c)?).map_err(|_| ApiError::internal())?;
        } else if !taken {
            continue;
        }
        due = due.checked_sub(money(&p.amount, c)?).map_err(|_| ApiError::internal())?;
    }
    if due.amount < zero.amount {
        due = zero;
    }
    for key in ["item_total", "delivery_total", "total"] {
        let raw = body[key].as_str().unwrap_or_default();
        body[key] = json!(amount(money(raw, c)?));
    }
    body["discount_total"] = json!(totals.discount_total);
    body["fee_total"] = json!(totals.fee_total);
    body["included_tax_total"] = json!(totals.included_tax_total);
    body["additional_tax_total"] = json!(totals.additional_tax_total);
    body["gift_card_total"] = json!(amount(gift));
    body["store_credit_total"] = json!(amount(credit));
    body["amount_due"] = json!(amount(due));
    body["discounts"] = discounts.iter().map(|(d, v)| json!({ "id": d.id, "label": d.label, "amount": amount(*v) })).collect();
    body["fees"] = rows.fees.iter().map(|f| json!({ "id": f.id, "label": f.label, "amount": f.amount })).collect();
    body["tax_lines"] = taxes
        .iter()
        .map(|(t, v)| json!({ "id": t.id, "name": t.name, "rate": t.rate, "amount": amount(*v), "included": t.included }))
        .collect();
    Ok(())
}

/// Commit `tx` and return the cart with its payments, read on that same transaction.
pub async fn cart_response(
    tx: Tx,
    cart: &CartBody,
    token: Option<&str>,
) -> Result<axum::Json<Value>, ApiError> {
    let payments = ecom_payments::reads::for_cart(&tx, cart.id)
        .await
        .map_err(ApiError::from_workflow)?;
    let pickup = pickup_json(&tx, cart.preferred_stock_location_id).await?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    let fulfillments = cart.fulfillments.iter().map(|f| {
        let mut body = fulfillment_json(f);
        body["pickup_location"] = if f.fulfillment_type == "pickup" { pickup.clone() } else { Value::Null };
        body
    });
    let address = cart.shipping_address.as_ref().map(|a| address_json(cart.ship_address_id, a));
    let mut body = json!({
        "id": cart.id,
        "token": token,
        "email": cart.email,
        "currency": cart.currency,
        "item_total": cart.item_total,
        "delivery_total": cart.delivery_total,
        "total": cart.total,
        "total_quantity": cart.total_quantity,
        "totals_stale": cart.totals_stale,
        "delivery_method_id": cart.delivery_method_id,
        "preferred_stock_location_id": cart.preferred_stock_location_id,
        "shipping_address": address,
        "customer_id": cart.customer_id,
        "company_id": cart.company_id,
        "channel_id": cart.channel_id,
        "po_number": cart.po_number,
        "po_number_required": cart.po_number_required,
        "current_step": cart.current_step,
        "completed_steps": cart.completed_steps,
        "completed_at": cart.completed_at,
        "order_id": cart.order_id,
        "requirements": requirements_json(&cart.requirements),
        "items": cart.items.iter().map(line_json).collect::<Vec<_>>(),
        "payments": payments.iter().map(payment_json).collect::<Vec<_>>(),
        "fulfillments": fulfillments.collect::<Vec<_>>(),
        "discount_codes": cart.totals.codes.iter().map(|c| json!({ "code": c.code, "status": c.status }))
            .chain(cart.totals.gift_card.iter().map(|g| json!({ "code": g.code, "status": "applied", "kind": "gift_card" })))
            .collect::<Vec<_>>(),
    });
    add_totals(&mut body, &cart.totals, &cart.currency, &cart.total, &payments, false)?;
    Ok(axum::Json(body))
}

pub fn order_json(order: &ecom_orders::OrderBody) -> Value {
    json!({
        "id": order.id,
        "number": order.number,
        "status": order.status,
        "payment_status": order.payment_status,
        // Orders placed before fulfillments were recorded read as unfulfilled.
        "fulfillment_status": order.fulfillment_status.as_deref().unwrap_or("unfulfilled"),
        "cart_id": order.cart_id,
        "channel_id": order.channel_id,
        "company_id": order.company_id,
        "po_number": order.po_number,
        "email": order.email,
        "currency": order.currency,
        "item_total": order.item_total,
        "delivery_total": order.delivery_total,
        "discount_total": order.discount_total,
        "additional_tax_total": order.additional_tax_total,
        "total": order.total,
        "total_quantity": order.total_quantity,
        "completed_at": order.completed_at,
        "canceled_at": order.canceled_at,
        "created_at": order.created_at,
    })
}

pub fn digital_link_json(state: &crate::state::AppState, l: &ecom_fulfillment::DigitalLink) -> Value {
    json!({
        "id": l.id,
        "order_id": l.order_id,
        "line_item_id": l.line_item_id,
        "digital_asset_id": l.digital_asset_id,
        "filename": l.file.filename,
        "content_type": l.file.content_type,
        "byte_size": l.file.byte_size,
        "access_counter": l.access_counter,
        "authorized_clicks": l.authorized_clicks,
        "expires_at": l.expires_at,
        "expired": l.expired,
        "access_limit_exceeded": l.access_limit_exceeded,
        "authorizable": l.authorizable,
        "token": l.token,
        "download_url": format!("{}/api/v1/store/digital_links/{}", state.settings.public_url.trim_end_matches('/'), l.token),
    })
}

/// The shopper's order detail with its download links.
pub async fn store_order_detail(
    state: &crate::state::AppState,
    tx: Tx,
    order: &ecom_orders::OrderBody,
) -> Result<Value, ApiError> {
    let links = ecom_fulfillment::digital_links(&tx, &state.kernel.ports, Some(order.id))
        .await
        .map_err(ApiError::from_workflow)?;
    let mut body = order_detail(tx, order, true).await?;
    body["digital_links"] = links.iter().map(|l| digital_link_json(state, l)).collect();
    Ok(body)
}

/// Order detail with its lines. Payments, address and fulfillments are inlined only for shoppers.
pub async fn order_detail(
    tx: Tx,
    order: &ecom_orders::OrderBody,
    with_payments: bool,
) -> Result<Value, ApiError> {
    let lines = ecom_orders::order_lines(&tx, order.id)
        .await
        .map_err(ApiError::from_workflow)?;
    let mut body = order_json(order);
    body["items"] = lines.iter().map(line_json).collect();
    let totals = ecom_checkout::purchase_totals(
        &tx,
        &ecom_pricing::Pricing::default(),
        ecom_kernel::ports::dto::PurchaseRef::Order(order.id),
    )
    .await
    .map_err(ApiError::from_workflow)?;
    let payments = ecom_payments::reads::for_order(&tx, order.id)
        .await
        .map_err(ApiError::from_workflow)?;
    add_totals(&mut body, &totals, &order.currency, &order.total, &payments, order.status == "canceled")?;
    if with_payments {
        body["payments"] = payments.iter().map(payment_json).collect();
        let address = ecom_checkout::order_shipping_address(&tx, order.id)
            .await
            .map_err(ApiError::from_workflow)?;
        body["shipping_address"] = address.map_or(Value::Null, |(id, a)| address_json(Some(id), &a));
        let fulfillments = ecom_fulfillment::order_fulfillments(&tx, order.id)
            .await
            .map_err(ApiError::from_workflow)?;
        let mut out = Vec::with_capacity(fulfillments.len());
        for f in &fulfillments {
            let mut view = order_fulfillment_json(f);
            let at = (f.fulfillment_type == "pickup").then_some(f.stock_location_id);
            view["pickup_location"] = pickup_json(&tx, at).await?;
            out.push(view);
        }
        body["fulfillments"] = Value::Array(out);
    }
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(body)
}
