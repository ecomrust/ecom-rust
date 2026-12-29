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

/// Commit `tx` and return the cart with its payments, read on that same transaction.
pub async fn cart_response(
    tx: Tx,
    cart: &CartBody,
    token: Option<&str>,
) -> Result<axum::Json<Value>, ApiError> {
    let payments = ecom_payments::reads::for_cart(&tx, cart.id)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    let address = cart.shipping_address.as_ref().map(|a| address_json(cart.ship_address_id, a));
    Ok(axum::Json(json!({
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
        "shipping_address": address,
        "customer_id": cart.customer_id,
        "current_step": cart.current_step,
        "completed_steps": cart.completed_steps,
        "completed_at": cart.completed_at,
        "order_id": cart.order_id,
        "requirements": requirements_json(&cart.requirements),
        "items": cart.items.iter().map(line_json).collect::<Vec<_>>(),
        "payments": payments.iter().map(payment_json).collect::<Vec<_>>(),
        "fulfillments": cart.fulfillments.iter().map(fulfillment_json).collect::<Vec<_>>(),
    })))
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
    if with_payments {
        let payments = ecom_payments::reads::for_order(&tx, order.id)
            .await
            .map_err(ApiError::from_workflow)?;
        body["payments"] = payments.iter().map(payment_json).collect();
        let address = ecom_checkout::order_shipping_address(&tx, order.id)
            .await
            .map_err(ApiError::from_workflow)?;
        body["shipping_address"] = address.map_or(Value::Null, |(id, a)| address_json(Some(id), &a));
        let fulfillments = ecom_fulfillment::order_fulfillments(&tx, order.id)
            .await
            .map_err(ApiError::from_workflow)?;
        body["fulfillments"] = fulfillments.iter().map(order_fulfillment_json).collect();
    }
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(body)
}
