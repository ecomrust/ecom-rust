//! Staff administration of payment methods and their sealed provider secrets.

use std::collections::BTreeMap;

use ecom_kernel::ports::Ports;
use ecom_kernel::ports::dto::{ProviderRef, WorkflowError};
use ecom_kernel::{ProviderInfo, Tx};
use sea_orm::QueryResult;
use serde_json::json;
use uuid::Uuid;

use crate::bindings::{WEBHOOK, WEBHOOK_SECRET};
use crate::internal;
use crate::sessions::requires_session;
use crate::sql::{self, Res, args};

/// A payment method as staff see it. Secrets are masked.
#[derive(Clone, Debug)]
pub struct Method {
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub provider: String,
    pub active: bool,
    pub secrets: BTreeMap<String, String>,
    pub webhook: Option<Uuid>,
    pub session_required: bool,
    pub storefront_adapter: Option<String>,
}

#[derive(Default)]
pub struct MethodInput {
    pub name: Option<String>,
    pub description: Option<Option<String>>,
    pub active: Option<bool>,
    /// Blank values keep what is stored.
    pub secrets: BTreeMap<String, String>,
}

fn not_found() -> WorkflowError {
    WorkflowError::new("not_found", "payment method was not found")
}

fn text(field: &'static str, raw: &str, limit: usize) -> Res<String> {
    let value = raw.trim();
    if value.chars().count() > limit || value.chars().any(|c| c == '\0') {
        return Err(WorkflowError::invalid(field, format!("{field} is invalid")));
    }
    Ok(value.to_string())
}

fn name(raw: &str) -> Res<String> {
    let value = text("name", raw, 100)?;
    if value.is_empty() {
        return Err(WorkflowError::invalid("name", "name is required"));
    }
    Ok(value)
}

fn description(raw: Option<&str>) -> Res<Option<String>> {
    let value = text("description", raw.unwrap_or_default(), 500)?;
    Ok((!value.is_empty()).then_some(value))
}

/// The `plugin:key` name of a provider.
pub fn canonical(info: &ProviderInfo) -> String {
    format!("{}:{}", info.plugin_id, info.key)
}

/// Installed payment providers staff may add methods for.
pub async fn providers(plugins: &ecom_kernel::Plugins) -> Vec<ProviderInfo> {
    let mut found = plugins.providers("payment").await;
    found.retain(|info| !info.features.iter().any(|f| f == "admin_hidden"));
    found.sort_by_key(canonical);
    found
}

fn binding(info: &ProviderInfo) -> ProviderRef {
    ProviderRef { plugin_id: info.plugin_id.clone(), provider: info.key.clone() }
}

/// The secrets to store, checked against those the provider declares.
fn secrets(info: &ProviderInfo, given: BTreeMap<String, String>, stored: &BTreeMap<String, String>) -> Res<BTreeMap<String, String>> {
    let invalid = |message: String| WorkflowError::invalid("secrets", message);
    let mut out = BTreeMap::new();
    for (key, value) in given {
        let (key, value) = (key.trim(), value.trim());
        if !info.secrets.iter().any(|declared| declared == key) {
            return Err(invalid("unknown secret".into()));
        }
        if value.is_empty() || stored.get(key).is_some_and(|masked| masked == value) {
            continue;
        }
        if value.len() > 1024 || value.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(invalid(format!("{key} is invalid")));
        }
        if out.insert(key.to_string(), value.to_string()).is_some() {
            return Err(invalid(format!("{key} is repeated")));
        }
    }
    Ok(out)
}

const COLUMNS: &str = "SELECT id, name, description, provider, active FROM payment_methods WHERE store_id = $1 AND deleted_at IS NULL AND provider <> 'store_credit'";

fn method_of(tx: &Tx, row: &QueryResult) -> Res<Method> {
    Ok(Method {
        id: sql::id(tx, row, "id")?,
        name: sql::get(row, "name")?,
        description: sql::get(row, "description")?,
        provider: sql::get(row, "provider")?,
        active: sql::flag(row, "active")?,
        secrets: BTreeMap::new(),
        webhook: None,
        session_required: false,
        storefront_adapter: None,
    })
}

/// Every method of the store, without provider details.
pub async fn list(tx: &Tx) -> Res<Vec<Method>> {
    let rows = sql::all(tx, &format!("{COLUMNS} ORDER BY position, id"), vec![]).await?;
    rows.iter().map(|row| method_of(tx, row)).collect()
}

/// A method without provider details.
pub async fn get(tx: &Tx, id: Uuid) -> Res<Method> {
    let row = sql::one(tx, &format!("{COLUMNS} AND id = $2"), args![id]).await?.ok_or_else(not_found)?;
    method_of(tx, &row)
}

async fn locked(tx: &Tx, id: Uuid) -> Res<Method> {
    if tx.dialect() == ecom_db::Dialect::Sqlite {
        sql::exec(tx, "UPDATE payment_methods SET updated_at = updated_at WHERE store_id = $1 AND id = $2", args![id]).await?;
    }
    let row = sql::one(tx, &format!("{COLUMNS} AND id = $2 FOR UPDATE"), args![id]).await?.ok_or_else(not_found)?;
    method_of(tx, &row)
}

/// Whether a method is offered, holding it against changes until this transaction ends.
pub(crate) async fn hold(tx: &Tx, id: Uuid) -> Res<bool> {
    let lock = if tx.dialect() == ecom_db::Dialect::Postgres { " FOR SHARE" } else { "" };
    let row = sql::one(
        tx,
        &format!(
            "SELECT id FROM payment_methods WHERE store_id = $1 AND id = $2 \
             AND active AND storefront_visible AND deleted_at IS NULL{lock}"
        ),
        args![id],
    )
    .await?;
    Ok(row.is_some())
}

/// Fill in what the method's provider declares, its masked secrets, and its webhook endpoint.
pub async fn describe(tx: &Tx, ports: &Ports, mut method: Method, info: Option<&ProviderInfo>) -> Res<Method> {
    let Some(info) = info else {
        if crate::provider_key(&method.provider) == "offline" {
            method.provider = "ecom.payments:offline".into();
        }
        return Ok(method);
    };
    method.provider = canonical(info);
    let owner = method.id.to_string();
    method.session_required = requires_session(info);
    method.storefront_adapter = info.storefront_adapter.clone();
    if !info.secrets.is_empty() {
        method.secrets = ports.provider_binding.masked_secrets(tx, &binding(info), &owner).await?;
    }
    let row = sql::one(
        tx,
        "SELECT e.id FROM plugin_webhook_endpoints e JOIN store_plugins p ON p.store_id = e.store_id AND p.id = e.store_plugin_id \
         JOIN plugin_installations i ON i.id = p.plugin_id \
         WHERE e.store_id = $1 AND i.key = $2 AND e.webhook = $3 AND e.binding_ref = $4",
        args![info.plugin_id.as_str(), WEBHOOK, owner],
    )
    .await?;
    method.webhook = row.map(|row| sql::id(tx, &row, "id")).transpose()?;
    Ok(method)
}

async fn emit(tx: &mut Tx, event: &str, id: Uuid) -> Res<()> {
    tx.emit(event, &json!({ "payment_method_id": id }).to_string()).await.map_err(internal)?;
    Ok(())
}

/// Create a method on the provider `info` describes.
pub async fn create(tx: &mut Tx, ports: &Ports, info: Option<&ProviderInfo>, input: MethodInput) -> Res<Method> {
    let info = info.ok_or_else(|| WorkflowError::new("unknown_provider", "payment provider is not installed"))?;
    if info.features.iter().any(|f| f == "admin_hidden") {
        return Err(WorkflowError::new("unknown_provider", "payment provider is not available"));
    }
    let name = name(input.name.as_deref().unwrap_or_default())?;
    let description = description(input.description.flatten().as_deref())?;
    let secrets = secrets(info, input.secrets, &BTreeMap::new())?;
    // A webhook secret is issued only once the endpoint exists, so it may follow later.
    if let Some(missing) = info.secrets.iter().find(|key| *key != WEBHOOK_SECRET && !secrets.contains_key(*key)) {
        return Err(WorkflowError::invalid("secrets", format!("{missing} is required")));
    }
    let id = Uuid::now_v7();
    sql::exec(
        tx,
        "INSERT INTO payment_methods (id, store_id, name, description, provider, active, position, created_at, updated_at) \
         SELECT $2, $1, $3, $4, $5, $6, COALESCE(MAX(position) + 1, 0), now(), now() FROM payment_methods WHERE store_id = $1",
        args![id, name, description, canonical(info), input.active.unwrap_or(true)],
    )
    .await?;
    let owner = id.to_string();
    if !secrets.is_empty() {
        ports.provider_binding.set_secrets(tx, &binding(info), &owner, &secrets).await?;
    }
    if info.features.iter().any(|f| f == "webhooks") {
        ports.provider_binding.ensure_webhook(tx, &binding(info), &owner).await?;
    }
    emit(tx, "payment_method.created", id).await?;
    let method = get(tx, id).await?;
    describe(tx, ports, method, Some(info)).await
}

pub async fn update(tx: &mut Tx, ports: &Ports, id: Uuid, info: Option<&ProviderInfo>, input: MethodInput) -> Res<Method> {
    let current = locked(tx, id).await?;
    let name = match &input.name {
        Some(raw) => name(raw)?,
        None => current.name,
    };
    let description = match &input.description {
        Some(raw) => description(raw.as_deref())?,
        None => current.description,
    };
    let active = input.active.unwrap_or(current.active);
    if !input.secrets.is_empty() {
        let info = info.ok_or_else(|| WorkflowError::new("unknown_provider", "payment provider is not installed"))?;
        let owner = id.to_string();
        let stored = ports.provider_binding.masked_secrets(tx, &binding(info), &owner).await?;
        let secrets = secrets(info, input.secrets, &stored)?;
        if !secrets.is_empty() {
            ports.provider_binding.set_secrets(tx, &binding(info), &owner, &secrets).await?;
        }
    }
    sql::exec(
        tx,
        "UPDATE payment_methods SET name = $3, description = $4, active = $5, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id, name, description, active],
    )
    .await?;
    emit(tx, "payment_method.updated", id).await?;
    let method = get(tx, id).await?;
    describe(tx, ports, method, info).await
}

/// Retire a method. Its secrets stay so later refunds of its payments still work.
pub async fn delete(tx: &mut Tx, id: Uuid) -> Res<()> {
    locked(tx, id).await?;
    let open = sql::one(
        tx,
        "SELECT p.id FROM payments p WHERE p.store_id = $1 AND p.payment_method_id = $2 AND ( \
           p.status IN ('processing', 'pending', 'requested') \
           OR (p.status = 'failed' AND p.operation = 'capture') \
           OR (p.unapplied_at IS NOT NULL AND p.voided_at IS NULL AND NOT p.needs_review) \
           OR EXISTS (SELECT 1 FROM refunds r WHERE r.store_id = $1 AND r.payment_id = p.id AND r.status = 'requested' \
             AND NOT (p.unapplied_at IS NOT NULL AND p.needs_review))) \
         UNION ALL SELECT s.id FROM payment_sessions s WHERE s.store_id = $1 AND s.payment_method_id = $2 \
           AND s.deleted_at IS NULL AND s.status IN ('pending', 'processing') LIMIT 1",
        args![id],
    )
    .await?;
    if open.is_some() {
        return Err(WorkflowError::new("payment_method_in_use", "payments are still open on this method"));
    }
    sql::exec(
        tx,
        "UPDATE payment_methods SET deleted_at = now(), active = FALSE, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![id],
    )
    .await?;
    emit(tx, "payment_method.deleted", id).await
}
