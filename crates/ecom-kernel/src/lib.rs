pub mod context;
pub mod permissions;
pub mod plugins;
pub mod tx;

use std::sync::Arc;

pub use context::TenantContext;
pub use plugins::{EmptyPluginHost, PluginHost, PluginSnapshot, Plugins};
pub use tx::{Db, GlobalTx, Tx};

pub struct Kernel {
    pub db: Db,
    pub plugins: Arc<Plugins>,
}

impl Kernel {
    pub fn new(db: Db, plugins: Arc<Plugins>) -> Self {
        Self { db, plugins }
    }
}
