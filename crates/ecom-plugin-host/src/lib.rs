mod authoring;
mod convert;
mod error;
mod extensions;
mod imports;
mod lifecycle;
mod management;
mod manifest;
mod outbound;
mod package;
mod plugin_data;
mod policy;
mod runtime;

pub use authoring::{find_sdk, guest_source, plugin_build, plugin_new};
pub use management::plugin_label;

use ecom_db::Pool;
use ecom_kernel::{
    CoreServices, PluginHost, PluginInvokeError, PluginSnapshot, Plugins, ProviderCall,
    ProviderInfo, TenantContext,
};
use std::sync::Arc;

pub use error::HostError;
pub use manifest::{HOST_API_VERSION, declared_capabilities, host_api_matches, parse_manifest};
pub use outbound::{HostConfig, SmtpRelay, override_target};
#[cfg(feature = "test-fetch")]
pub use package::permit_loopback_package_fetch;
pub use package::{
    BUNDLED_PAYMENTS_MANIFEST, BUNDLED_PAYMENTS_WASM, BUNDLED_PLUGINS, BUNDLED_TAX_MANIFEST,
    BUNDLED_TAX_WASM, BundledPlugin, DESK_MANIFEST, DESK_WASM, FIXTURE_EMAIL_WASM,
    FIXTURE_EXTENSION_WASM, FIXTURE_HOOK_WASM, FIXTURE_PAYMENT_WASM, FIXTURE_TRAP_CALCULATOR_WASM,
    FIXTURE_TRAP_CHECKOUT_WASM, FIXTURE_TRAP_DELIVERY_WASM, FIXTURE_TRAP_HOOK_WASM,
    FIXTURE_TRAP_JOB_WASM, FIXTURE_TRAP_PAYMENT_WASM, FetchedSource, Package, TrustedKey,
    archive_file, archive_is_signed, bundled_package, bundled_source, digest_hex, fetch_source,
    load_trusted_keys, open_unsigned_archive, pack_signed_archive, read_archive_file,
    read_package_dir, resolve_source, store_archive, verify_signed_archive,
};
pub use plugin_data::{apply_storage_timeout, sqlite_storage_deadline};
pub use policy::default_policy;
pub use runtime::Runtime;

#[derive(Clone)]
pub struct Host {
    inner: Arc<lifecycle::HostInner>,
}

impl Host {
    pub fn new(pool: Pool) -> Result<Self, HostError> {
        let runtime = Runtime::new()?;
        Ok(Self {
            inner: lifecycle::host_from_parts(pool, runtime),
        })
    }

    pub fn configure(&self, config: HostConfig) {
        self.inner.runtime.services.set_config(config);
    }

    pub fn set_cache_dir(&self, dir: impl Into<std::path::PathBuf>) {
        self.inner.set_cache_dir(dir.into());
    }

    pub async fn rollback(&self, plugin: &str) -> Result<(), HostError> {
        self.inner.rollback(plugin).await
    }

    pub async fn uninstall(&self, plugin: &str) -> Result<(), HostError> {
        self.inner.uninstall(plugin).await
    }

    pub async fn purge(&self, plugin: &str) -> Result<(), HostError> {
        self.inner.purge(plugin).await
    }

    pub fn plugins(&self) -> Plugins {
        Plugins::new(Arc::new(self.clone()))
    }

    pub async fn install(&self, source: &str) -> Result<(), HostError> {
        let source = source.trim();
        if bundled_source(source).is_none() {
            return Err(HostError::new(
                "untrusted_publisher",
                "unsigned plugin packages load only in development with plugins.allow_unsigned",
            ));
        }
        let package = resolve_source(source)?;
        self.inner.install(package, "cli").await
    }

    pub async fn install_package(&self, package: Package) -> Result<(), HostError> {
        self.inner.install(package, "cli").await
    }

    pub async fn install_package_approved(&self, package: Package) -> Result<(), HostError> {
        self.inner.install_with(package, "cli", true).await
    }

    pub async fn grant_capability(
        &self,
        plugin: &str,
        version: &str,
        kind: &str,
        value: &str,
    ) -> Result<(), HostError> {
        self.inner
            .decide_capability(plugin, version, kind, value, true, "cli")
            .await?;
        Ok(())
    }

    pub async fn deny_capability(
        &self,
        plugin: &str,
        version: &str,
        kind: &str,
        value: &str,
    ) -> Result<(), HostError> {
        self.inner
            .decide_capability(plugin, version, kind, value, false, "cli")
            .await?;
        Ok(())
    }

    pub async fn approve(&self, plugin: &str, version: &str) -> Result<(), HostError> {
        self.inner.approve_version(plugin, version, "cli").await
    }

    pub async fn reject(&self, plugin: &str, version: &str) -> Result<(), HostError> {
        self.inner.reject_version(plugin, version).await
    }

    pub async fn reload_installed(&self) -> Result<(), HostError> {
        self.inner.reload_installed().await
    }

    pub async fn enable_for_store(
        &self,
        tenant: &TenantContext,
        plugin: &str,
    ) -> Result<(), HostError> {
        self.inner.enable_for_store(tenant, plugin).await
    }

    pub async fn disable_for_store(
        &self,
        tenant: &TenantContext,
        plugin: &str,
    ) -> Result<(), HostError> {
        self.inner.disable_for_store(tenant, plugin).await
    }

    pub async fn list_store_plugins(
        &self,
        tenant: &TenantContext,
    ) -> Result<serde_json::Value, HostError> {
        self.inner.list_store_plugins(tenant).await
    }

    pub async fn store_plugin_detail(
        &self,
        tenant: &TenantContext,
        plugin: &str,
    ) -> Result<serde_json::Value, HostError> {
        self.inner.store_plugin_detail(tenant, plugin).await
    }

    pub async fn decide_capabilities(
        &self,
        plugin: &str,
        decisions: &[(String, String, String)],
        decided_by: &str,
    ) -> Result<(), HostError> {
        self.inner
            .decide_capabilities(plugin, decisions, decided_by)
            .await
    }

    pub async fn configure_store_plugin(
        &self,
        tenant: &TenantContext,
        plugin: &str,
        config: &serde_json::Value,
        revision: Option<i64>,
    ) -> Result<(), HostError> {
        self.inner
            .configure_store_plugin(tenant, plugin, config, revision)
            .await
    }

    pub async fn set_policy(
        &self,
        plugin: &str,
        point: &str,
        policy: &str,
        fallback_ref: Option<&str>,
    ) -> Result<(), HostError> {
        policy::set_policy(&self.inner, plugin, point, policy, fallback_ref).await
    }

    pub async fn effective_policy(&self, plugin: &str, point: &str) -> Result<String, HostError> {
        Ok(
            policy::effective_policy(&self.inner, plugin, point, None, None)
                .await?
                .policy,
        )
    }

    pub async fn record_extensions(
        &self,
        tenant: &TenantContext,
        resource_type: &str,
        resource_id: uuid::Uuid,
    ) -> Result<serde_json::Value, HostError> {
        let db = ecom_kernel::Db::new(self.inner.pool.clone());
        let tx = db
            .begin_read(tenant)
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        let extensions =
            ecom_kernel::custom_fields::load_extensions(&tx, resource_type, resource_id)
                .await
                .map_err(|e| HostError::new("invalid_package", e))?;
        tx.commit()
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        Ok(extensions)
    }

    /// Installs every bundled plugin whose manifest enables it by default.
    pub async fn ensure_default_bundled(&self) -> Result<(), HostError> {
        for plugin in BUNDLED_PLUGINS {
            if parse_manifest(plugin.manifest)?.default_enabled == Some(true) {
                self.ensure_bundled(plugin.id).await?;
            }
        }
        Ok(())
    }

    /// Installs a bundled plugin unless an installation of it is already active.
    pub async fn ensure_bundled(&self, key: &str) -> Result<(), HostError> {
        let package = bundled_package(key)?;
        if self.is_active(key).await? {
            self.inner.backfill_bundled_grants(key).await?;
            return Ok(());
        }
        match self.inner.install(package, "system").await {
            Err(err) if self.is_active(key).await.map_err(|_| err.clone())? => {
                self.reload_installed().await
            }
            other => other,
        }
    }

    async fn is_active(&self, key: &str) -> Result<bool, HostError> {
        use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
        let tx = self.inner.pool.begin_global().await?;
        let (backend, slot) = match tx.dialect() {
            ecom_db::Dialect::Postgres => (DatabaseBackend::Postgres, "$1"),
            ecom_db::Dialect::Sqlite => (DatabaseBackend::Sqlite, "?"),
        };
        let sql = format!(
            "SELECT i.key FROM plugin_installations i \
             JOIN plugin_versions v ON v.plugin_id = i.id \
             WHERE i.status = 'installed' AND v.status = 'active' AND i.key = {slot}"
        );
        let row = tx
            .conn()
            .query_one_raw(Statement::from_sql_and_values(backend, sql, [key.into()]))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        tx.rollback().await?;
        Ok(row.is_some())
    }
}

#[async_trait::async_trait]
impl PluginHost for Host {
    fn snapshot(&self) -> PluginSnapshot {
        self.inner.snapshot()
    }

    async fn invoke_provider(
        &self,
        tenant: &TenantContext,
        call: ProviderCall,
    ) -> Result<serde_json::Value, PluginInvokeError> {
        let unavailable = |message: String| PluginInvokeError {
            code: "plugin_unavailable",
            message,
        };
        let contract = runtime::contract_name(&call.contract)
            .ok_or_else(|| unavailable(format!("unknown provider contract {}", call.contract)))?;
        let pinned = ecom_kernel::current_plugin_snapshot();
        let snapshot = pinned.clone().unwrap_or_else(|| self.snapshot());
        let mut found = self.inner.provider_in(&snapshot, contract, &call.provider);
        if found.is_none() && pinned.is_none() && !ecom_kernel::sqlite_tx_held() {
            self.inner
                .reload_installed()
                .await
                .map_err(|err| unavailable(err.message))?;
            found = self
                .inner
                .provider_in(&self.snapshot(), contract, &call.provider);
        }
        let (plugin, key) = found.ok_or_else(|| unavailable("provider is unavailable".into()))?;
        let plugin_id = plugin.manifest.id.clone();
        let point = policy::provider_point(contract);
        match policy::gate_call(&self.inner, tenant, &plugin_id).await {
            Ok(policy::CallGate::Proceed | policy::CallGate::Probe) => {}
            Ok(policy::CallGate::Blocked) => {
                let decided = policy::effective_policy(
                    &self.inner,
                    &plugin_id,
                    &point,
                    Some(contract),
                    Some(&call.operation),
                )
                .await
                .unwrap_or(policy::EffectivePolicy {
                    policy: policy::default_policy(&point).into(),
                    fallback_ref: None,
                });
                if decided.policy == "fallback" {
                    let fallback = decided
                        .fallback_ref
                        .or_else(|| policy::bundled_fallback(contract).map(str::to_string));
                    if let Some(fallback) = fallback {
                        if fallback != call.provider {
                            let mut next = call;
                            next.provider = fallback;
                            return self.invoke_provider(tenant, next).await;
                        }
                    }
                }
                if decided.policy == "skip" {
                    return Ok(serde_json::Value::Null);
                }
                return Err(unavailable("plugin is suspended".into()));
            }
            Ok(policy::CallGate::Absent) => {
                let status = policy::store_plugin_status(&self.inner, tenant, &plugin_id)
                    .await
                    .map_err(|err| unavailable(err.message))?;
                if status.as_deref() == Some("disabled") {
                    return Err(unavailable("plugin is disabled for this store".into()));
                }
            }
            Err(err) => return Err(unavailable(err.message)),
        }
        let pre = plugin
            .instance
            .ok_or_else(|| unavailable("provider is unavailable".into()))?;
        let operation = call.operation.clone();
        match self
            .inner
            .runtime
            .invoke(
                &pre,
                plugin.manifest,
                plugin.grants,
                contract,
                &key,
                tenant,
                call.clone(),
                self.inner.pool.clone(),
            )
            .await
        {
            Ok(value) => {
                let _ = policy::record_success(&self.inner, tenant, &plugin_id).await;
                Ok(value)
            }
            Err(err) if err.code == "ambiguous" => {
                let _ = policy::record_failure(&self.inner, tenant, &plugin_id, &err).await;
                Err(PluginInvokeError {
                    code: err.code,
                    message: err.message,
                })
            }
            Err(err) if policy::normal_outcome(err.code) => Err(PluginInvokeError {
                code: err.code,
                message: err.message,
            }),
            Err(err) => {
                let _ = policy::record_failure(&self.inner, tenant, &plugin_id, &err).await;
                let decided = policy::effective_policy(
                    &self.inner,
                    &plugin_id,
                    &point,
                    Some(contract),
                    Some(&operation),
                )
                .await
                .unwrap_or(policy::EffectivePolicy {
                    policy: policy::default_policy(&point).into(),
                    fallback_ref: None,
                });
                if decided.policy == "fallback" {
                    let fallback = decided
                        .fallback_ref
                        .or_else(|| policy::bundled_fallback(contract).map(str::to_string));
                    if let Some(fallback) = fallback {
                        if fallback != call.provider {
                            let mut next = call;
                            next.provider = fallback;
                            return self.invoke_provider(tenant, next).await;
                        }
                    }
                }
                if decided.policy == "skip" {
                    return Ok(serde_json::Value::Null);
                }
                Err(PluginInvokeError {
                    code: err.code,
                    message: err.message,
                })
            }
        }
    }

    async fn provider_info(&self, contract: &str, provider: &str) -> Option<ProviderInfo> {
        let contract = runtime::contract_name(contract)?;
        let pinned = ecom_kernel::current_plugin_snapshot();
        let snapshot = pinned.clone().unwrap_or_else(|| self.snapshot());
        let mut found = self.inner.provider_in(&snapshot, contract, provider);
        if found.is_none() && pinned.is_none() && !ecom_kernel::sqlite_tx_held() {
            self.inner.reload_installed().await.ok()?;
            found = self.inner.provider_in(&self.snapshot(), contract, provider);
        }
        let (plugin, key) = found?;
        let declared = plugin.manifest.providers.iter().find(|offered| {
            offered.key == key && runtime::contract_name(&offered.contract) == Some(contract)
        })?;
        Some(ProviderInfo {
            plugin_id: plugin.manifest.id.clone(),
            key,
            label: declared.label.clone(),
            features: declared.features.clone(),
            storefront_adapter: declared.storefront_adapter.clone(),
            secrets: declared.secrets.clone(),
        })
    }

    async fn providers(&self, contract: &str) -> Vec<ProviderInfo> {
        let Some(contract) = runtime::contract_name(contract) else {
            return Vec::new();
        };
        // Pick up plugins installed by another process; a failed reload keeps the loaded ones.
        if ecom_kernel::current_plugin_snapshot().is_none() && !ecom_kernel::sqlite_tx_held() {
            let _ = self.inner.reload_installed().await;
        }
        let snapshot = ecom_kernel::current_plugin_snapshot().unwrap_or_else(|| self.snapshot());
        self.inner.providers_in(&snapshot, contract)
    }

    fn attach_core_services(&self, services: Arc<dyn CoreServices>) {
        self.inner.runtime.services.set_core(services);
    }

    async fn invoke_payment_provider(
        &self,
        provider: &str,
        operation: &str,
        input: &str,
    ) -> Result<String, PluginInvokeError> {
        let parsed: serde_json::Value =
            serde_json::from_str(input).map_err(|e| PluginInvokeError {
                code: "tenant_required",
                message: e.to_string(),
            })?;
        let store_id = parsed
            .get("store_id")
            .and_then(|value| value.as_str())
            .and_then(|value| value.parse().ok())
            .ok_or(PluginInvokeError {
                code: "tenant_required",
                message: "payment invoke requires a tenant store id".into(),
            })?;
        let tenant = TenantContext::new(store_id, "payment");
        let result = match runtime::legacy_payment_call(provider, operation, &parsed) {
            Ok(call) => self.invoke_provider(&tenant, call).await,
            Err(err) => Err(PluginInvokeError {
                code: err.code,
                message: err.message,
            }),
        };
        match result {
            Ok(serde_json::Value::Bool(available)) => {
                Ok(serde_json::json!({ "available": available }).to_string())
            }
            Ok(body) => Ok(body.to_string()),
            Err(err) if err.code == "ambiguous" && matches!(operation, "authorize" | "charge") => {
                Ok(serde_json::json!({
                    "outcome": "unknown",
                    "reference": null,
                    "test": true,
                    "provider_data": "{}",
                })
                .to_string())
            }
            Err(err) => Err(PluginInvokeError {
                code: "plugin_unavailable",
                message: err.message,
            }),
        }
    }

    async fn dispatch_hook(
        &self,
        tenant: &TenantContext,
        point: &str,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, PluginInvokeError> {
        extensions::dispatch_hook(&self.inner, tenant, point, payload).await
    }

    async fn handle_route(
        &self,
        tenant: &TenantContext,
        plugin: &str,
        surface: &str,
        method: &str,
        rest: &str,
        body: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, PluginInvokeError> {
        extensions::handle_route(&self.inner, tenant, plugin, surface, method, rest, body).await
    }

    async fn run_plugin_job(
        &self,
        tenant: &TenantContext,
        payload: &serde_json::Value,
    ) -> Result<serde_json::Value, PluginInvokeError> {
        extensions::run_job(&self.inner, tenant, payload).await
    }

    async fn compute_calculator(
        &self,
        tenant: &TenantContext,
        plugin: &str,
        key: &str,
        purchase: serde_json::Value,
    ) -> Result<serde_json::Value, PluginInvokeError> {
        extensions::compute_calculator(&self.inner, tenant, plugin, key, purchase).await
    }

    async fn checkout_requirements(
        &self,
        tenant: &TenantContext,
        cart: serde_json::Value,
        completing: bool,
    ) -> Result<Vec<serde_json::Value>, PluginInvokeError> {
        extensions::checkout_requirements(&self.inner, tenant, cart, completing).await
    }

    async fn admin_plugin_permissions(&self, tenant: &TenantContext) -> Vec<String> {
        extensions::admin_permission_keys(&self.inner, tenant).await
    }

    fn plugin_route_permission(
        &self,
        plugin: &str,
        surface: &str,
        method: &str,
        rest: &str,
    ) -> Option<String> {
        extensions::route_permission(&self.inner, plugin, surface, method, rest)
    }

    fn plugin_route_access(
        &self,
        plugin: &str,
        surface: &str,
        method: &str,
        rest: &str,
    ) -> Option<String> {
        extensions::route_access(&self.inner, plugin, surface, method, rest)
    }

    async fn list_store_plugins(
        &self,
        tenant: &TenantContext,
    ) -> Result<serde_json::Value, PluginInvokeError> {
        self.inner
            .list_store_plugins(tenant)
            .await
            .map_err(host_invoke)
    }

    async fn store_plugin_detail(
        &self,
        tenant: &TenantContext,
        plugin: &str,
    ) -> Result<serde_json::Value, PluginInvokeError> {
        self.inner
            .store_plugin_detail(tenant, plugin)
            .await
            .map_err(host_invoke)
    }

    async fn decide_plugin_capabilities(
        &self,
        plugin: &str,
        decisions: serde_json::Value,
        decided_by: &str,
    ) -> Result<(), PluginInvokeError> {
        let rows = decisions
            .as_array()
            .ok_or_else(|| PluginInvokeError {
                code: "invalid_package",
                message: "decisions must be a list".into(),
            })?
            .iter()
            .map(|row| {
                Ok((
                    row.get("kind")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string(),
                    row.get("value")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string(),
                    row.get("status")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string(),
                ))
            })
            .collect::<Result<Vec<_>, PluginInvokeError>>()?;
        self.inner
            .decide_capabilities(plugin, &rows, decided_by)
            .await
            .map_err(host_invoke)
    }

    async fn enable_store_plugin(
        &self,
        tenant: &TenantContext,
        plugin: &str,
        config: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, PluginInvokeError> {
        if let Some(config) = config {
            self.inner
                .enable_for_store(tenant, plugin)
                .await
                .map_err(host_invoke)?;
            self.inner
                .configure_store_plugin(tenant, plugin, &config, None)
                .await
                .map_err(host_invoke)?;
        } else {
            self.inner
                .enable_for_store(tenant, plugin)
                .await
                .map_err(host_invoke)?;
        }
        self.inner
            .store_plugin_detail(tenant, plugin)
            .await
            .map_err(host_invoke)
    }

    async fn disable_store_plugin(
        &self,
        tenant: &TenantContext,
        plugin: &str,
    ) -> Result<serde_json::Value, PluginInvokeError> {
        self.inner
            .disable_for_store(tenant, plugin)
            .await
            .map_err(host_invoke)?;
        self.inner
            .store_plugin_detail(tenant, plugin)
            .await
            .map_err(host_invoke)
    }

    async fn configure_store_plugin(
        &self,
        tenant: &TenantContext,
        plugin: &str,
        config: serde_json::Value,
        revision: Option<i64>,
    ) -> Result<serde_json::Value, PluginInvokeError> {
        self.inner
            .configure_store_plugin(tenant, plugin, &config, revision)
            .await
            .map_err(host_invoke)?;
        self.inner
            .store_plugin_detail(tenant, plugin)
            .await
            .map_err(host_invoke)
    }

    async fn plugin_ui(
        &self,
        tenant: &TenantContext,
        permissions: &[String],
        sandbox_origin: Option<&str>,
        locale: &str,
    ) -> Result<serde_json::Value, PluginInvokeError> {
        self.inner
            .plugin_ui(tenant, permissions, sandbox_origin, locale)
            .await
            .map_err(host_invoke)
    }

    async fn plugin_ui_data(
        &self,
        tenant: &TenantContext,
        plugin: &str,
        permissions: &[String],
        call: serde_json::Value,
    ) -> Result<serde_json::Value, PluginInvokeError> {
        self.inner
            .plugin_ui_data(tenant, plugin, permissions, &call)
            .await
            .map_err(host_invoke)
    }

    async fn plugin_screen_file(
        &self,
        plugin_label: &str,
        digest: &str,
        path: &str,
    ) -> Option<(String, Vec<u8>)> {
        let listed = self.snapshot();
        let registry = listed.payload::<lifecycle::RegistrySnapshot>()?;
        for (id, _) in &registry.plugins {
            if management::plugin_label(id) != plugin_label {
                continue;
            }
            if !self
                .inner
                .screen_digest_matches(id, digest)
                .await
                .unwrap_or(false)
            {
                continue;
            }
            let manifest = self.inner.active_manifest(id).await.ok()?;
            let screens = manifest.ui.as_ref()?.screens.clone();
            let entry = screens
                .iter()
                .find(|screen| path.starts_with(&format!("{}/", screen.id)))?;
            let rest = path.strip_prefix(&format!("{}/", entry.id)).unwrap_or(path);
            let file = if rest.is_empty() || rest == "index.html" {
                entry.entry.clone()
            } else {
                match entry.entry.rsplit_once('/') {
                    Some((dir, _)) => format!("{dir}/{rest}"),
                    None => rest.to_string(),
                }
            };
            let bytes = self.inner.plugin_file(id, &file).await.ok()??;
            let mime = if file.ends_with(".html") {
                "text/html; charset=utf-8"
            } else if file.ends_with(".js") {
                "text/javascript; charset=utf-8"
            } else {
                "application/octet-stream"
            };
            return Some((mime.into(), bytes));
        }
        None
    }
}

fn host_invoke(err: HostError) -> PluginInvokeError {
    PluginInvokeError {
        code: err.code,
        message: err.message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    async fn charge(
        host: &Host,
        payment_id: &str,
        provider_data: serde_json::Value,
    ) -> serde_json::Value {
        let input = serde_json::json!({
            "store_id": "00000000-0000-7000-8000-000000000001",
            "payment_id": payment_id,
            "amount": "10.00",
            "currency": "USD",
            "provider_data": provider_data,
        })
        .to_string();
        let raw = host
            .invoke_payment_provider("offline", "charge", &input)
            .await
            .expect("charge");
        serde_json::from_str(&raw).expect("charge json")
    }

    #[tokio::test]
    async fn payment_calls_reuse_and_replace_the_compiled_component() {
        // Cached calls never touch the database, so an empty in-memory pool is enough.
        let pool = ecom_db::connect("sqlite::memory:").await.expect("pool");
        let host = Host::new(pool).expect("host");
        let compiles = || host.inner.runtime.compiles.load(Ordering::SeqCst);

        let mut package = bundled_package("ecom.payments").expect("bundled payments");
        host.inner
            .cache_package(&package, None)
            .await
            .expect("cache payments");
        host.inner
            .cache_package(&package, None)
            .await
            .expect("reuse unchanged payments");

        let none = serde_json::json!({});
        let first = charge(&host, "pay_1", none.clone()).await;
        let second = charge(&host, "pay_2", none.clone()).await;
        let unknown = charge(&host, "pay_3", serde_json::json!({"outcome": "unknown"})).await;
        assert_eq!(first["reference"], "offline-pay_1");
        assert_eq!(second["reference"], "offline-pay_2");
        assert_eq!(second["outcome"], "succeeded");
        assert_eq!(unknown["outcome"], "unknown");
        assert_eq!(compiles(), 1);

        package.component =
            include_bytes!(concat!(env!("OUT_DIR"), "/payment-charge/component.wasm")).to_vec();
        host.inner
            .cache_package(&package, None)
            .await
            .expect("replace payments");
        let replaced = charge(&host, "pay_4", none).await;
        assert_eq!(replaced["reference"], "fixture-charge-pay_4");
        assert_eq!(compiles(), 2);
    }

    #[tokio::test]
    async fn shared_bare_provider_keys_resolve_to_nothing() {
        let pool = ecom_db::connect("sqlite::memory:").await.expect("pool");
        let host = Host::new(pool).expect("host");
        let mut package = bundled_package("ecom.tax").expect("bundled tax");
        host.inner
            .cache_package(&package, None)
            .await
            .expect("cache");
        let info = host
            .provider_info("tax", "internal")
            .await
            .expect("tax info");
        assert_eq!(info.plugin_id, "ecom.tax");
        // The empty database fails the reload, so the loaded provider is listed.
        assert_eq!(host.providers("tax").await, [info]);

        let pre = host
            .inner
            .provider("tax", "internal")
            .and_then(|(plugin, _)| plugin.instance);
        package.manifest.id = "ecom.other".into();
        host.inner
            .cache_package(&package, pre)
            .await
            .expect("cache");
        assert!(host.inner.provider("tax", "internal").is_none());
        assert!(host.inner.provider("tax", "ecom.other:internal").is_some());
    }
}
