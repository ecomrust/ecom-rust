mod error;
mod lifecycle;
mod manifest;
mod package;
mod runtime;

use ecom_db::Pool;
use ecom_kernel::{PluginHost, PluginSnapshot, Plugins};
use std::sync::Arc;

pub use error::HostError;
pub use manifest::{HOST_API_VERSION, host_api_matches, parse_manifest};
pub use package::{
    BUNDLED_TAX_MANIFEST, BUNDLED_TAX_WASM, Package, bundled_package, digest_hex, read_package_dir,
    resolve_source,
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
        if source != "ecom.tax" && source != "bundled:ecom.tax" {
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
}

#[async_trait::async_trait]
impl PluginHost for Host {
    fn snapshot(&self) -> PluginSnapshot {
        self.inner.snapshot()
    }
}
