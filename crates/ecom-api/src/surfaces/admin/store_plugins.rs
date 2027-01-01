use crate::error::ApiError;
use crate::middleware::RequestAuth;
use crate::state::AppState;
use axum::Json;
use axum::extract::{Path, State};
use sea_orm::ConnectionTrait;
use serde_json::Value;

fn tenant(req: &axum::extract::Request) -> Result<ecom_kernel::TenantContext, ApiError> {
    super::admin_tenant(req)
}

fn map_plugin(err: ecom_kernel::PluginInvokeError) -> ApiError {
    match err.code {
        "plugin_not_installed" => ApiError::new(
            axum::http::StatusCode::NOT_FOUND,
            "plugin_not_installed",
            "This plugin is not installed",
        ),
        "plugin_not_active" => ApiError::new(
            axum::http::StatusCode::CONFLICT,
            "plugin_not_active",
            "This plugin version is not active yet",
        ),
        "invalid_package" => ApiError::new(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_config",
            "These plugin settings are not valid",
        ),
        "access_denied" | "capability_denied" => ApiError::access_denied(),
        "conflict" => ApiError::new(
            axum::http::StatusCode::CONFLICT,
            "conflict",
            "Someone else changed these settings",
        ),
        "plugin_unavailable" => ApiError::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "plugin_unavailable",
            "Plugin is unavailable",
        ),
        _ => ApiError::new(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_config",
            "These plugin settings are not valid",
        ),
    }
}

fn claim_id(req: &axum::extract::Request) -> Option<uuid::Uuid> {
    req.extensions()
        .get::<crate::idempotency::IdempotencyClaim>()
        .map(|claim| claim.id)
}

async fn mark_claim(
    state: &AppState,
    ctx: &ecom_kernel::TenantContext,
    claim: Option<uuid::Uuid>,
) -> Result<(), ApiError> {
    let tx = state
        .db
        .begin(ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    if let Some(id) = claim {
        crate::idempotency::mark_committed(&tx, id).await?;
    }
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(())
}

pub async fn store_plugins_index(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<Json<Value>, ApiError> {
    let ctx = tenant(&req)?;
    state
        .kernel
        .plugins
        .list_store_plugins(&ctx)
        .await
        .map(Json)
        .map_err(map_plugin)
}

pub async fn store_plugins_show(
    State(state): State<AppState>,
    Path(plugin): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<Value>, ApiError> {
    let ctx = tenant(&req)?;
    state
        .kernel
        .plugins
        .store_plugin_detail(&ctx, &plugin)
        .await
        .map(Json)
        .map_err(map_plugin)
}

pub async fn store_plugins_capabilities(
    State(state): State<AppState>,
    Path(plugin): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<Value>, ApiError> {
    let ctx = tenant(&req)?;
    let claim = claim_id(&req);
    let body = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| ApiError::request_too_large())?;
    let parsed: Value = serde_json::from_slice(&body).map_err(|_| ApiError::validation())?;
    let decisions = parsed
        .get("decisions")
        .cloned()
        .ok_or_else(ApiError::validation)?;
    state
        .kernel
        .plugins
        .decide_plugin_capabilities(&plugin, decisions, "admin")
        .await
        .map_err(map_plugin)?;
    mark_claim(&state, &ctx, claim).await?;
    state
        .kernel
        .plugins
        .store_plugin_detail(&ctx, &plugin)
        .await
        .map(Json)
        .map_err(map_plugin)
}

pub async fn store_plugins_enable(
    State(state): State<AppState>,
    Path(plugin): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<Value>, ApiError> {
    let ctx = tenant(&req)?;
    let claim = claim_id(&req);
    let body = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| ApiError::request_too_large())?;
    let parsed: Value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap_or(Value::Null)
    };
    let config = parsed.get("config").cloned();
    let secrets = parsed.get("secrets").cloned();
    state
        .kernel
        .plugins
        .enable_store_plugin(&ctx, &plugin, config)
        .await
        .map_err(map_plugin)?;
    if let Some(secrets) = secrets {
        store_secrets(&state, &ctx, &plugin, &secrets).await?;
    }
    mark_claim(&state, &ctx, claim).await?;
    state
        .kernel
        .plugins
        .store_plugin_detail(&ctx, &plugin)
        .await
        .map(Json)
        .map_err(map_plugin)
}

pub async fn store_plugins_disable(
    State(state): State<AppState>,
    Path(plugin): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<Value>, ApiError> {
    let ctx = tenant(&req)?;
    let claim = claim_id(&req);
    let detail = state
        .kernel
        .plugins
        .disable_store_plugin(&ctx, &plugin)
        .await
        .map_err(map_plugin)?;
    mark_claim(&state, &ctx, claim).await?;
    Ok(Json(detail))
}

pub async fn store_plugins_config(
    State(state): State<AppState>,
    Path(plugin): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<Value>, ApiError> {
    let ctx = tenant(&req)?;
    let claim = claim_id(&req);
    let body = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| ApiError::request_too_large())?;
    let parsed: Value = serde_json::from_slice(&body).map_err(|_| ApiError::validation())?;
    let config = parsed.get("config").cloned().unwrap_or(json_object());
    let revision = parsed.get("revision").and_then(Value::as_i64);
    let secrets = parsed.get("secrets").cloned();
    state
        .kernel
        .plugins
        .configure_store_plugin(&ctx, &plugin, config, revision)
        .await
        .map_err(map_plugin)?;
    if let Some(secrets) = secrets {
        store_secrets(&state, &ctx, &plugin, &secrets).await?;
    }
    mark_claim(&state, &ctx, claim).await?;
    state
        .kernel
        .plugins
        .store_plugin_detail(&ctx, &plugin)
        .await
        .map(Json)
        .map_err(map_plugin)
}

pub async fn plugin_ui(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> Result<Json<Value>, ApiError> {
    let ctx = tenant(&req)?;
    let auth = req
        .extensions()
        .get::<RequestAuth>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let permissions: Vec<String> = auth.permissions.keys().map(str::to_string).collect();
    state
        .kernel
        .plugins
        .plugin_ui(
            &ctx,
            &permissions,
            state.settings.sandbox_origin.as_deref(),
        )
        .await
        .map(Json)
        .map_err(map_plugin)
}

pub async fn plugin_ui_data(
    State(state): State<AppState>,
    Path(plugin): Path<String>,
    req: axum::extract::Request,
) -> Result<Json<Value>, ApiError> {
    let ctx = tenant(&req)?;
    let auth = req
        .extensions()
        .get::<RequestAuth>()
        .cloned()
        .ok_or_else(ApiError::internal)?;
    let claim = claim_id(&req);
    let body = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .map_err(|_| ApiError::request_too_large())?;
    let parsed: Value = serde_json::from_slice(&body).map_err(|_| ApiError::validation())?;
    let permissions: Vec<String> = auth.permissions.keys().map(str::to_string).collect();
    state
        .kernel
        .plugins
        .plugin_ui_data(&ctx, &plugin, &permissions, parsed.clone())
        .await
        .map_err(map_plugin)?;
    let result = read_plugin_data(&state, &ctx, &parsed).await?;
    if matches!(
        parsed.get("op").and_then(Value::as_str),
        Some("create" | "update" | "delete")
    ) {
        mark_claim(&state, &ctx, claim).await?;
    }
    Ok(Json(result))
}

fn json_object() -> Value {
    Value::Object(Default::default())
}

async fn store_secrets(
    state: &AppState,
    ctx: &ecom_kernel::TenantContext,
    plugin: &str,
    secrets: &Value,
) -> Result<(), ApiError> {
    let Some(entries) = secrets.as_object() else {
        return Err(ApiError::validation());
    };
    let detail = state
        .kernel
        .plugins
        .store_plugin_detail(ctx, plugin)
        .await
        .map_err(map_plugin)?;
    let declared = detail["secret_keys"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let store_plugin = store_plugin_row(state, ctx, plugin).await?;
    for (key, value) in entries {
        if !declared.iter().any(|name| name.as_str() == Some(key)) {
            return Err(ApiError::validation());
        }
        let Some(plain) = value.as_str() else {
            return Err(ApiError::validation());
        };
        if plain.is_empty() || plain == "********" {
            continue;
        }
        let id = uuid::Uuid::now_v7();
        let hint = plain.chars().rev().take(4).collect::<String>().chars().rev().collect::<String>();
        let ciphertext = state
            .settings
            .secrets
            .seal(
                ctx.store_id(),
                "store_plugin_secrets",
                "ciphertext",
                id,
                plain.as_bytes(),
            )
            .map_err(|_| ApiError::internal())?;
        let tx = state.db.begin(ctx).await.map_err(|_| ApiError::internal())?;
        let backend = backend(tx.dialect());
        let delete = match tx.dialect() {
            ecom_db::Dialect::Postgres => {
                "DELETE FROM store_plugin_secrets WHERE store_id = $1::uuid AND store_plugin_id = $2::uuid AND binding_ref = '' AND key = $3"
            }
            ecom_db::Dialect::Sqlite => {
                "DELETE FROM store_plugin_secrets WHERE store_id = ? AND store_plugin_id = ? AND binding_ref = '' AND key = ?"
            }
        };
        tx.conn()
            .execute_raw(sea_orm::Statement::from_sql_and_values(
                backend,
                delete,
                [
                    uuid_val(tx.dialect(), ctx.store_id()),
                    uuid_val(tx.dialect(), store_plugin),
                    key.as_str().into(),
                ],
            ))
            .await
            .map_err(|_| ApiError::internal())?;
        let insert = match tx.dialect() {
            ecom_db::Dialect::Postgres => {
                "INSERT INTO store_plugin_secrets (id, store_id, store_plugin_id, binding_ref, key, ciphertext, hint, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, $3::uuid, '', $4, $5, $6, now(), now())"
            }
            ecom_db::Dialect::Sqlite => {
                "INSERT INTO store_plugin_secrets (id, store_id, store_plugin_id, binding_ref, key, ciphertext, hint, created_at, updated_at) \
                 VALUES (?, ?, ?, '', ?, ?, ?, datetime('now'), datetime('now'))"
            }
        };
        tx.conn()
            .execute_raw(sea_orm::Statement::from_sql_and_values(
                backend,
                insert,
                [
                    uuid_val(tx.dialect(), id),
                    uuid_val(tx.dialect(), ctx.store_id()),
                    uuid_val(tx.dialect(), store_plugin),
                    key.as_str().into(),
                    ciphertext.into(),
                    hint.into(),
                ],
            ))
            .await
            .map_err(|_| ApiError::internal())?;
        tx.commit().await.map_err(|_| ApiError::internal())?;
    }
    Ok(())
}

async fn store_plugin_row(
    state: &AppState,
    ctx: &ecom_kernel::TenantContext,
    plugin: &str,
) -> Result<uuid::Uuid, ApiError> {
    let tx = state
        .db
        .begin_read(ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT sp.id::text AS id FROM store_plugins sp \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE sp.store_id = $1::uuid AND i.key = $2"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT sp.id AS id FROM store_plugins sp \
             JOIN plugin_installations i ON i.id = sp.plugin_id \
             WHERE sp.store_id = ? AND i.key = ?"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), ctx.store_id()),
                plugin.into(),
            ],
        ))
        .await
        .map_err(|_| ApiError::internal())?;
    tx.commit().await.map_err(|_| ApiError::internal())?;
    let row = row.ok_or_else(ApiError::not_found)?;
    if tx_is_text(&row) {
        let id: String = row.try_get("", "id").map_err(|_| ApiError::internal())?;
        uuid::Uuid::parse_str(&id).map_err(|_| ApiError::internal())
    } else {
        let bytes: Vec<u8> = row.try_get("", "id").map_err(|_| ApiError::internal())?;
        uuid::Uuid::from_slice(&bytes).map_err(|_| ApiError::internal())
    }
}

fn tx_is_text(row: &sea_orm::QueryResult) -> bool {
    row.try_get::<String>("", "id").is_ok()
}

async fn read_plugin_data(
    state: &AppState,
    ctx: &ecom_kernel::TenantContext,
    call: &Value,
) -> Result<Value, ApiError> {
    let op = call.get("op").and_then(Value::as_str).unwrap_or("get");
    let resource = call
        .get("resource")
        .and_then(Value::as_str)
        .ok_or_else(ApiError::validation)?;
    if !matches!(op, "get" | "list") {
        return Err(ApiError::validation());
    }
    let tx = state
        .db
        .begin_read(ctx)
        .await
        .map_err(|_| ApiError::internal())?;
    let body = match (op, resource) {
        ("get", "products") => {
            let id = record_id(call)?;
            let product = ecom_catalog::get_product(&tx, &state.kernel.ports, id)
                .await
                .map_err(ApiError::from_workflow)?;
            json_record(product_json(&product))
        }
        ("list", "products") => {
            let products = ecom_catalog::list_products(&tx, &state.kernel.ports, None)
                .await
                .map_err(ApiError::from_workflow)?;
            serde_json::json!({ "data": products.iter().map(product_json).collect::<Vec<_>>() })
        }
        ("get", "orders") => {
            let id = record_id(call)?;
            let order = ecom_orders::admin_order(&tx, &state.kernel.ports, id)
                .await
                .map_err(ApiError::from_workflow)?;
            json_record(order_json(&order))
        }
        ("list", "orders") => {
            let orders = ecom_orders::admin_list_orders(&tx, &state.kernel.ports)
                .await
                .map_err(ApiError::from_workflow)?;
            serde_json::json!({ "data": orders.iter().map(order_json).collect::<Vec<_>>() })
        }
        ("get", "customers") => {
            let id = record_id(call)?;
            let customer = ecom_customers::show(&tx, id)
                .await
                .map_err(ApiError::from_workflow)?;
            json_record(customer_json(&customer))
        }
        ("list", "customers") => {
            let (customers, next) = ecom_customers::list(&tx, "", None, 50)
                .await
                .map_err(ApiError::from_workflow)?;
            serde_json::json!({
                "data": customers.iter().map(customer_json).collect::<Vec<_>>(),
                "next_cursor": next,
            })
        }
        _ => {
            tx.commit().await.map_err(|_| ApiError::internal())?;
            return Err(ApiError::validation());
        }
    };
    tx.commit().await.map_err(|_| ApiError::internal())?;
    Ok(body)
}

fn json_record(record: Value) -> Value {
    serde_json::json!({ "data": record })
}

fn record_id(call: &Value) -> Result<uuid::Uuid, ApiError> {
    call.get("id")
        .and_then(Value::as_str)
        .and_then(|id| uuid::Uuid::parse_str(id).ok())
        .ok_or_else(ApiError::validation)
}

fn product_json(product: &ecom_catalog::ProductView) -> Value {
    serde_json::json!({
        "id": product.id,
        "name": product.name,
        "slug": product.slug,
        "description": product.description,
        "status": product.status,
        "default_variant_id": product.default_variant_id,
        "category_ids": product.category_ids,
        "price": product.price.as_ref().map(|price| serde_json::json!({
            "amount": price.amount,
            "currency": price.currency,
        })),
        "created_at": product.created_at,
        "updated_at": product.updated_at,
    })
}

fn order_json(order: &ecom_orders::OrderBody) -> Value {
    serde_json::json!({
        "id": order.id,
        "number": order.number,
        "status": order.status,
        "payment_status": order.payment_status,
        "fulfillment_status": order.fulfillment_status,
        "email": order.email,
        "currency": order.currency,
        "total": order.total,
        "created_at": order.created_at,
    })
}

fn customer_json(customer: &ecom_customers::Customer) -> Value {
    serde_json::json!({
        "id": customer.id,
        "email": customer.email,
        "first_name": customer.first_name,
        "last_name": customer.last_name,
        "full_name": customer.full_name,
        "phone": customer.phone,
        "orders_count": customer.orders_count,
        "total_spent": customer.total_spent,
        "currency": customer.currency,
        "created_at": customer.created_at,
        "updated_at": customer.updated_at,
    })
}

fn backend(dialect: ecom_db::Dialect) -> sea_orm::DatabaseBackend {
    match dialect {
        ecom_db::Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
    }
}

fn uuid_val(dialect: ecom_db::Dialect, id: uuid::Uuid) -> sea_orm::Value {
    match dialect {
        ecom_db::Dialect::Postgres => id.to_string().into(),
        ecom_db::Dialect::Sqlite => id.as_bytes().to_vec().into(),
    }
}
