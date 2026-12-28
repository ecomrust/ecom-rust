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

#[async_trait::async_trait]
pub trait PluginHost: Send + Sync {
    fn snapshot(&self) -> PluginSnapshot;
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
}

pub struct EmptyPluginHost;

#[async_trait::async_trait]
impl PluginHost for EmptyPluginHost {
    fn snapshot(&self) -> PluginSnapshot {
        PluginSnapshot::default()
    }
}
