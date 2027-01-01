pub mod account;
pub mod auth;
pub mod digital;
pub mod returns;
pub mod sessions;

use crate::error::ApiError;
use crate::idempotency::{self, IdempotencyClaim};
use crate::middleware::{LocaleContext, RequestAuth};
use crate::purchase::{self, cart_response};
use crate::query::{query_pairs, query_value};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use ecom_kernel::TenantContext;
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct StoreSkeleton {
    pub ok: bool,
    pub channel: String,
}

#[utoipa::path(
    get,
    path = "/api/v1/store",
    responses((status = 200, description = "Store skeleton", body = StoreSkeleton)),
    tag = "store"
)]
pub async fn store_get(req: axum::extract::Request) -> Json<StoreSkeleton> {
    let channel = req
        .extensions()
        .get::<LocaleContext>()
        .map(|locale| locale.channel_code.clone())
        .unwrap_or_default();
    Json(StoreSkeleton { ok: true, channel })
}

#[derive(Serialize, ToSchema)]
pub struct StorefrontStore {
    pub id: String,
    pub name: String,
    pub default_currency: String,
    pub default_locale: String,
    pub default_country_code: String,
    pub tax_inclusive: bool,
    pub server_side_key: bool,
}

#[utoipa::path(
    get,
    path = "/api/v1/store/store",
    responses((status = 200, description = "Storefront store", body = StorefrontStore)),
    tag = "store"
)]
pub async fn store_show(
    State(state): State<crate::state::AppState>,
    axum::Extension(auth): axum::Extension<RequestAuth>,
) -> Result<Json<StorefrontStore>, ApiError> {
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let api_key_id = auth.api_key_id.ok_or_else(ApiError::invalid_api_key)?;
    let ctx = TenantContext::new(store_id, format!("api_key:{api_key_id}"));
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    let store = ecom_stores::store_context(&tx)
        .await
        .map_err(|_| ApiError::internal())?
        .ok_or_else(ApiError::not_found)?;
    let server_side_key = ecom_identity::api_keys::is_server_side(&tx, api_key_id)
        .await
        .map_err(ApiError::from_identity)?;
    tx.rollback().await.map_err(|_| ApiError::internal())?;
    Ok(Json(StorefrontStore {
        id: store_id.to_string(),
        name: store.name,
        default_currency: store.default_currency,
        default_locale: store.content_locale,
        default_country_code: store.default_country,
        tax_inclusive: store.tax_inclusive,
        server_side_key,
    }))
}

#[utoipa::path(get, path = "/api/v1/store/delivery_methods", params(("filter[fulfillment_type][eq]" = Option<String>, Query, description = "shipping, pickup, or digital")), responses((status = 200, description = "Delivery methods")), tag = "store")]
pub async fn delivery_methods_index(
    State(state): State<crate::state::AppState>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (store_id, channel) = request_scope(&req)?;
    let tx = store_scope(&state, store_id, channel).await?;
    let pairs = query_pairs(&req);
    let kind = query_value(&pairs, "filter[fulfillment_type][eq]");
    let methods = ecom_fulfillment::storefront_methods(&tx, kind)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    let data = methods.iter().map(|method| {
        serde_json::json!({
            "id": method.id,
            "name": method.name,
            "code": method.code,
            "fulfillment_type": method.fulfillment_type,
            "estimated_transit_business_days_min": method.transit_min,
            "estimated_transit_business_days_max": method.transit_max,
            "is_default": method.is_default,
        })
    });
    Ok(Json(purchase::list(data.collect())))
}

#[utoipa::path(get, path = "/api/v1/store/delivery_methods/{id}/pickup_locations", params(("cart_id" = Option<String>, Query, description = "Only locations that can supply this cart; send its cart token")), responses((status = 200, description = "Pickup locations")), tag = "store")]
pub async fn pickup_locations_index(
    State(state): State<crate::state::AppState>,
    Path(id): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let method = Uuid::parse_str(&id).map_err(|_| ApiError::not_found())?;
    let (auth, locale, _) = cart_context(&req)?;
    let pairs = query_pairs(&req);
    let cart = query_value(&pairs, "cart_id")
        .filter(|raw| !raw.is_empty())
        .map(|raw| Uuid::parse_str(raw).map_err(|_| ApiError::validation().with_field("cart_id", "is not an id")))
        .transpose()?;
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, actor(&auth));
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    if let Some(cart) = cart {
        authorize_cart(&tx, cart, &auth, locale.channel_id).await?;
    }
    let found = ecom_fulfillment::pickup_locations(&tx, method, cart).await.map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(purchase::list(found.iter().map(purchase::pickup_location_json).collect())))
}

#[utoipa::path(get, path = "/api/v1/store/carts/{id}/payment_methods", responses((status = 200, description = "Payment methods")), tag = "store")]
pub async fn cart_payment_methods(
    State(state): State<crate::state::AppState>,
    Path(id): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cart_id = Uuid::parse_str(&id).map_err(|_| ApiError::not_found())?;
    let (auth, locale, _) = cart_context(&req)?;
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, actor(&auth));
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    authorize_cart(&tx, cart_id, &auth, locale.channel_id).await?;
    let methods = ecom_payments::reads::storefront_methods(&tx)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    let payments = sessions::payments(&state);
    let mut data = Vec::with_capacity(methods.len());
    for method in &methods {
        let info = payments.provider_info(&method.provider).await;
        // A method whose provider is gone cannot take payment. Offline stays listed on hosts without plugins.
        if info.is_none() && method.storefront_adapter.is_none() {
            continue;
        }
        let session_required = info.as_ref().is_some_and(ecom_payments::sessions::requires_session);
        let adapter = info.and_then(|i| i.storefront_adapter).or(method.storefront_adapter.map(str::to_string));
        data.push(serde_json::json!({
            "id": method.id,
            "name": method.name,
            "description": method.description,
            "provider": method.provider,
            "session_required": session_required,
            "source_required": false,
            "storefront_adapter": adapter,
        }));
    }
    Ok(Json(purchase::list(data)))
}

#[utoipa::path(post, path = "/api/v1/store/carts", responses((status = 201, description = "Cart created")), tag = "store")]
pub async fn cart_create(
    State(state): State<crate::state::AppState>,
    req: axum::extract::Request,
) -> Result<impl IntoResponse, ApiError> {
    let (auth, locale, claim) = cart_context(&req)?;
    let bytes = axum::body::to_bytes(req.into_body(), 64 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let body: serde_json::Value = if bytes.is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?
    };
    let company_id = match body.get("company_id") {
        None => None,
        Some(serde_json::Value::Null) => Some(None),
        Some(value) => Some(Some(
            value
                .as_str()
                .and_then(|raw| Uuid::parse_str(raw).ok())
                .ok_or_else(|| ApiError::validation().with_field("company_id", "is not an id"))?,
        )),
    };
    let po_number = match body.get("po_number") {
        None => None,
        Some(serde_json::Value::Null) => Some(None),
        Some(value) => Some(Some(
            value
                .as_str()
                .ok_or_else(|| ApiError::validation().with_field("po_number", "is invalid"))?
                .to_string(),
        )),
    };
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, actor(&auth));
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    if let Some(claim) = &claim {
        idempotency::mark_committed(&tx, claim.id).await?;
    }
    let created = ecom_checkout::create(
        &mut tx,
        &state.kernel.ports,
        state.keys.pepper(),
        locale.channel_id,
        locale.market_id,
    )
    .await
    .map_err(ApiError::from_workflow)?;
    let cart = ecom_checkout::stamp_created(
        &mut tx,
        &state.kernel.ports,
        created.id,
        auth.customer_id,
        company_id,
        po_number,
    )
    .await
    .map_err(ApiError::from_workflow)?;
    Ok((
        StatusCode::CREATED,
        cart_response(tx, &cart, Some(&created.token)).await?,
    ))
}

#[utoipa::path(get, path = "/api/v1/store/carts", responses((status = 200, description = "Open carts on this channel")), tag = "store")]
pub async fn cart_index(
    State(state): State<crate::state::AppState>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (auth, locale, _) = cart_context(&req)?;
    let customer = auth.customer_id.ok_or_else(ApiError::authentication_required)?;
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, actor(&auth));
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    let carts = ecom_checkout::list_open(&tx, &state.kernel.ports, customer, locale.channel_id)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    let mut data = Vec::with_capacity(carts.len());
    for listed in &carts {
        ecom_checkout::settle_company(&state.db, &state.kernel.ports, &ctx, listed.id)
            .await
            .map_err(ApiError::from_workflow)?;
        let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
        let cart = ecom_checkout::get(&tx, &state.kernel.ports, listed.id, false)
            .await
            .map_err(ApiError::from_workflow)?;
        data.push(cart_response(tx, &cart, None).await?.0);
    }
    Ok(Json(purchase::list(data)))
}

#[utoipa::path(post, path = "/api/v1/store/company_invitations/accept", responses((status = 200, description = "Invitation accepted")), tag = "store")]
pub async fn company_invitation_accept(
    State(state): State<crate::state::AppState>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (auth, _, claim) = cart_context(&req)?;
    let customer = auth.customer_id.ok_or_else(ApiError::authentication_required)?;
    let bytes = axum::body::to_bytes(req.into_body(), 64 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let body: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?;
    let token = body
        .get("token")
        .and_then(|value| value.as_str())
        .ok_or_else(|| ApiError::validation().with_field("token", "is required"))?;
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, actor(&auth));
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    if let Some(claim) = &claim {
        idempotency::mark_committed(&tx, claim.id).await?;
    }
    let member = ecom_customers::companies::accept_invitation(&mut tx, token, customer)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(serde_json::json!(member)))
}

#[utoipa::path(
    get,
    path = "/api/v1/store/products/{id_or_slug}",
    responses((status = 200, description = "Published product")),
    tag = "store"
)]
pub async fn product_show(
    State(state): State<crate::state::AppState>,
    Path(id_or_slug): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let auth = req
        .extensions()
        .get::<crate::middleware::RequestAuth>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let locale = req
        .extensions()
        .get::<LocaleContext>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, "storefront");
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let pairs = query_pairs(&req);
    let buyer = store_buyer(&tx, &state.kernel.ports, &auth, &pairs).await?;
    let product = ecom_catalog::store_product_for(
        &tx,
        &state.kernel.ports,
        locale.channel_id,
        &id_or_slug,
        buyer,
    )
    .await
    .map_err(ApiError::from_workflow)?;
    let types = ecom_catalog::product_option_types(&tx, &product)
        .await
        .map_err(ApiError::from_workflow)?;
    let extensions = ecom_kernel::custom_fields::load_storefront_extensions(&tx, "product", product.id)
        .await
        .map_err(|_| ApiError::internal())?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    let mut body = store_product_json(&state, &product);
    body["extensions"] = extensions;
    body["variants"] = product
        .variants
        .iter()
        .map(|variant| {
            serde_json::json!({
                "id": variant.id,
                "sku": variant.sku,
                "price": variant.price.as_ref().map(money_json),
                "options_text": variant.options_text(&types),
                "option_value_ids": variant.option_value_ids,
                "in_stock": variant.in_stock(),
                "purchasable": variant.purchasable(),
            })
        })
        .collect();
    body["option_types"] = types.iter().map(crate::surfaces::admin::option_type_json).collect();
    body["media"] = product
        .media
        .iter()
        .map(|media| {
            serde_json::json!({
                "id": media.id,
                "alt": media.alt,
                "position": media.position,
                "original_url": crate::files::public_url(&state, &media.storage_key),
            })
        })
        .collect();
    Ok(Json(body))
}

fn money_json(price: &ecom_kernel::ports::dto::BasePrice) -> serde_json::Value {
    serde_json::json!({ "amount": price.amount, "currency": price.currency })
}

fn store_product_json(state: &crate::state::AppState, product: &ecom_catalog::ProductView) -> serde_json::Value {
    serde_json::json!({
        "id": product.id,
        "name": product.name,
        "slug": product.slug,
        "description": product.description,
        "purchasable": product.purchasable,
        "in_stock": product.in_stock(),
        "digital": product.digital,
        "default_variant_id": product.default_variant_id,
        "price": product.price.as_ref().map(money_json),
        "thumbnail_url": product.thumbnail().map(|m| crate::files::public_url(state, &m.storage_key)),
    })
}

async fn store_buyer(
    tx: &ecom_kernel::Tx,
    ports: &ecom_kernel::Ports,
    auth: &RequestAuth,
    pairs: &[(String, String)],
) -> Result<ecom_catalog::PriceBuyer, ApiError> {
    let mut company_id = None;
    if let Some(raw) = query_value(pairs, "company_id")
        && !raw.is_empty()
    {
        let company = Uuid::parse_str(raw).map_err(|_| ApiError::validation())?;
        let Some(customer) = auth.customer_id else {
            return Err(ApiError::not_found());
        };
        if ports.company.is_none() {
            return Err(ApiError::not_found());
        }
        if !company_purchasable(tx, company, customer).await? {
            return Err(ApiError::not_found());
        }
        company_id = Some(company);
    }
    Ok(ecom_catalog::PriceBuyer {
        customer_id: auth.customer_id,
        company_id,
    })
}

async fn company_purchasable(
    tx: &ecom_kernel::Tx,
    company: Uuid,
    customer: Uuid,
) -> Result<bool, ApiError> {
    ecom_customers::companies::Companies
        .purchasable_by_read(tx, company, customer)
        .await
        .map_err(ApiError::from_workflow)
}

fn request_scope(req: &axum::extract::Request) -> Result<(Uuid, Uuid), ApiError> {
    let auth = req
        .extensions()
        .get::<RequestAuth>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let locale = req
        .extensions()
        .get::<LocaleContext>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    Ok((store_id, locale.channel_id))
}

async fn store_scope(
    state: &crate::state::AppState,
    store_id: Uuid,
    channel: Uuid,
) -> Result<ecom_kernel::Tx, ApiError> {
    let ctx = TenantContext::new(store_id, "storefront");
    let tx = state
        .db
        .begin_read(&ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let _ = channel;
    Ok(tx)
}

async fn list_query(
    state: &crate::state::AppState,
    store_id: Uuid,
    pairs: &[(String, String)],
    prices_hidden: bool,
) -> Result<ecom_catalog::StoreListQuery, ApiError> {
    let cursor = match query_value(pairs, "cursor") {
        Some(raw) if !raw.is_empty() => {
            Some(Uuid::parse_str(raw).map_err(|_| ApiError::validation())?)
        }
        _ => None,
    };
    let category_id = match query_value(pairs, "filter[category_id][in]") {
        Some(raw) if !raw.is_empty() => Some(
            Uuid::parse_str(raw.split(',').next().unwrap_or(raw))
                .map_err(|_| ApiError::validation())?,
        ),
        _ => None,
    };
    let product_ids = if let Some(search) = query_value(pairs, "filter[search][contains]") {
        let tenant = TenantContext::new(store_id, "storefront");
        let page = state
            .kernel
            .ports
            .search
            .search(
                &tenant,
                &ecom_kernel::ports::dto::SearchRequest {
                    query: search.to_string(),
                    prices_hidden,
                },
            )
            .await
            .map_err(ApiError::from_workflow)?;
        Some(page.product_ids)
    } else {
        None
    };
    let price_gte = price_bound(pairs, "filter[price][gte]")?;
    let price_lte = price_bound(pairs, "filter[price][lte]")?;
    Ok(ecom_catalog::StoreListQuery {
        cursor,
        category_id,
        product_ids,
        price_gte,
        price_lte,
        prices_hidden,
    })
}

fn price_bound(pairs: &[(String, String)], key: &str) -> Result<Option<String>, ApiError> {
    match query_value(pairs, key) {
        Some(raw) if !raw.is_empty() => {
            ecom_types::parse_canonical_amount(raw).map_err(|_| ApiError::validation())?;
            Ok(Some(raw.to_string()))
        }
        _ => Ok(None),
    }
}

fn prices_hidden(req: &axum::extract::Request) -> bool {
    req.extensions()
        .get::<LocaleContext>()
        .is_some_and(|locale| locale.prices_hidden)
}

#[utoipa::path(
    get,
    path = "/api/v1/store/products",
    responses((status = 200, description = "Published products")),
    tag = "store"
)]
pub async fn products_index(
    State(state): State<crate::state::AppState>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let pairs = query_pairs(&req);
    let (store_id, channel) = request_scope(&req)?;
    let query = list_query(&state, store_id, &pairs, prices_hidden(&req)).await?;
    let tx = store_scope(&state, store_id, channel).await?;
    let auth = req
        .extensions()
        .get::<RequestAuth>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let buyer = store_buyer(&tx, &state.kernel.ports, &auth, &pairs).await?;
    let page = ecom_catalog::store_products_for(&tx, &state.kernel.ports, channel, query, buyer)
        .await
        .map_err(ApiError::from_workflow)?;
    let mut data = Vec::new();
    for product in &page.products {
        let mut body = store_product_json(&state, product);
        body["extensions"] = ecom_kernel::custom_fields::load_storefront_extensions(&tx, "product", product.id)
            .await
            .map_err(|_| ApiError::internal())?;
        data.push(body);
    }
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(serde_json::json!({
        "data": data,
        "meta": {
            "next_cursor": page.next_cursor.map(|id| id.to_string()),
            "has_more": page.has_more,
            "total_count": page.total_count,
        }
    })))
}

#[utoipa::path(
    get,
    path = "/api/v1/store/products/filters",
    responses((status = 200, description = "Product filters")),
    tag = "store"
)]
pub async fn products_filters(
    State(state): State<crate::state::AppState>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let pairs = query_pairs(&req);
    let (store_id, channel) = request_scope(&req)?;
    let query = list_query(&state, store_id, &pairs, prices_hidden(&req)).await?;
    let tx = store_scope(&state, store_id, channel).await?;
    let auth = req
        .extensions()
        .get::<RequestAuth>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let buyer = store_buyer(&tx, &state.kernel.ports, &auth, &pairs).await?;
    let page = ecom_catalog::store_products_for(&tx, &state.kernel.ports, channel, query, buyer)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(serde_json::json!({
        "filters": [],
        "sort_options": ["name"],
        "default_sort": "name",
        "total_count": page.total_count,
    })))
}

#[utoipa::path(
    get,
    path = "/api/v1/store/categories",
    responses((status = 200, description = "Published categories")),
    tag = "store"
)]
pub async fn categories_index(
    State(state): State<crate::state::AppState>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (store_id, channel) = request_scope(&req)?;
    let tx = store_scope(&state, store_id, channel).await?;
    let categories = ecom_catalog::store_categories(&tx, channel)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(serde_json::json!({
        "data": categories.iter().map(|category| serde_json::json!({
            "id": category.id,
            "name": category.name,
            "permalink": category.permalink,
            "parent_id": category.parent_id,
        })).collect::<Vec<_>>(),
        "meta": { "next_cursor": null, "has_more": false }
    })))
}

#[utoipa::path(
    get,
    path = "/api/v1/store/categories/{id_or_permalink}",
    description = "Send a permalink that contains a slash as one percent-encoded segment, such as `shoes%2Fboots`.",
    params(("id_or_permalink" = String, Path, description = "Category id, or its permalink as one percent-encoded segment")),
    responses((status = 200, description = "Published category")),
    tag = "store"
)]
pub async fn category_show(
    State(state): State<crate::state::AppState>,
    Path(id_or_permalink): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (store_id, channel) = request_scope(&req)?;
    let tx = store_scope(&state, store_id, channel).await?;
    let category = ecom_catalog::store_category(&tx, channel, &id_or_permalink)
        .await
        .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(Json(serde_json::json!({
        "id": category.id,
        "name": category.name,
        "permalink": category.permalink,
        "parent_id": category.parent_id,
    })))
}

#[utoipa::path(get, path = "/api/v1/store/carts/{id}", responses((status = 200, description = "Cart")), tag = "store")]
pub async fn cart_show(
    State(state): State<crate::state::AppState>,
    Path(id): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cart_id = Uuid::parse_str(&id).map_err(|_| ApiError::not_found())?;
    let (auth, locale, _) = cart_context(&req)?;
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, actor(&auth));
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    authorize_cart(&tx, cart_id, &auth, locale.channel_id).await?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    ecom_checkout::settle_company(&state.db, &state.kernel.ports, &ctx, cart_id)
        .await
        .map_err(ApiError::from_workflow)?;
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    authorize_cart(&tx, cart_id, &auth, locale.channel_id).await?;
    let cart = ecom_checkout::get(&tx, &state.kernel.ports, cart_id, false)
        .await
        .map_err(ApiError::from_workflow)?;
    // Another request may requote between this read and the staleness check.
    if cart.requirements.iter().any(|r| r.code == "delivery_unavailable") {
        tx.commit().await.map_err(|_| ApiError::internal())?;
        return quoted_cart(&state, &ctx, cart_id, false).await;
    }
    edited_cart(&state, &ctx, tx, cart, false).await
}

/// Quotes delivery outside any transaction and returns the refreshed cart.
async fn quoted_cart(
    state: &crate::state::AppState,
    ctx: &TenantContext,
    cart_id: Uuid,
    completing: bool,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ports = &state.kernel.ports;
    let mut attempts = 0;
    loop {
        attempts += 1;
        ecom_checkout::refresh_delivery(&state.db, ports, ctx, cart_id)
            .await
            .map_err(ApiError::from_workflow)?;
        let tx = state.db.begin_read(ctx).await.map_err(|_| ApiError::internal())?;
        let cart = ecom_checkout::get(&tx, ports, cart_id, completing)
            .await
            .map_err(ApiError::from_workflow)?;
        if attempts < 3
            && ecom_checkout::body_stale(&tx, ports, &cart)
                .await
                .map_err(ApiError::from_workflow)?
        {
            tx.commit().await.map_err(|_| ApiError::internal())?;
            continue;
        }
        return cart_response(tx, &cart, None).await;
    }
}

/// Commits `tx` and returns the cart, requoting delivery first when its quote is stale.
async fn edited_cart(
    state: &crate::state::AppState,
    ctx: &TenantContext,
    tx: ecom_kernel::Tx,
    cart: ecom_checkout::CartBody,
    completing: bool,
) -> Result<Json<serde_json::Value>, ApiError> {
    let ports = &state.kernel.ports;
    if !ecom_checkout::body_stale(&tx, ports, &cart)
        .await
        .map_err(ApiError::from_workflow)?
    {
        return cart_response(tx, &cart, None).await;
    }
    tx.commit().await.map_err(|_| ApiError::internal())?;
    quoted_cart(state, ctx, cart.id, completing).await
}

#[utoipa::path(patch, path = "/api/v1/store/carts/{id}", responses((status = 200, description = "Cart updated")), tag = "store")]
pub async fn cart_update(
    State(state): State<crate::state::AppState>,
    Path(id): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cart_id = Uuid::parse_str(&id).map_err(|_| ApiError::not_found())?;
    let (auth, locale, claim) = cart_context(&req)?;
    let bytes = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let body: serde_json::Value = if bytes.is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?
    };
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, actor(&auth));
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    if let Some(claim) = &claim {
        idempotency::mark_committed(&tx, claim.id).await?;
    }
    authorize_cart(&tx, cart_id, &auth, locale.channel_id).await?;
    let mut patch = parse_update(&body)?;
    if let Some(saved) = body.get("shipping_address_id").filter(|v| !v.is_null()) {
        let saved = saved
            .as_str()
            .and_then(|raw| Uuid::parse_str(raw).ok())
            .ok_or_else(|| ApiError::validation().with_field("shipping_address_id", "is not an id"))?;
        let customer = auth.customer_id.ok_or_else(ApiError::authentication_required)?;
        patch.saved_shipping_address = Some((customer, saved));
    }
    let cart = ecom_checkout::update(&mut tx, &state.kernel.ports, cart_id, patch)
        .await
        .map_err(ApiError::from_workflow)?;
    edited_cart(&state, &ctx, tx, cart, true).await
}

#[derive(serde::Deserialize, ToSchema)]
pub struct FulfillmentChoice {
    #[schema(value_type = Option<String>)]
    pub selected_delivery_rate_id: Option<Uuid>,
    /// Where the shopper collects this fulfillment.
    #[schema(value_type = Option<String>)]
    pub pickup_location_id: Option<Uuid>,
}

#[utoipa::path(patch, path = "/api/v1/store/carts/{id}/fulfillments/{fulfillment_id}", request_body = FulfillmentChoice, responses((status = 200, description = "Delivery rate selected")), tag = "store")]
pub async fn cart_update_fulfillment(
    State(state): State<crate::state::AppState>,
    Path((id, fulfillment_id)): Path<(String, String)>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cart_id = Uuid::parse_str(&id).map_err(|_| ApiError::not_found())?;
    let fulfillment_id = Uuid::parse_str(&fulfillment_id).map_err(|_| ApiError::not_found())?;
    let (auth, locale, claim) = cart_context(&req)?;
    let bytes = axum::body::to_bytes(req.into_body(), 64 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let choice: FulfillmentChoice = serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?;
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, actor(&auth));
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    if let Some(claim) = &claim {
        idempotency::mark_committed(&tx, claim.id).await?;
    }
    authorize_cart(&tx, cart_id, &auth, locale.channel_id).await?;
    let cart = ecom_checkout::choose_fulfillment(
        &mut tx,
        &state.kernel.ports,
        cart_id,
        fulfillment_id,
        choice.selected_delivery_rate_id,
        choice.pickup_location_id,
    )
    .await
    .map_err(ApiError::from_workflow)?;
    edited_cart(&state, &ctx, tx, cart, true).await
}

#[derive(serde::Deserialize, ToSchema)]
pub struct DiscountCodeInput {
    pub code: String,
}

#[utoipa::path(post, path = "/api/v1/store/carts/{id}/discount_codes", request_body = DiscountCodeInput, responses((status = 200, description = "Discount code applied")), tag = "store")]
pub async fn cart_apply_code(
    State(state): State<crate::state::AppState>,
    Path(id): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cart_id = Uuid::parse_str(&id).map_err(|_| ApiError::not_found())?;
    let (auth, locale, claim) = cart_context(&req)?;
    let bytes = axum::body::to_bytes(req.into_body(), 64 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let input: DiscountCodeInput = serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?;
    change_code(&state, &auth, claim, cart_id, locale.channel_id, &input.code, true).await
}

#[utoipa::path(delete, path = "/api/v1/store/carts/{id}/discount_codes/{code}", responses((status = 200, description = "Discount code removed")), tag = "store")]
pub async fn cart_remove_code(
    State(state): State<crate::state::AppState>,
    Path((id, code)): Path<(String, String)>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cart_id = Uuid::parse_str(&id).map_err(|_| ApiError::not_found())?;
    let (auth, locale, claim) = cart_context(&req)?;
    change_code(&state, &auth, claim, cart_id, locale.channel_id, &code, false).await
}

async fn change_code(
    state: &crate::state::AppState,
    auth: &RequestAuth,
    claim: Option<IdempotencyClaim>,
    cart_id: Uuid,
    channel_id: Uuid,
    code: &str,
    apply: bool,
) -> Result<Json<serde_json::Value>, ApiError> {
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, actor(auth));
    let ports = &state.kernel.ports;
    let mut retried = false;
    loop {
        let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
        if let Some(claim) = &claim {
            idempotency::mark_committed(&tx, claim.id).await?;
        }
        authorize_cart(&tx, cart_id, auth, channel_id).await?;
        let cart = if apply {
            ecom_checkout::apply_code_as(&mut tx, ports, cart_id, code, auth.customer_id).await
        } else {
            ecom_checkout::remove_code(&mut tx, ports, cart_id, code).await
        };
        match cart {
            // A gift card that moved between carts is locked again in order.
            Err(err) if apply && !retried && err.code == "concurrent_update" => {
                tx.rollback().await.map_err(|_| ApiError::internal())?;
                retried = true;
            }
            cart => return edited_cart(state, &ctx, tx, cart.map_err(ApiError::from_workflow)?, false).await,
        }
    }
}

#[utoipa::path(post, path = "/api/v1/store/carts/{id}/store_credits", responses((status = 200, description = "Store credit applied")), tag = "store")]
pub async fn cart_apply_store_credit(
    State(state): State<crate::state::AppState>,
    Path(id): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    change_store_credit(&state, &id, req, true).await
}

#[utoipa::path(delete, path = "/api/v1/store/carts/{id}/store_credits", responses((status = 200, description = "Store credit removed")), tag = "store")]
pub async fn cart_remove_store_credit(
    State(state): State<crate::state::AppState>,
    Path(id): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    change_store_credit(&state, &id, req, false).await
}

async fn change_store_credit(
    state: &crate::state::AppState,
    id: &str,
    req: axum::extract::Request,
    apply: bool,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cart_id = Uuid::parse_str(id).map_err(|_| ApiError::not_found())?;
    let (auth, locale, claim) = cart_context(&req)?;
    drop(req);
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let customer = auth.customer_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, actor(&auth));
    if apply {
        let read = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
        authorize_cart(&read, cart_id, &auth, locale.channel_id).await?;
        read.commit().await.map_err(|_| ApiError::internal())?;
        ecom_checkout::refresh_delivery(&state.db, &state.kernel.ports, &ctx, cart_id).await.map_err(ApiError::from_workflow)?;
    }
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    if let Some(claim) = &claim {
        idempotency::mark_committed(&tx, claim.id).await?;
    }
    authorize_cart(&tx, cart_id, &auth, locale.channel_id).await?;
    let ports = &state.kernel.ports;
    let cart = if apply {
        ecom_checkout::apply_store_credit(&mut tx, ports, cart_id, customer).await
    } else {
        ecom_checkout::remove_store_credit(&mut tx, ports, cart_id, customer).await
    }
    .map_err(ApiError::from_workflow)?;
    edited_cart(state, &ctx, tx, cart, false).await
}

#[utoipa::path(post, path = "/api/v1/store/carts/{id}/items", responses((status = 200, description = "Item added")), tag = "store")]
pub async fn cart_add_item(
    State(state): State<crate::state::AppState>,
    Path(id): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cart_id = Uuid::parse_str(&id).map_err(|_| ApiError::not_found())?;
    let (auth, locale, claim) = cart_context(&req)?;
    let bytes = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let body: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?;
    let variant_id = body["variant_id"]
        .as_str()
        .and_then(|raw| Uuid::parse_str(raw).ok())
        .ok_or_else(ApiError::validation)?;
    let quantity = body["quantity"].as_i64().unwrap_or(1) as i32;
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, actor(&auth));
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    if let Some(claim) = &claim {
        idempotency::mark_committed(&tx, claim.id).await?;
    }
    authorize_cart(&tx, cart_id, &auth, locale.channel_id).await?;
    let cart = ecom_checkout::add_item(
        &mut tx,
        &state.kernel.ports,
        cart_id,
        locale.channel_id,
        variant_id,
        quantity,
    )
    .await
    .map_err(ApiError::from_workflow)?;
    edited_cart(&state, &ctx, tx, cart, false).await
}

#[utoipa::path(patch, path = "/api/v1/store/carts/{id}/items/{item_id}", responses((status = 200, description = "Item updated")), tag = "store")]
pub async fn cart_update_item(
    State(state): State<crate::state::AppState>,
    Path((id, item_id)): Path<(String, String)>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cart_id = Uuid::parse_str(&id).map_err(|_| ApiError::not_found())?;
    let item_id = Uuid::parse_str(&item_id).map_err(|_| ApiError::not_found())?;
    let (auth, locale, claim) = cart_context(&req)?;
    let bytes = axum::body::to_bytes(req.into_body(), 64 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let body: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?;
    let quantity = body["quantity"]
        .as_i64()
        .and_then(|quantity| i32::try_from(quantity).ok())
        .ok_or_else(ApiError::validation)?;
    edit_item(&state, &auth, claim, cart_id, locale.channel_id, item_id, quantity).await
}

#[utoipa::path(delete, path = "/api/v1/store/carts/{id}/items/{item_id}", responses((status = 200, description = "Item removed")), tag = "store")]
pub async fn cart_remove_item(
    State(state): State<crate::state::AppState>,
    Path((id, item_id)): Path<(String, String)>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cart_id = Uuid::parse_str(&id).map_err(|_| ApiError::not_found())?;
    let item_id = Uuid::parse_str(&item_id).map_err(|_| ApiError::not_found())?;
    let (auth, locale, claim) = cart_context(&req)?;
    edit_item(&state, &auth, claim, cart_id, locale.channel_id, item_id, 0).await
}

async fn edit_item(
    state: &crate::state::AppState,
    auth: &RequestAuth,
    claim: Option<IdempotencyClaim>,
    cart_id: Uuid,
    channel_id: Uuid,
    item_id: Uuid,
    quantity: i32,
) -> Result<Json<serde_json::Value>, ApiError> {
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, actor(auth));
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    if let Some(claim) = &claim {
        idempotency::mark_committed(&tx, claim.id).await?;
    }
    authorize_cart(&tx, cart_id, auth, channel_id).await?;
    let ports = &state.kernel.ports;
    let cart = if quantity == 0 {
        ecom_checkout::remove_item(&mut tx, ports, cart_id, item_id).await
    } else {
        ecom_checkout::update_item(&mut tx, ports, cart_id, item_id, quantity).await
    }
    .map_err(ApiError::from_workflow)?;
    edited_cart(state, &ctx, tx, cart, false).await
}

#[utoipa::path(post, path = "/api/v1/store/carts/{id}/associate", responses((status = 200, description = "Cart associated")), tag = "store")]
pub async fn cart_associate(
    State(state): State<crate::state::AppState>,
    Path(id): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cart_id = Uuid::parse_str(&id).map_err(|_| ApiError::not_found())?;
    let (auth, locale, claim) = cart_context(&req)?;
    let customer_id = auth.customer_id.ok_or_else(ApiError::authentication_required)?;
    let token = auth
        .cart_token
        .as_deref()
        .ok_or_else(ApiError::idempotency_unsupported)?;
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, actor(&auth));
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    if let Some(claim) = &claim {
        idempotency::mark_committed(&tx, claim.id).await?;
    }
    ecom_checkout::authorize(&tx, cart_id, Some(token), None)
        .await
        .map_err(ApiError::from_workflow)?;
    ecom_checkout::require_channel(&tx, cart_id, locale.channel_id)
        .await
        .map_err(ApiError::from_workflow)?;
    let cart = ecom_checkout::associate(&mut tx, &state.kernel.ports, cart_id, customer_id)
        .await
        .map_err(ApiError::from_workflow)?;
    edited_cart(&state, &ctx, tx, cart, false).await
}

/// Recomputes an authorized cart's totals and brings its delivery quote up to date.
async fn refresh_for(
    state: &crate::state::AppState,
    ctx: &TenantContext,
    auth: &RequestAuth,
    cart_id: Uuid,
    channel_id: Uuid,
) -> Result<(), ApiError> {
    let tx = state.db.begin_read(ctx).await.map_err(|_| ApiError::internal())?;
    authorize_cart(&tx, cart_id, auth, channel_id).await?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    ecom_checkout::refresh_totals(&state.db, &state.kernel.ports, ctx, cart_id)
        .await
        .map_err(ApiError::from_workflow)
}

async fn authorize_cart(
    tx: &ecom_kernel::Tx,
    cart_id: Uuid,
    auth: &RequestAuth,
    channel_id: Uuid,
) -> Result<(), ApiError> {
    ecom_checkout::authorize(tx, cart_id, auth.cart_token.as_deref(), auth.customer_id)
        .await
        .map_err(ApiError::from_workflow)?;
    ecom_checkout::require_channel(tx, cart_id, channel_id)
        .await
        .map_err(ApiError::from_workflow)
}

pub(super) fn cart_context(
    req: &axum::extract::Request,
) -> Result<(RequestAuth, LocaleContext, Option<IdempotencyClaim>), ApiError> {
    let auth = req
        .extensions()
        .get::<RequestAuth>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let locale = req
        .extensions()
        .get::<LocaleContext>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let claim = req.extensions().get::<IdempotencyClaim>().cloned();
    Ok((auth, locale, claim))
}

pub(super) fn actor(auth: &RequestAuth) -> String {
    if let Some(customer_id) = auth.customer_id {
        format!("customer:{customer_id}")
    } else if let Some(api_key_id) = auth.api_key_id {
        format!("api_key:{api_key_id}")
    } else {
        "storefront".into()
    }
}

fn parse_update(body: &serde_json::Value) -> Result<ecom_checkout::UpdateCart, ApiError> {
    let email = body.get("email").and_then(|value| value.as_str()).map(str::to_string);
    let delivery_method_id = body
        .get("delivery_method_id")
        .and_then(|value| value.as_str())
        .map(Uuid::parse_str)
        .transpose()
        .map_err(|_| ApiError::validation())?;
    let shipping_address = match body.get("shipping_address") {
        Some(value) if !value.is_null() => Some(ecom_checkout::AddressInput {
            first_name: value["first_name"].as_str().map(str::to_string),
            last_name: value["last_name"].as_str().map(str::to_string),
            address1: value["address1"].as_str().map(str::to_string),
            address2: value["address2"].as_str().map(str::to_string),
            state_code: value["state_code"].as_str().map(str::to_string),
            city: value["city"].as_str().unwrap_or("").to_string(),
            postal_code: value["postal_code"].as_str().map(str::to_string),
            country_code: value["country_code"].as_str().unwrap_or("").to_string(),
        }),
        _ => None,
    };
    let preferred_stock_location_id = match body.get("preferred_stock_location_id") {
        None => None,
        Some(serde_json::Value::Null) => Some(None),
        Some(value) => Some(Some(
            value
                .as_str()
                .and_then(|raw| Uuid::parse_str(raw).ok())
                .ok_or_else(|| ApiError::validation().with_field("preferred_stock_location_id", "is not an id"))?,
        )),
    };
    let company_id = match body.get("company_id") {
        None => None,
        Some(serde_json::Value::Null) => Some(None),
        Some(value) => Some(Some(
            value
                .as_str()
                .and_then(|raw| Uuid::parse_str(raw).ok())
                .ok_or_else(|| ApiError::validation().with_field("company_id", "is not an id"))?,
        )),
    };
    let po_number = match body.get("po_number") {
        None => None,
        Some(serde_json::Value::Null) => Some(None),
        Some(value) => Some(Some(
            value
                .as_str()
                .ok_or_else(|| ApiError::validation().with_field("po_number", "is invalid"))?
                .to_string(),
        )),
    };
    Ok(ecom_checkout::UpdateCart {
        preferred_stock_location_id,
        email,
        shipping_address,
        saved_shipping_address: None,
        delivery_method_id,
        company_id,
        po_number,
    })
}

fn expected_amount_due(body: &serde_json::Value) -> Result<Option<&str>, ApiError> {
    match body.get("expected_amount_due") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(due)) => Ok(Some(due)),
        Some(_) => Err(ApiError::validation()),
    }
}

#[utoipa::path(post, path = "/api/v1/store/carts/{id}/payments", responses((status = 201, description = "Checkout payment created")), tag = "store")]
pub async fn cart_payment(
    State(state): State<crate::state::AppState>,
    Path(id): Path<String>,
    req: axum::extract::Request,
) -> Result<impl IntoResponse, ApiError> {
    let cart_id = Uuid::parse_str(&id).map_err(|_| ApiError::not_found())?;
    let (auth, locale, claim) = cart_context(&req)?;
    let bytes = axum::body::to_bytes(req.into_body(), 64 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let body: serde_json::Value = if bytes.is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?
    };
    let method_id = body
        .get("payment_method_id")
        .and_then(|value| value.as_str())
        .map(Uuid::parse_str)
        .transpose()
        .map_err(|_| ApiError::validation())?;
    let expected_due = expected_amount_due(&body)?;
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, actor(&auth));
    let read = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    authorize_cart(&read, cart_id, &auth, locale.channel_id).await?;
    read.commit().await.map_err(|_| ApiError::internal())?;
    let checked = sessions::check_method(&state, &ctx, &auth, cart_id, method_id).await?;
    let mut attempts = 0;
    let mut tx = loop {
        attempts += 1;
        refresh_for(&state, &ctx, &auth, cart_id, locale.channel_id).await?;
        let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
        if let Some(claim) = &claim {
            idempotency::mark_committed(&tx, claim.id).await?;
        }
        authorize_cart(&tx, cart_id, &auth, locale.channel_id).await?;
        let ports = &state.kernel.ports;
        ports.cart.lock(&mut tx, cart_id).await.map_err(ApiError::from_workflow)?;
        if !ecom_checkout::delivery_stale(&tx, ports, cart_id)
            .await
            .map_err(ApiError::from_workflow)?
        {
            break tx;
        }
        tx.rollback().await.map_err(|_| ApiError::internal())?;
        if attempts == 3 {
            return Err(ApiError::from_workflow(ecom_kernel::ports::dto::WorkflowError::new(
                "cart_changed",
                "cart delivery keeps changing",
            )));
        }
    };
    let chosen = match checked {
        Some(mut checked) => {
            checked.check(&tx, cart_id).await?;
            Some(checked.method)
        }
        None => {
            // A method enabled since the check was never looked at.
            if !ecom_payments::sessions::owes_nothing(&tx, cart_id).await.map_err(ApiError::from_workflow)? {
                return Err(ApiError::from_workflow(ecom_kernel::ports::dto::WorkflowError::new(
                    "payment_method_unavailable",
                    "payment method is unavailable",
                )));
            }
            method_id
        }
    };
    if let ecom_checkout::Prepared::Lost(err) = ecom_checkout::prepare_payment(&mut tx, &state.kernel.ports, cart_id, auth.customer_id, expected_due)
        .await
        .map_err(ApiError::from_workflow)?
    {
        tx.commit().await.map_err(|_| ApiError::internal())?;
        return Err(ApiError::from_workflow(err));
    }
    let payment = ecom_payments::create_for_cart(
        &mut tx,
        &state.kernel.ports,
        cart_id,
        chosen,
        // Shoppers cannot reach the provider's test hooks.
        None,
    )
    .await
    .map_err(ApiError::from_workflow)?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    if payment.status == ecom_payments::NOT_REQUIRED {
        return Ok((
            StatusCode::OK,
            Json(serde_json::json!({
                "id": null,
                "payment_method_id": method_id,
                "status": payment.status,
                "amount": payment.amount,
                "currency": payment.currency,
            })),
        ));
    }
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "id": payment.id,
            "payment_method_id": payment.payment_method_id,
            "status": payment.status,
            "amount": payment.amount,
            "currency": payment.currency,
        })),
    ))
}

#[utoipa::path(post, path = "/api/v1/store/carts/{id}/complete", responses((status = 200, description = "Cart completed")), tag = "store")]
pub async fn cart_complete(
    State(state): State<crate::state::AppState>,
    Path(id): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cart_id = Uuid::parse_str(&id).map_err(|_| ApiError::not_found())?;
    let (auth, locale, _) = cart_context(&req)?;
    let bytes = axum::body::to_bytes(req.into_body(), 64 * 1024)
        .await
        .map_err(|_| ApiError::validation())?;
    let body: serde_json::Value = if bytes.is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_slice(&bytes).map_err(|_| ApiError::validation())?
    };
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, actor(&auth));
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    authorize_cart(&tx, cart_id, &auth, locale.channel_id).await?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    let expected = body
        .get("expected_total")
        .and_then(|value| value.as_str());
    let expected = ecom_checkout::Expected { total: expected, amount_due: expected_amount_due(&body)? };
    let completed = ecom_checkout::complete_expecting(
        &state.db,
        &state.kernel.ports,
        &ctx,
        cart_id,
        auth.cart_token.as_deref(),
        auth.customer_id,
        expected,
    )
    .await;
    let order = match completed {
        Ok(order) => order,
        Err(err) => {
            if err.code == "checkout_incomplete" {
                // A session payment on a cart that can no longer check out goes back to the shopper.
                sessions::payments(&state)
                    .release_blocked(&ctx, &state.kernel.ports, cart_id, None)
                    .await
                    .map_err(ApiError::from_workflow)?;
            }
            let mut err = ApiError::from_workflow(err);
            if err.code == "checkout_incomplete" {
                ecom_checkout::refresh_delivery(&state.db, &state.kernel.ports, &ctx, cart_id)
                    .await
                    .map_err(ApiError::from_workflow)?;
                let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
                let cart = ecom_checkout::get(&tx, &state.kernel.ports, cart_id, true)
                    .await
                    .map_err(ApiError::from_workflow)?;
                tx.commit().await.map_err(|_| ApiError::internal())?;
                err.details.insert("requirements".into(), purchase::requirements_json(&cart.requirements));
            }
            return Err(err);
        }
    };
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    let order = ecom_orders::load_order(&tx, order.order_id)
        .await
        .map_err(ApiError::from_workflow)?;
    let order = purchase::store_order_detail(&state, tx, &order).await?;
    Ok(Json(serde_json::json!({ "kind": "order", "order": order })))
}

#[utoipa::path(get, path = "/api/v1/store/orders/{id}", responses((status = 200, description = "Store order")), tag = "store")]
pub async fn order_show(
    State(state): State<crate::state::AppState>,
    Path(id): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let order_id = Uuid::parse_str(&id).map_err(|_| ApiError::not_found())?;
    let (auth, locale, _) = cart_context(&req)?;
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, actor(&auth));
    let tx = state.db.begin_read(&ctx).await.map_err(|_| ApiError::internal())?;
    ecom_orders::authorize_shopper(&tx, order_id, auth.cart_token.as_deref(), auth.customer_id)
        .await
        .map_err(ApiError::from_workflow)?;
    let order = ecom_orders::load_order(&tx, order_id)
        .await
        .map_err(ApiError::from_workflow)?;
    if order.channel_id != locale.channel_id {
        return Err(ApiError::not_found());
    }
    purchase::store_order_detail(&state, tx, &order).await.map(Json)
}

#[utoipa::path(post, path = "/api/v1/store/orders/{id}/cancel", responses((status = 200, description = "Order canceled")), tag = "store")]
pub async fn order_cancel(
    State(state): State<crate::state::AppState>,
    Path(id): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let order_id = Uuid::parse_str(&id).map_err(|_| ApiError::not_found())?;
    let (auth, locale, claim) = cart_context(&req)?;
    let store_id = auth.store_id.ok_or_else(ApiError::authentication_required)?;
    let ctx = TenantContext::new(store_id, actor(&auth));
    let mut tx = state.db.begin(&ctx).await.map_err(|_| ApiError::internal())?;
    if let Some(claim) = &claim {
        idempotency::mark_committed(&tx, claim.id).await?;
    }
    ecom_orders::authorize_shopper(&tx, order_id, auth.cart_token.as_deref(), auth.customer_id)
        .await
        .map_err(ApiError::from_workflow)?;
    let current = ecom_orders::load_order(&tx, order_id)
        .await
        .map_err(ApiError::from_workflow)?;
    if current.channel_id != locale.channel_id {
        return Err(ApiError::not_found());
    }
    let order = ecom_orders::shopper_cancel_order(&mut tx, &state.kernel.ports, order_id)
        .await
        .map_err(ApiError::from_workflow)?;
    purchase::store_order_detail(&state, tx, &order).await.map(Json)
}
