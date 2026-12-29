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
    let address = cart.shipping_address.as_ref().map(|a| {
        json!({
            "id": cart.ship_address_id,
            "first_name": a.first_name,
            "last_name": a.last_name,
            "address1": a.address1,
            "address2": a.address2,
            "city": a.city,
            "state_code": a.state_code,
            "postal_code": a.postal_code,
            "country_code": a.country_code,
        })
    });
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
    })))
}
