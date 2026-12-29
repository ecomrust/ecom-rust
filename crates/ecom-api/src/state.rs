use std::sync::Arc;

use ecom_identity::AuthKeys;
use ecom_kernel::{Db, EmptyPluginHost, Kernel, Plugins};

#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    pub keys: AuthKeys,
    pub kernel: Kernel,
    pub settings: Arc<ServerSettings>,
}

#[derive(Clone)]
pub struct ServerSettings {
    pub public_url: String,
    pub development: bool,
    /// The first key encrypts; the rest only decrypt during rotation.
    pub secret_keys: Vec<[u8; 32]>,
    pub signing_key: [u8; 32],
    /// Built from `secret_keys` where the server resolves secrets.
    pub secrets: ecom_kernel::SecretBox,
}

impl ServerSettings {
    /// Fallback for embedders that pass only `AuthKeys`, so equal keys share secrets.
    fn derived(keys: &AuthKeys) -> Self {
        let derive = |label: &str| -> [u8; 32] {
            keys.digest(label)
                .try_into()
                .expect("hmac-sha256 is 32 bytes")
        };
        let secret_keys = vec![derive("ecom:idempotency-response-key")];
        Self {
            public_url: String::new(),
            development: false,
            secrets: ecom_kernel::SecretBox::new(secret_keys.clone()).expect("derived secret key"),
            secret_keys,
            signing_key: derive("ecom:signing-key"),
        }
    }
}

impl AppState {
    pub fn new(db: Db, keys: AuthKeys, kernel: Kernel) -> Self {
        let settings = Arc::new(ServerSettings::derived(&keys));
        Self {
            db,
            keys,
            kernel,
            settings,
        }
    }

    pub fn with_settings(mut self, settings: ServerSettings) -> Self {
        self.settings = Arc::new(settings);
        self
    }

    /// Foundation tests boot without a live plugin host. Ports stay unimplemented.
    pub fn foundation(db: Db, keys: AuthKeys) -> Self {
        let kernel = Kernel::new(
            db.clone(),
            Arc::new(Plugins::new(Arc::new(EmptyPluginHost))),
        );
        Self::new(db, keys, kernel)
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
        Self::new(db, keys, kernel)
    }
}
