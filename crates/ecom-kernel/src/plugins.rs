use std::sync::Arc;

#[derive(Clone, Debug, Default)]
pub struct PluginSnapshot {
    generation: u64,
}

impl PluginSnapshot {
    pub fn new(generation: u64) -> Self {
        Self { generation }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }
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

#[async_trait::async_trait]
pub trait PluginHost: Send + Sync {
    fn snapshot(&self) -> PluginSnapshot;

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
    async fn plugins_forward_payment_invoke_to_the_host() {
        let plugins = Plugins::new(Arc::new(EmptyPluginHost));
        let err = plugins
            .invoke_payment_provider("offline", "process", "{}")
            .await
            .expect_err("kernel plugins expose the same seam");
        assert_eq!(err.code, "plugin_unavailable");
    }
}
