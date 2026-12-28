use std::sync::Arc;

use ecom_identity::AuthKeys;
use ecom_kernel::{Db, EmptyPluginHost, Kernel, Plugins};

#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    pub keys: AuthKeys,
    pub kernel: Kernel,
}

impl AppState {
    pub fn new(db: Db, keys: AuthKeys, kernel: Kernel) -> Self {
        Self { db, keys, kernel }
    }

    /// Foundation tests boot without a live plugin host. Ports stay unimplemented.
    pub fn foundation(db: Db, keys: AuthKeys) -> Self {
        let kernel = Kernel::new(
            db.clone(),
            Arc::new(Plugins::new(Arc::new(EmptyPluginHost))),
        );
        Self { db, keys, kernel }
    }
}
