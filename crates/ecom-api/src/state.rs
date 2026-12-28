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

    /// Catalog tests and the running server share the first-slice port assembly.
    pub fn commerce(db: Db, keys: AuthKeys, files_root: impl Into<std::path::PathBuf>) -> Self {
        let mut ports = ecom_kernel::Ports::unimplemented();
        ports.store = Arc::new(ecom_stores::Stores);
        ports.publication = Arc::new(ecom_stores::Stores);
        ports.catalog_domain = Arc::new(ecom_catalog::Catalog);
        ports.inventory = Arc::new(ecom_inventory::Inventory::new(db.clone()));
        ports.pricing = Arc::new(ecom_pricing::Pricing);
        ports.cart = Arc::new(ecom_checkout::Checkout);
        ports.order = Arc::new(ecom_orders::Orders);
        ports.customer = Arc::new(ecom_customers::Customers);
        ports.file = Arc::new(ecom_kernel::files::LocalFiles::new(db.clone(), files_root));
        ports.search = Arc::new(ecom_platform::DatabaseSearch::new(db.clone()));
        let plugins = Arc::new(Plugins::new(Arc::new(EmptyPluginHost)));
        ports.payment = Arc::new(ecom_payments::Payments::new(db.clone(), plugins.clone()));
        let kernel = Kernel::with_ports(db.clone(), plugins, ports);
        Self { db, keys, kernel }
    }

    /// Complete tests boot the bundled offline payment plugin.
    pub async fn commerce_payments(
        db: Db,
        keys: AuthKeys,
        files_root: impl Into<std::path::PathBuf>,
    ) -> Self {
        let host = ecom_plugin_host::Host::new(db.pool().clone()).expect("plugin host");
        host.install("bundled:ecom.payments")
            .await
            .expect("install payments");
        let plugins = Arc::new(host.plugins());
        let mut ports = ecom_kernel::Ports::unimplemented();
        ports.store = Arc::new(ecom_stores::Stores);
        ports.publication = Arc::new(ecom_stores::Stores);
        ports.catalog_domain = Arc::new(ecom_catalog::Catalog);
        ports.inventory = Arc::new(ecom_inventory::Inventory::new(db.clone()));
        ports.pricing = Arc::new(ecom_pricing::Pricing);
        ports.cart = Arc::new(ecom_checkout::Checkout);
        ports.order = Arc::new(ecom_orders::Orders);
        ports.payment = Arc::new(ecom_payments::Payments::new(db.clone(), plugins.clone()));
        ports.customer = Arc::new(ecom_customers::Customers);
        ports.file = Arc::new(ecom_kernel::files::LocalFiles::new(db.clone(), files_root));
        ports.search = Arc::new(ecom_platform::DatabaseSearch::new(db.clone()));
        let kernel = Kernel::with_ports(db.clone(), plugins, ports);
        Self { db, keys, kernel }
    }
}
