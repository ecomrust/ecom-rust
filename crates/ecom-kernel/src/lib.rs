pub mod context;
pub mod files;
pub mod permissions;
pub mod plugins;
pub mod ports;
pub mod secrets;
pub mod tx;

use std::sync::Arc;

pub use context::TenantContext;
pub use plugins::{EmptyPluginHost, PluginHost, PluginInvokeError, PluginSnapshot, Plugins};
pub use ports::Ports;
pub use secrets::SecretBox;
pub use tx::{Db, GlobalTx, Tx};

#[derive(Clone)]
pub struct Kernel {
    pub db: Db,
    pub plugins: Arc<Plugins>,
    pub ports: Ports,
}

impl Kernel {
    pub fn new(db: Db, plugins: Arc<Plugins>) -> Self {
        Self::with_ports(db, plugins, Ports::unimplemented())
    }

    pub fn with_ports(db: Db, plugins: Arc<Plugins>, mut ports: Ports) -> Self {
        ports.plugins = plugins.clone();
        Self { db, plugins, ports }
    }
}
