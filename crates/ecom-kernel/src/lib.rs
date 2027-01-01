pub mod context;
pub mod custom_fields;
pub mod files;
pub mod network;
pub mod permissions;
pub mod plugins;
pub mod ports;
pub mod secrets;
pub mod tx;

use std::sync::Arc;

pub use context::TenantContext;
pub use plugins::{
    CoreServices, EmptyPluginHost, PluginCall, PluginHost, PluginInvokeError, PluginSnapshot,
    Plugins, ProviderCall, ProviderInfo, current_enabled_plugins, current_plugin_call,
    current_plugin_snapshot, with_enabled_plugins, with_plugin_call, with_plugin_snapshot,
};
pub use ports::Ports;
pub use secrets::SecretBox;
pub use tx::{Db, GlobalTx, Tx, current_held_tx, sqlite_tx_held, with_held_tx};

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

    pub fn with_ports(db: Db, plugins: Arc<Plugins>, ports: Ports) -> Self {
        plugins.attach_core_services(Arc::new(plugins::PortServices::new(&ports)));
        Self { db, plugins, ports }
    }
}
