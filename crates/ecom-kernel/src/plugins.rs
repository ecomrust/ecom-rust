use std::any::Any;
use std::future::Future;
use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;

use crate::context::TenantContext;
use crate::ports::dto::{
    LevelInfo, PriceQuote, PriceRequest, ProviderRef, SearchRequest, TaxDestination, TaxRateInfo,
    WorkflowError,
};
use crate::ports::{InventoryPort, Ports, PricingPort, ProviderBindingPort, SearchPort};

tokio::task_local! {
    static PLUGIN_SNAPSHOT: PluginSnapshot;
}

/// Immutable plugin registry captured at the start of a request or job.
#[derive(Clone, Default)]
pub struct PluginSnapshot {
    generation: u64,
    payload: Option<Arc<dyn Any + Send + Sync>>,
}

impl std::fmt::Debug for PluginSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginSnapshot")
            .field("generation", &self.generation)
            .finish()
    }
}

impl PluginSnapshot {
    pub fn new(generation: u64) -> Self {
        Self {
            generation,
            payload: None,
        }
    }

    pub fn with_payload(generation: u64, payload: Arc<dyn Any + Send + Sync>) -> Self {
        Self {
            generation,
            payload: Some(payload),
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn payload<T: Any + Send + Sync>(&self) -> Option<&T> {
        self.payload.as_ref()?.downcast_ref()
    }
}

/// Runs `fut` with `snapshot` pinned for every plugin call on this task.
pub async fn with_plugin_snapshot<F, T>(snapshot: PluginSnapshot, fut: F) -> T
where
    F: Future<Output = T>,
{
    PLUGIN_SNAPSHOT.scope(snapshot, fut).await
}

/// Snapshot pinned on this task, if a request or job stored one.
pub fn current_plugin_snapshot() -> Option<PluginSnapshot> {
    PLUGIN_SNAPSHOT.try_with(Clone::clone).ok()
}

tokio::task_local! {
    static PLUGIN_CALL: PluginCall;
    static ENABLED_PLUGINS: Vec<String>;
}

/// Surface, actor, and currency of the request or job that started a plugin call.
#[derive(Clone, Debug)]
pub struct PluginCall {
    pub surface: String,
    pub actor_kind: String,
    pub actor_id: Option<String>,
    pub currency: String,
}

/// Runs `fut` with the call context a plugin guest should see.
pub async fn with_plugin_call<F, T>(call: PluginCall, fut: F) -> T
where
    F: Future<Output = T>,
{
    PLUGIN_CALL.scope(call, fut).await
}

/// Call context pinned on this task, if a request or job stored one.
pub fn current_plugin_call() -> Option<PluginCall> {
    PLUGIN_CALL.try_with(Clone::clone).ok()
}

/// Runs `fut` with the plugins the caller already found enabled on its transaction.
pub async fn with_enabled_plugins<F, T>(plugins: Vec<String>, fut: F) -> T
where
    F: Future<Output = T>,
{
    ENABLED_PLUGINS.scope(plugins, fut).await
}

/// Plugins the caller marked enabled, if this task stored that list.
pub fn current_enabled_plugins() -> Option<Vec<String>> {
    ENABLED_PLUGINS.try_with(Clone::clone).ok()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginInvokeError {
    pub code: &'static str,
    pub message: String,
}

impl PluginInvokeError {
    pub fn unavailable() -> Self {
        Self {
            code: "plugin_unavailable",
            message: "payment provider is unavailable".into(),
        }
    }
}

impl std::fmt::Display for PluginInvokeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for PluginInvokeError {}

/// One call to a provider export.
///
/// `payload` is the export's single argument after the context and binding, or an
/// object keyed by argument name when the export takes several. Record fields use
/// snake_case, variants are `"case"` or `{"case": value}`, and bytes are number arrays.
#[derive(Clone, Debug, Default)]
pub struct ProviderCall {
    /// Contract such as `payment`, `tax`, `delivery_rate`, or `email_delivery`.
    pub contract: String,
    /// `<plugin id>:<key>`, or the bare key of a bundled provider.
    pub provider: String,
    pub owner_id: Option<String>,
    pub config: Value,
    pub operation: String,
    pub idempotency_key: String,
    pub payload: Value,
}

/// What a provider's manifest declares.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderInfo {
    pub plugin_id: String,
    pub key: String,
    pub label: Option<String>,
    pub features: Vec<String>,
    pub storefront_adapter: Option<String>,
    pub secrets: Vec<String>,
}

/// Core data the plugin host serves to guests through its host imports.
#[async_trait::async_trait]
pub trait CoreServices: Send + Sync {
    async fn tax_rates(
        &self,
        tenant: &TenantContext,
        dest: &TaxDestination,
        categories: &[Uuid],
    ) -> Result<Vec<TaxRateInfo>, WorkflowError> {
        let _ = (tenant, dest, categories);
        Err(WorkflowError::unimplemented("CoreServices"))
    }

    async fn binding_secret(
        &self,
        tenant: &TenantContext,
        provider: &ProviderRef,
        owner: Option<&str>,
        key: &str,
    ) -> Result<Option<String>, WorkflowError> {
        let _ = (tenant, provider, owner, key);
        Ok(None)
    }

    async fn resolve_prices(
        &self,
        tenant: &TenantContext,
        currency: &str,
        items: &[(Uuid, u32)],
    ) -> Result<Vec<PriceQuote>, WorkflowError> {
        let _ = (tenant, currency, items);
        Err(WorkflowError::unimplemented("CoreServices"))
    }

    async fn stock_levels(
        &self,
        tenant: &TenantContext,
        variants: &[Uuid],
        location: Option<Uuid>,
    ) -> Result<Vec<LevelInfo>, WorkflowError> {
        let _ = (tenant, variants, location);
        Err(WorkflowError::unimplemented("CoreServices"))
    }

    async fn search_products(
        &self,
        tenant: &TenantContext,
        query: &str,
    ) -> Result<Vec<Uuid>, WorkflowError> {
        let _ = (tenant, query);
        Err(WorkflowError::unimplemented("CoreServices"))
    }
}

/// Serves host imports from the assembled ports.
pub struct PortServices {
    pricing: Arc<dyn PricingPort>,
    inventory: Arc<dyn InventoryPort>,
    search: Arc<dyn SearchPort>,
    bindings: Arc<dyn ProviderBindingPort>,
}

impl PortServices {
    pub fn new(ports: &Ports) -> Self {
        Self {
            pricing: ports.pricing.clone(),
            inventory: ports.inventory.clone(),
            search: ports.search.clone(),
            bindings: ports.provider_binding.clone(),
        }
    }
}

#[async_trait::async_trait]
impl CoreServices for PortServices {
    async fn tax_rates(
        &self,
        tenant: &TenantContext,
        dest: &TaxDestination,
        categories: &[Uuid],
    ) -> Result<Vec<TaxRateInfo>, WorkflowError> {
        self.pricing.tax_rates_for(tenant, dest, categories).await
    }

    async fn binding_secret(
        &self,
        tenant: &TenantContext,
        provider: &ProviderRef,
        owner: Option<&str>,
        key: &str,
    ) -> Result<Option<String>, WorkflowError> {
        self.bindings
            .binding_secret(tenant, provider, owner, key)
            .await
    }

    async fn resolve_prices(
        &self,
        tenant: &TenantContext,
        currency: &str,
        items: &[(Uuid, u32)],
    ) -> Result<Vec<PriceQuote>, WorkflowError> {
        let variant_ids = items.iter().map(|(id, _)| *id).collect();
        self.pricing
            .resolve_internal_prices(
                tenant,
                &PriceRequest {
                    variant_ids,
                    currency: currency.to_string(),
                },
            )
            .await
    }

    async fn stock_levels(
        &self,
        tenant: &TenantContext,
        variants: &[Uuid],
        location: Option<Uuid>,
    ) -> Result<Vec<LevelInfo>, WorkflowError> {
        self.inventory.stock_rows(tenant, variants, location).await
    }

    async fn search_products(
        &self,
        tenant: &TenantContext,
        query: &str,
    ) -> Result<Vec<Uuid>, WorkflowError> {
        Ok(self
            .search
            .database_search(
                tenant,
                &SearchRequest {
                    query: query.to_string(),
                },
            )
            .await?
            .product_ids)
    }
}

#[async_trait::async_trait]
pub trait PluginHost: Send + Sync {
    fn snapshot(&self) -> PluginSnapshot;

    /// Calls any provider export. A guest `plugin-error` keeps its kind as `code`,
    /// such as `refused` or `ambiguous`.
    async fn invoke_provider(
        &self,
        tenant: &TenantContext,
        call: ProviderCall,
    ) -> Result<Value, PluginInvokeError> {
        let _ = (tenant, call);
        Err(PluginInvokeError {
            code: "plugin_unavailable",
            message: "provider is unavailable".into(),
        })
    }

    async fn provider_info(&self, contract: &str, provider: &str) -> Option<ProviderInfo> {
        let _ = (contract, provider);
        None
    }

    /// Every installed provider of `contract`.
    async fn providers(&self, contract: &str) -> Vec<ProviderInfo> {
        let _ = contract;
        Vec::new()
    }

    fn attach_core_services(&self, services: Arc<dyn CoreServices>) {
        let _ = services;
    }

    /// Payment providers are invoked through this seam. Domains never import Wasmtime.
    /// The default keeps existing hosts compiling until a payments plugin is installed.
    async fn invoke_payment_provider(
        &self,
        provider: &str,
        operation: &str,
        input: &str,
    ) -> Result<String, PluginInvokeError> {
        let _ = (provider, operation, input);
        Err(PluginInvokeError::unavailable())
    }

    async fn dispatch_hook(
        &self,
        tenant: &TenantContext,
        point: &str,
        payload: Value,
    ) -> Result<Value, PluginInvokeError> {
        let _ = (tenant, point, payload);
        Ok(json!({ "order": [] }))
    }

    async fn handle_route(
        &self,
        tenant: &TenantContext,
        plugin: &str,
        surface: &str,
        method: &str,
        rest: &str,
        body: Option<Value>,
    ) -> Result<Value, PluginInvokeError> {
        let _ = (tenant, plugin, surface, method, rest, body);
        Err(PluginInvokeError {
            code: "record_not_found",
            message: "plugin was not found".into(),
        })
    }

    async fn run_plugin_job(
        &self,
        tenant: &TenantContext,
        payload: &Value,
    ) -> Result<Value, PluginInvokeError> {
        let _ = (tenant, payload);
        Err(PluginInvokeError::unavailable())
    }

    async fn compute_calculator(
        &self,
        tenant: &TenantContext,
        plugin: &str,
        key: &str,
        purchase: Value,
    ) -> Result<Value, PluginInvokeError> {
        let _ = (tenant, plugin, key, purchase);
        Err(PluginInvokeError::unavailable())
    }

    async fn checkout_requirements(
        &self,
        tenant: &TenantContext,
        cart: Value,
        completing: bool,
    ) -> Result<Vec<Value>, PluginInvokeError> {
        let _ = (tenant, cart, completing);
        Ok(Vec::new())
    }

    async fn admin_plugin_permissions(&self, tenant: &TenantContext) -> Vec<String> {
        let _ = tenant;
        Vec::new()
    }

    fn plugin_route_permission(
        &self,
        plugin: &str,
        surface: &str,
        method: &str,
        rest: &str,
    ) -> Option<String> {
        let _ = (plugin, surface, method, rest);
        None
    }

    fn plugin_route_access(
        &self,
        plugin: &str,
        surface: &str,
        method: &str,
        rest: &str,
    ) -> Option<String> {
        let _ = (plugin, surface, method, rest);
        None
    }

    async fn list_store_plugins(&self, tenant: &TenantContext) -> Result<Value, PluginInvokeError> {
        let _ = tenant;
        Ok(json!({ "data": [] }))
    }

    async fn store_plugin_detail(
        &self,
        tenant: &TenantContext,
        plugin: &str,
    ) -> Result<Value, PluginInvokeError> {
        let _ = (tenant, plugin);
        Err(PluginInvokeError {
            code: "plugin_not_installed",
            message: "plugin is not installed".into(),
        })
    }

    async fn decide_plugin_capabilities(
        &self,
        plugin: &str,
        decisions: Value,
        decided_by: &str,
    ) -> Result<(), PluginInvokeError> {
        let _ = (plugin, decisions, decided_by);
        Err(PluginInvokeError::unavailable())
    }

    async fn enable_store_plugin(
        &self,
        tenant: &TenantContext,
        plugin: &str,
        config: Option<Value>,
    ) -> Result<Value, PluginInvokeError> {
        let _ = (tenant, plugin, config);
        Err(PluginInvokeError::unavailable())
    }

    async fn disable_store_plugin(
        &self,
        tenant: &TenantContext,
        plugin: &str,
    ) -> Result<Value, PluginInvokeError> {
        let _ = (tenant, plugin);
        Err(PluginInvokeError::unavailable())
    }

    async fn configure_store_plugin(
        &self,
        tenant: &TenantContext,
        plugin: &str,
        config: Value,
        revision: Option<i64>,
    ) -> Result<Value, PluginInvokeError> {
        let _ = (tenant, plugin, config, revision);
        Err(PluginInvokeError::unavailable())
    }

    async fn plugin_ui(
        &self,
        tenant: &TenantContext,
        permissions: &[String],
        sandbox_origin: Option<&str>,
        locale: &str,
    ) -> Result<Value, PluginInvokeError> {
        let _ = (tenant, permissions, sandbox_origin, locale);
        Ok(json!({ "generation": 0, "plugins": [] }))
    }

    async fn plugin_ui_data(
        &self,
        tenant: &TenantContext,
        plugin: &str,
        permissions: &[String],
        call: Value,
    ) -> Result<Value, PluginInvokeError> {
        let _ = (tenant, plugin, permissions, call);
        Err(PluginInvokeError {
            code: "access_denied",
            message: "plugin data is unavailable".into(),
        })
    }

    async fn plugin_screen_file(
        &self,
        plugin_label: &str,
        digest: &str,
        path: &str,
    ) -> Option<(String, Vec<u8>)> {
        let _ = (plugin_label, digest, path);
        None
    }
}

#[derive(Clone)]
pub struct Plugins {
    inner: Arc<dyn PluginHost>,
}

impl Plugins {
    pub fn new(inner: Arc<dyn PluginHost>) -> Self {
        Self { inner }
    }

    pub fn snapshot(&self) -> PluginSnapshot {
        self.inner.snapshot()
    }

    pub async fn invoke_provider(
        &self,
        tenant: &TenantContext,
        call: ProviderCall,
    ) -> Result<Value, PluginInvokeError> {
        self.inner.invoke_provider(tenant, call).await
    }

    pub async fn provider_info(&self, contract: &str, provider: &str) -> Option<ProviderInfo> {
        self.inner.provider_info(contract, provider).await
    }

    pub async fn providers(&self, contract: &str) -> Vec<ProviderInfo> {
        self.inner.providers(contract).await
    }

    pub fn attach_core_services(&self, services: Arc<dyn CoreServices>) {
        self.inner.attach_core_services(services)
    }

    pub async fn invoke_payment_provider(
        &self,
        provider: &str,
        operation: &str,
        input: &str,
    ) -> Result<String, PluginInvokeError> {
        self.inner
            .invoke_payment_provider(provider, operation, input)
            .await
    }

    pub async fn dispatch_hook(
        &self,
        tenant: &TenantContext,
        point: &str,
        payload: Value,
    ) -> Result<Value, PluginInvokeError> {
        self.inner.dispatch_hook(tenant, point, payload).await
    }

    pub async fn handle_route(
        &self,
        tenant: &TenantContext,
        plugin: &str,
        surface: &str,
        method: &str,
        rest: &str,
        body: Option<Value>,
    ) -> Result<Value, PluginInvokeError> {
        self.inner
            .handle_route(tenant, plugin, surface, method, rest, body)
            .await
    }

    pub async fn run_plugin_job(
        &self,
        tenant: &TenantContext,
        payload: &Value,
    ) -> Result<Value, PluginInvokeError> {
        self.inner.run_plugin_job(tenant, payload).await
    }

    pub async fn compute_calculator(
        &self,
        tenant: &TenantContext,
        plugin: &str,
        key: &str,
        purchase: Value,
    ) -> Result<Value, PluginInvokeError> {
        self.inner
            .compute_calculator(tenant, plugin, key, purchase)
            .await
    }

    pub async fn checkout_requirements(
        &self,
        tenant: &TenantContext,
        cart: Value,
        completing: bool,
    ) -> Result<Vec<Value>, PluginInvokeError> {
        self.inner
            .checkout_requirements(tenant, cart, completing)
            .await
    }

    pub async fn admin_plugin_permissions(&self, tenant: &TenantContext) -> Vec<String> {
        self.inner.admin_plugin_permissions(tenant).await
    }

    pub fn plugin_route_permission(
        &self,
        plugin: &str,
        surface: &str,
        method: &str,
        rest: &str,
    ) -> Option<String> {
        self.inner
            .plugin_route_permission(plugin, surface, method, rest)
    }

    pub fn plugin_route_access(
        &self,
        plugin: &str,
        surface: &str,
        method: &str,
        rest: &str,
    ) -> Option<String> {
        self.inner
            .plugin_route_access(plugin, surface, method, rest)
    }

    pub async fn list_store_plugins(&self, tenant: &TenantContext) -> Result<Value, PluginInvokeError> {
        self.inner.list_store_plugins(tenant).await
    }

    pub async fn store_plugin_detail(
        &self,
        tenant: &TenantContext,
        plugin: &str,
    ) -> Result<Value, PluginInvokeError> {
        self.inner.store_plugin_detail(tenant, plugin).await
    }

    pub async fn decide_plugin_capabilities(
        &self,
        plugin: &str,
        decisions: Value,
        decided_by: &str,
    ) -> Result<(), PluginInvokeError> {
        self.inner
            .decide_plugin_capabilities(plugin, decisions, decided_by)
            .await
    }

    pub async fn enable_store_plugin(
        &self,
        tenant: &TenantContext,
        plugin: &str,
        config: Option<Value>,
    ) -> Result<Value, PluginInvokeError> {
        self.inner.enable_store_plugin(tenant, plugin, config).await
    }

    pub async fn disable_store_plugin(
        &self,
        tenant: &TenantContext,
        plugin: &str,
    ) -> Result<Value, PluginInvokeError> {
        self.inner.disable_store_plugin(tenant, plugin).await
    }

    pub async fn configure_store_plugin(
        &self,
        tenant: &TenantContext,
        plugin: &str,
        config: Value,
        revision: Option<i64>,
    ) -> Result<Value, PluginInvokeError> {
        self.inner
            .configure_store_plugin(tenant, plugin, config, revision)
            .await
    }

    pub async fn plugin_ui(
        &self,
        tenant: &TenantContext,
        permissions: &[String],
        sandbox_origin: Option<&str>,
        locale: &str,
    ) -> Result<Value, PluginInvokeError> {
        self.inner
            .plugin_ui(tenant, permissions, sandbox_origin, locale)
            .await
    }

    pub async fn plugin_ui_data(
        &self,
        tenant: &TenantContext,
        plugin: &str,
        permissions: &[String],
        call: Value,
    ) -> Result<Value, PluginInvokeError> {
        self.inner
            .plugin_ui_data(tenant, plugin, permissions, call)
            .await
    }

    pub async fn plugin_screen_file(
        &self,
        plugin_label: &str,
        digest: &str,
        path: &str,
    ) -> Option<(String, Vec<u8>)> {
        self.inner
            .plugin_screen_file(plugin_label, digest, path)
            .await
    }
}

pub struct EmptyPluginHost;

#[async_trait::async_trait]
impl PluginHost for EmptyPluginHost {
    fn snapshot(&self) -> PluginSnapshot {
        PluginSnapshot::default()
    }

    async fn invoke_payment_provider(
        &self,
        provider: &str,
        operation: &str,
        input: &str,
    ) -> Result<String, PluginInvokeError> {
        let _ = (provider, operation, input);
        Err(PluginInvokeError::unavailable())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn empty_host_payment_invoke_returns_unavailable() {
        let err = EmptyPluginHost
            .invoke_payment_provider("offline", "process", "{}")
            .await
            .expect_err("empty host has no payment provider");
        assert_eq!(err.code, "plugin_unavailable");
    }

    #[tokio::test]
    async fn empty_host_invoke_provider_unavailable() {
        let plugins = Plugins::new(Arc::new(EmptyPluginHost));
        let tenant = TenantContext::new(Uuid::now_v7(), "test");
        let err = plugins
            .invoke_provider(&tenant, ProviderCall::default())
            .await
            .expect_err("empty host has no provider");
        assert_eq!(err.code, "plugin_unavailable");
    }

    #[tokio::test]
    async fn plugins_forward_payment_invoke_to_the_host() {
        let plugins = Plugins::new(Arc::new(EmptyPluginHost));
        let err = plugins
            .invoke_payment_provider("offline", "process", "{}")
            .await
            .expect_err("kernel plugins expose the same seam");
        assert_eq!(err.code, "plugin_unavailable");
    }
}
