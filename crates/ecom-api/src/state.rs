use std::sync::Arc;

use ecom_identity::AuthKeys;
use ecom_kernel::{Db, EmptyPluginHost, Kernel, Plugins};

#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    pub keys: AuthKeys,
    pub kernel: Kernel,
    pub settings: Arc<ServerSettings>,
    pub(crate) limiter: Arc<crate::middleware::RateLimiter>,
}

#[derive(Clone)]
pub struct ServerSettings {
    pub public_url: String,
    pub development: bool,
    pub sandbox_origin: Option<String>,
    pub marketplace: bool,
    pub trusted_proxies: Vec<crate::middleware::TrustedProxy>,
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
            sandbox_origin: None,
            marketplace: false,
            trusted_proxies: Vec::new(),
            secrets: ecom_kernel::SecretBox::new(secret_keys.clone()).expect("derived secret key"),
            secret_keys,
            signing_key: derive("ecom:signing-key"),
        }
    }
}

impl AppState {
    pub fn new(db: Db, keys: AuthKeys, kernel: Kernel) -> Self {
        let settings = Arc::new(ServerSettings::derived(&keys));
        kernel.ports.provider_binding.use_secrets(&settings.secrets);
        kernel.ports.webhooks.use_secrets(&settings.secrets);
        *kernel
            .ports
            .token_pepper
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(keys.pepper().to_vec());
        Self {
            db,
            keys,
            kernel,
            settings,
            limiter: Arc::default(),
        }
    }

    pub fn with_settings(mut self, settings: ServerSettings) -> Self {
        self.kernel
            .ports
            .provider_binding
            .use_secrets(&settings.secrets);
        self.kernel.ports.webhooks.use_secrets(&settings.secrets);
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

    /// Attach marketplace ports after commerce assembly. Tests that turn the flag on use this.
    pub fn with_marketplace(mut self) -> Self {
        crate::assembly::enable_marketplace(&mut self.kernel.ports);
        self
    }

    /// The shared commerce assembly without a live plugin host.
    pub fn commerce(db: Db, keys: AuthKeys, files_root: impl Into<std::path::PathBuf>) -> Self {
        let plugins = Arc::new(Plugins::new(Arc::new(EmptyPluginHost)));
        Self::commerce_with_plugins(db, keys, files_root, plugins)
    }

    /// The shared commerce assembly on the given plugin host.
    pub fn commerce_with_plugins(
        db: Db,
        keys: AuthKeys,
        files_root: impl Into<std::path::PathBuf>,
        plugins: Arc<Plugins>,
    ) -> Self {
        let mut ports = crate::assembly::commerce_ports(db.clone(), plugins.clone());
        ports.file = Arc::new(ecom_kernel::files::LocalFiles::new(db.clone(), files_root));
        let kernel = Kernel::with_ports(db.clone(), plugins, ports);
        Self::new(db, keys, kernel)
    }
}
