use std::any::Any;
use std::future::Future;
use std::sync::Arc;

use serde_json::Value;
use uuid::Uuid;

use crate::context::TenantContext;
use crate::ports::dto::{ProviderRef, TaxDestination, TaxRateInfo, WorkflowError};
use crate::ports::{Ports, PricingPort, ProviderBindingPort};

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
}

/// Serves host imports from the assembled ports.
pub struct PortServices {
    pricing: Arc<dyn PricingPort>,
    bindings: Arc<dyn ProviderBindingPort>,
}

impl PortServices {
    pub fn new(ports: &Ports) -> Self {
        Self {
            pricing: ports.pricing.clone(),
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
