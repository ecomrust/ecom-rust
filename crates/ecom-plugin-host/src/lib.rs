mod error;
mod lifecycle;
mod manifest;
mod package;
mod runtime;

use ecom_db::Pool;
use ecom_kernel::{PluginHost, PluginInvokeError, PluginSnapshot, Plugins};
use std::sync::Arc;

pub use error::HostError;
pub use manifest::{HOST_API_VERSION, host_api_matches, parse_manifest};
pub use package::{
    BUNDLED_PAYMENTS_MANIFEST, BUNDLED_PAYMENTS_WASM, BUNDLED_TAX_MANIFEST, BUNDLED_TAX_WASM,
    Package, bundled_package, digest_hex, read_package_dir, resolve_source,
};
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

    pub fn plugins(&self) -> Plugins {
        Plugins::new(Arc::new(self.clone()))
    }

    pub async fn install(&self, source: &str) -> Result<(), HostError> {
        let source = source.trim();
        if !matches!(
            source,
            "ecom.tax" | "bundled:ecom.tax" | "ecom.payments" | "bundled:ecom.payments"
        ) {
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

    pub async fn reload_installed(&self) -> Result<(), HostError> {
        self.inner.reload_installed().await
    }

    /// Installs a bundled plugin unless an installation of it is already active.
    pub async fn ensure_bundled(&self, key: &str) -> Result<(), HostError> {
        let package = bundled_package(key)?;
        if self.is_active(key).await? {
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
            .filter(|value| !value.is_empty())
            .ok_or(PluginInvokeError {
                code: "tenant_required",
                message: "payment invoke requires a tenant store id".into(),
            })?;
        if self.inner.payment_component(provider).is_none() {
            self.inner
                .reload_installed()
                .await
                .map_err(|err| PluginInvokeError {
                    code: "plugin_unavailable",
                    message: err.message,
                })?;
        }
        let component = self
            .inner
            .payment_component(provider)
            .ok_or(PluginInvokeError {
                code: "plugin_unavailable",
                message: "payment provider is unavailable".into(),
            })?;
        let pre = self
            .inner
            .runtime
            .compile(&component)
            .map_err(|err| PluginInvokeError {
                code: "plugin_unavailable",
                message: err.message,
            })?;
        self.inner
            .runtime
            .invoke_payment(&pre, store_id, provider, operation, &parsed)
            .await
            .map_err(|err| PluginInvokeError {
                code: if err.code == "tenant_required" {
                    "tenant_required"
                } else {
                    "plugin_unavailable"
                },
                message: err.message,
            })
    }
}
