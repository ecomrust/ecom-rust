//! Plugin data port. Reads and writes use the domain workflows as the caller.

use crate::error::ApiError;
use crate::state::AppState;
use ecom_kernel::TenantContext;
use serde_json::{Value, json};
use uuid::Uuid;

const GRANTABLE: &[&str] = &[
    "dashboard",
    "settings",
    "products",
    "categories",
    "media",
    "orders",
    "payments",
    "stock",
    "promotions",
    "customers",
    "gift_cards",
    "store_credits",
    "delivery_methods",
    "fulfillments",
    "refunds",
];

pub async fn run(
    state: &AppState,
    ctx: &TenantContext,
    claim: Option<Uuid>,
    call: &Value,
) -> Result<Value, ApiError> {
    let op = call.get("op").and_then(Value::as_str).unwrap_or("get");
    let resource = call
        .get("resource")
        .and_then(Value::as_str)
        .ok_or_else(ApiError::validation)?;
    if !GRANTABLE.contains(&resource) {
        return Err(ApiError::validation());
    }
    if !matches!(op, "get" | "list" | "create" | "update" | "delete") {
        return Err(ApiError::validation());
    }
    let write = matches!(op, "create" | "update" | "delete");
    let mut tx = if write {
        state.db.begin(ctx).await
    } else {
        state.db.begin_read(ctx).await
    }
    .map_err(|_| ApiError::internal())?;
    if write {
        if let Some(claim) = claim {
            crate::idempotency::mark_committed(&tx, claim).await?;
        }
    }
    let body = dispatch(state, &mut tx, op, resource, call).await?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(body)
}

async fn dispatch(
    state: &AppState,
    tx: &mut ecom_kernel::Tx,
    op: &str,
    resource: &str,
    call: &Value,
) -> Result<Value, ApiError> {
    let ports = &state.kernel.ports;
    match (op, resource) {
        ("get", "products") => {
            let product = ecom_catalog::get_product(tx, ports, id(call)?)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(record(product_json(&product)))
        }
        ("list", "products") => {
            let products = ecom_catalog::list_products(tx, ports, search(call))
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(list(products.iter().map(product_json).collect()))
        }
        ("create", "products") => {
            let body = call.get("body").cloned().unwrap_or(json!({}));
            let product = ecom_catalog::create_product(
                tx,
                ports,
                ecom_catalog::CreateProduct {
                    name: text(&body, "name")?,
                    slug: body.get("slug").and_then(Value::as_str).map(str::to_string),
                    description: body
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    sku: body.get("sku").and_then(Value::as_str).map(str::to_string),
                    price: price_amount(&body),
                    stock: body.get("stock").and_then(Value::as_i64).map(|n| n as i32),
                    category_ids: Vec::new(),
                    tax_category_id: None,
                    delivery_profile_id: None,
                },
            )
            .await
            .map_err(ApiError::from_workflow)?;
            Ok(record(product_json(&product)))
        }
        ("update", "products") => {
            let body = call.get("body").cloned().unwrap_or(json!({}));
            let product = ecom_catalog::update_product(
                tx,
                ports,
                id(call)?,
                ecom_catalog::UpdateProduct {
                    name: body.get("name").and_then(Value::as_str).map(str::to_string),
                    slug: body.get("slug").and_then(Value::as_str).map(str::to_string),
                    description: body
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    category_ids: None,
                    tax_category_id: None,
                    delivery_profile_id: None,
                },
            )
            .await
            .map_err(ApiError::from_workflow)?;
            Ok(record(product_json(&product)))
        }
        ("delete", "products") => {
            ecom_catalog::destroy_product(tx, ports, id(call)?)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(json!({ "data": null }))
        }
        ("list", "categories") => {
            let categories = ecom_catalog::list_categories(tx)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(list(
                categories
                    .iter()
                    .map(|category| {
                        json!({
                            "id": category.id,
                            "name": category.name,
                            "permalink": category.permalink,
                            "parent_id": category.parent_id,
                        })
                    })
                    .collect(),
            ))
        }
        ("get", "categories") => {
            let wanted = id(call)?;
            let categories = ecom_catalog::list_categories(tx)
                .await
                .map_err(ApiError::from_workflow)?;
            let category = categories
                .into_iter()
                .find(|category| category.id == wanted)
                .ok_or_else(ApiError::not_found)?;
            Ok(record(json!({
                "id": category.id,
                "name": category.name,
                "permalink": category.permalink,
                "parent_id": category.parent_id,
            })))
        }
        ("create", "categories") => {
            let body = call.get("body").cloned().unwrap_or(json!({}));
            let parent = body
                .get("parent_id")
                .and_then(Value::as_str)
                .and_then(|value| Uuid::parse_str(value).ok());
            let category = ecom_catalog::create_category(tx, &text(&body, "name")?, parent)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(record(json!({
                "id": category.id,
                "name": category.name,
                "permalink": category.permalink,
                "parent_id": category.parent_id,
            })))
        }
        ("list", "media") => {
            let product = query_id(call, "product")?;
            let media = ecom_catalog::list_media(tx, ports, product)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(list(
                media
                    .iter()
                    .map(|item| {
                        json!({
                            "id": item.id,
                            "product_id": item.product_id,
                            "file_id": item.file_id,
                            "alt": item.alt,
                            "position": item.position,
                        })
                    })
                    .collect(),
            ))
        }
        ("get", "orders") => {
            let order = ecom_orders::admin_order(tx, ports, id(call)?)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(record(order_json(&order)))
        }
        ("list", "orders") => {
            let orders = ecom_orders::admin_list_orders(tx, ports)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(list(orders.iter().map(order_json).collect()))
        }
        ("delete", "orders") => {
            let order = ecom_orders::cancel_order(tx, ports, id(call)?)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(record(order_json(&order)))
        }
        ("get", "customers") => {
            let customer = ecom_customers::show(tx, id(call)?)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(record(customer_json(&customer)))
        }
        ("list", "customers") => {
            let (customers, next) = ecom_customers::list(tx, search(call).unwrap_or(""), None, 50, None)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(json!({
                "data": customers.iter().map(customer_json).collect::<Vec<_>>(),
                "next_cursor": next,
            }))
        }
        ("create", "customers") => {
            let body = call.get("body").cloned().unwrap_or(json!({}));
            let customer_id = ports
                .customer
                .register(
                    tx,
                    ecom_kernel::ports::dto::NewCustomer {
                        email: text(&body, "email")?,
                        first_name: body
                            .get("first_name")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        last_name: body
                            .get("last_name")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        phone: body.get("phone").and_then(Value::as_str).map(str::to_string),
                    },
                )
                .await
                .map_err(ApiError::from_workflow)?;
            let customer = ecom_customers::show(tx, customer_id)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(record(customer_json(&customer)))
        }
        ("update", "customers") => {
            let body = call.get("body").cloned().unwrap_or(json!({}));
            let (customer, _) = ecom_customers::update(
                tx,
                id(call)?,
                ecom_customers::CustomerPatch {
                    email: body.get("email").and_then(Value::as_str).map(str::to_string),
                    first_name: body.get("first_name").map(|value| {
                        value.as_str().map(str::to_string)
                    }),
                    last_name: body
                        .get("last_name")
                        .map(|value| value.as_str().map(str::to_string)),
                    phone: body
                        .get("phone")
                        .map(|value| value.as_str().map(str::to_string)),
                },
            )
            .await
            .map_err(ApiError::from_workflow)?;
            Ok(record(customer_json(&customer)))
        }
        ("delete", "customers") => {
            ecom_customers::delete(tx, ports, id(call)?)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(json!({ "data": null }))
        }
        ("get", "promotions") => {
            let promotion = ecom_pricing::get_promotion(tx, id(call)?)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(record(promotion_json(&promotion)))
        }
        ("list", "promotions") => {
            let page = ecom_pricing::list_promotions(
                tx,
                search(call).unwrap_or(""),
                ecom_pricing::Paging {
                    cursor: None,
                    limit: 50,
                },
            )
            .await
            .map_err(ApiError::from_workflow)?;
            Ok(json!({
                "data": page.data.iter().map(promotion_json).collect::<Vec<_>>(),
                "next_cursor": page.next_cursor,
            }))
        }
        ("create", "promotions") => {
            let input = promotion_input(call)?;
            let promotion = ecom_pricing::create_promotion(tx, ports, input)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(record(promotion_json(&promotion)))
        }
        ("update", "promotions") => {
            let input = promotion_input(call)?;
            let promotion = ecom_pricing::update_promotion(tx, ports, id(call)?, input)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(record(promotion_json(&promotion)))
        }
        ("delete", "promotions") => {
            ecom_pricing::destroy_promotion(tx, id(call)?)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(json!({ "data": null }))
        }
        ("get", "gift_cards") => {
            let card = ecom_pricing::get_gift_card(tx, id(call)?)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(record(gift_json(&card)))
        }
        ("list", "gift_cards") => {
            let page = ecom_pricing::list_gift_cards(
                tx,
                search(call).unwrap_or(""),
                None,
                ecom_pricing::Paging {
                    cursor: None,
                    limit: 50,
                },
            )
            .await
            .map_err(ApiError::from_workflow)?;
            Ok(json!({
                "data": page.data.iter().map(gift_json).collect::<Vec<_>>(),
                "next_cursor": page.next_cursor,
            }))
        }
        ("create", "gift_cards") => {
            let input = gift_input(call)?;
            let card = ecom_pricing::create_gift_card(tx, ports, input)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(record(gift_json(&card)))
        }
        ("update", "gift_cards") => {
            let input = gift_input(call)?;
            let card = ecom_pricing::update_gift_card(tx, ports, id(call)?, input)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(record(gift_json(&card)))
        }
        ("delete", "gift_cards") => {
            ecom_pricing::destroy_gift_card(tx, ports, id(call)?)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(json!({ "data": null }))
        }
        ("list", "store_credits") => {
            let customer = call
                .get("query")
                .and_then(|query| query.get("customer"))
                .and_then(Value::as_str)
                .and_then(|value| Uuid::parse_str(value).ok());
            let page = ecom_pricing::list_store_credits(
                tx,
                customer,
                ecom_pricing::Paging {
                    cursor: None,
                    limit: 50,
                },
            )
            .await
            .map_err(ApiError::from_workflow)?;
            Ok(json!({
                "data": page.data.iter().map(credit_json).collect::<Vec<_>>(),
                "next_cursor": page.next_cursor,
            }))
        }
        ("create", "store_credits") => {
            let body = call.get("body").cloned().unwrap_or(json!({}));
            let customer = body
                .get("customer_id")
                .and_then(Value::as_str)
                .and_then(|value| Uuid::parse_str(value).ok())
                .ok_or_else(ApiError::validation)?;
            let input: ecom_pricing::StoreCreditInput =
                serde_json::from_value(body).map_err(|_| ApiError::validation())?;
            let credit = ecom_pricing::create_store_credit(tx, ports, customer, input)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(record(credit_json(&credit)))
        }
        ("delete", "store_credits") => {
            let customer = call
                .get("query")
                .and_then(|query| query.get("customer"))
                .and_then(Value::as_str)
                .and_then(|value| Uuid::parse_str(value).ok())
                .ok_or_else(ApiError::validation)?;
            ecom_pricing::destroy_store_credit(tx, ports, customer, id(call)?)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(json!({ "data": null }))
        }
        ("get", "stock") => {
            let level = ecom_inventory::admin::get_level(tx, id(call)?)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(record(level_json(&level)))
        }
        ("list", "stock") => {
            let page = ecom_inventory::admin::list_levels(
                tx,
                search(call).unwrap_or(""),
                None,
                ecom_inventory::admin::Paging {
                    cursor: None,
                    limit: 50,
                },
            )
            .await
            .map_err(ApiError::from_workflow)?;
            Ok(json!({
                "data": page.data.iter().map(level_json).collect::<Vec<_>>(),
                "next_cursor": page.next_cursor,
            }))
        }
        ("update", "stock") => {
            let body = call.get("body").cloned().unwrap_or(json!({}));
            let level = ecom_inventory::admin::update_level(
                tx,
                id(call)?,
                &ecom_inventory::admin::Correction {
                    adjustment: body.get("adjustment").and_then(Value::as_i64).map(|n| n as i32),
                    count_on_hand: body
                        .get("count_on_hand")
                        .and_then(Value::as_i64)
                        .map(|n| n as i32),
                    reason: body.get("reason").and_then(Value::as_str).map(str::to_string),
                },
            )
            .await
            .map_err(ApiError::from_workflow)?;
            Ok(record(level_json(&level)))
        }
        ("get", "delivery_methods") => {
            let method = ecom_fulfillment::method(tx, id(call)?)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(record(method_json(&method)))
        }
        ("list", "delivery_methods") => {
            let methods = ecom_fulfillment::methods(tx)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(list(methods.iter().map(method_json).collect()))
        }
        ("create", "delivery_methods") => {
            let input = method_input(call)?;
            let method = ecom_fulfillment::create_method(tx, input)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(record(method_json(&method)))
        }
        ("update", "delivery_methods") => {
            let input = method_input(call)?;
            let method = ecom_fulfillment::update_method(tx, id(call)?, input)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(record(method_json(&method)))
        }
        ("delete", "delivery_methods") => {
            ecom_fulfillment::delete_method(tx, id(call)?)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(json!({ "data": null }))
        }
        ("list", "payments") => {
            let order = query_id(call, "order")?;
            let payments = ecom_payments::reads::for_order(tx, order)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(list(
                payments
                    .iter()
                    .map(|payment| {
                        json!({
                            "id": payment.id,
                            "status": payment.status,
                            "amount": payment.amount,
                            "currency": payment.currency,
                        })
                    })
                    .collect(),
            ))
        }
        ("list", "refunds") => {
            let order = query_id(call, "order")?;
            let refunds = ecom_payments::lifecycle::refunds(tx, order)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(list(
                refunds
                    .iter()
                    .map(|refund| {
                        json!({
                            "id": refund.id,
                            "amount": refund.amount,
                            "currency": refund.currency,
                            "status": refund.status,
                        })
                    })
                    .collect(),
            ))
        }
        ("list", "fulfillments") => {
            let order = query_id(call, "order")?;
            let rows = ecom_fulfillment::list_fulfillments(tx, ports, order)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(list(
                rows.iter()
                    .map(|row| {
                        json!({
                            "id": row.id,
                            "number": row.number,
                            "status": row.status,
                            "order_id": row.order_id,
                        })
                    })
                    .collect(),
            ))
        }
        ("get", "settings") | ("list", "settings") => {
            let store = ecom_stores::load_admin_store(tx)
                .await
                .map_err(ApiError::from_workflow)?;
            Ok(record(json!({
                "name": store.name,
                "timezone": store.timezone,
                "lock_version": store.lock_version,
            })))
        }
        ("update", "settings") => {
            let body = call.get("body").cloned().unwrap_or(json!({}));
            let lock_version = body
                .get("lock_version")
                .and_then(Value::as_i64)
                .ok_or_else(ApiError::validation)? as i32;
            let store = ecom_stores::save_admin_store(
                tx,
                ecom_stores::AdminStorePatch {
                    name: body.get("name").and_then(Value::as_str).map(str::to_string),
                    timezone: body
                        .get("timezone")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    lock_version,
                    ..Default::default()
                },
            )
            .await
            .map_err(ApiError::from_workflow)?;
            Ok(record(json!({
                "name": store.name,
                "timezone": store.timezone,
                "lock_version": store.lock_version,
            })))
        }
        ("list", "dashboard") | ("get", "dashboard") => Ok(list(Vec::new())),
        _ => Err(ApiError::new(
            axum::http::StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            "This plugin data operation is not available",
        )),
    }
}

fn promotion_input(call: &Value) -> Result<ecom_pricing::PromotionInput, ApiError> {
    serde_json::from_value(call.get("body").cloned().unwrap_or(json!({})))
        .map_err(|_| ApiError::validation())
}

fn gift_input(call: &Value) -> Result<ecom_pricing::GiftCardInput, ApiError> {
    serde_json::from_value(call.get("body").cloned().unwrap_or(json!({})))
        .map_err(|_| ApiError::validation())
}

fn method_input(call: &Value) -> Result<ecom_fulfillment::MethodInput, ApiError> {
    let body = call.get("body").cloned().unwrap_or(json!({}));
    Ok(ecom_fulfillment::MethodInput {
        name: body.get("name").and_then(Value::as_str).map(str::to_string),
        fulfillment_type: body
            .get("fulfillment_type")
            .and_then(Value::as_str)
            .map(str::to_string),
        delivery_zone_id: None,
        calculator: None,
        transit_min: None,
        transit_max: None,
        storefront_visible: body.get("storefront_visible").and_then(Value::as_bool),
        stock_location_ids: None,
    })
}

fn record(value: Value) -> Value {
    json!({ "data": value })
}

fn list(rows: Vec<Value>) -> Value {
    json!({ "data": rows })
}

fn id(call: &Value) -> Result<Uuid, ApiError> {
    call.get("id")
        .and_then(Value::as_str)
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(ApiError::validation)
}

fn query_id(call: &Value, key: &str) -> Result<Uuid, ApiError> {
    call.get("query")
        .and_then(|query| query.get(key))
        .and_then(Value::as_str)
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(ApiError::validation)
}

fn search(call: &Value) -> Option<&str> {
    call.get("query")
        .and_then(|query| query.get("search"))
        .and_then(Value::as_str)
}

fn text(body: &Value, key: &str) -> Result<String, ApiError> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(ApiError::validation)
}

fn price_amount(body: &Value) -> Option<String> {
    body.get("price").and_then(|price| {
        price
            .as_str()
            .map(str::to_string)
            .or_else(|| price.get("amount").and_then(Value::as_str).map(str::to_string))
    })
}

fn product_json(product: &ecom_catalog::ProductView) -> Value {
    json!({
        "id": product.id,
        "name": product.name,
        "slug": product.slug,
        "description": product.description,
        "status": product.status,
        "price": product.price.as_ref().map(|price| json!({
            "amount": price.amount,
            "currency": price.currency,
        })),
    })
}

fn order_json(order: &ecom_orders::OrderBody) -> Value {
    json!({
        "id": order.id,
        "number": order.number,
        "status": order.status,
        "currency": order.currency,
        "total": order.total,
    })
}

fn customer_json(customer: &ecom_customers::Customer) -> Value {
    json!({
        "id": customer.id,
        "email": customer.email,
        "first_name": customer.first_name,
        "last_name": customer.last_name,
    })
}

fn promotion_json(promotion: &ecom_pricing::Promotion) -> Value {
    json!({
        "id": promotion.id,
        "name": promotion.name,
        "kind": promotion.kind,
        "code": promotion.code,
        "state": promotion.state,
    })
}

fn gift_json(card: &ecom_pricing::GiftCard) -> Value {
    json!({
        "id": card.id,
        "code": card.code,
        "status": card.status,
        "amount": card.amount,
        "currency": card.currency,
    })
}

fn credit_json(credit: &ecom_pricing::StoreCredit) -> Value {
    json!({
        "id": credit.id,
        "customer_id": credit.customer_id,
        "amount": credit.amount,
        "currency": credit.currency,
    })
}

fn level_json(level: &ecom_inventory::admin::Level) -> Value {
    json!({
        "id": level.id,
        "variant_id": level.variant_id,
        "count_on_hand": level.count_on_hand,
        "purchasable_count": level.purchasable_count,
    })
}

fn method_json(method: &ecom_fulfillment::Method) -> Value {
    json!({
        "id": method.id,
        "name": method.name,
        "active": method.active,
        "fulfillment_type": method.fulfillment_type,
    })
}
