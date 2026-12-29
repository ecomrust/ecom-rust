mod config;
pub mod operator;
mod portals;
pub mod secrets;

pub use config::PortalsConfig;
pub use portals::router;

pub use config::{
    AuthConfig, Config, DatabaseConfig, KeyEntry, PluginsConfig, SecretsConfig, ServerConfig,
    load_config, validate_mode,
};

pub async fn migrate() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let config = load_config()?;
    let url = config
        .database
        .migration_url
        .as_deref()
        .ok_or("ECOM_DATABASE__MIGRATION_URL is required for ecom migrate")?;
    ecom_db::migrate(url).await?;
    ecom_jobs::setup(url).await?;
    Ok(())
}

pub async fn plugin_install(source: &str) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let config = load_config()?;
    let url = config
        .database
        .migration_url
        .as_deref()
        .or(config.database.url.as_deref())
        .ok_or(
            "ECOM_DATABASE__URL or ECOM_DATABASE__MIGRATION_URL is required for plugin install",
        )?;
    let pool = ecom_db::connect(url).await?;
    ecom_db::require_migrated(&pool).await?;
    let host = ecom_plugin_host::Host::new(pool.clone())?;
    let kernel = ecom_kernel::Kernel::new(
        ecom_kernel::Db::new(pool),
        std::sync::Arc::new(host.plugins()),
    );
    let _ = kernel.plugins.snapshot();
    let bundled = matches!(
        source.trim(),
        "ecom.tax" | "bundled:ecom.tax" | "ecom.payments" | "bundled:ecom.payments"
    );
    if bundled {
        host.install(source).await?;
        return Ok(());
    }
    if config.mode != "development" || !config.plugins.allow_unsigned {
        return Err(
            "unsigned plugin packages load only in development with plugins.allow_unsigned".into(),
        );
    }
    let package = ecom_plugin_host::resolve_source(source)?;
    host.install_package(package).await?;
    Ok(())
}

pub async fn serve() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let config = load_config()?;
    let pool = prepare_data_plane(&config).await?;
    let mut api = None;
    let mut setup = None;
    if let Some(pool) = pool {
        let secrets = secrets::resolve_secrets(&config, &std::env::current_dir()?)?;
        let host = ecom_plugin_host::Host::new(pool.clone())?;
        host.ensure_bundled("ecom.payments").await?;
        host.reload_installed().await?;
        let db = ecom_kernel::Db::new(pool.clone());
        let kernel = ecom_kernel::Kernel::with_ports(
            db.clone(),
            std::sync::Arc::new(host.plugins()),
            commerce_ports(db.clone(), std::sync::Arc::new(host.plugins())),
        );
        let _ = kernel.plugins.snapshot();
        let state = ecom_api::AppState::new(kernel.db.clone(), secrets.keys.clone(), kernel)
            .with_settings(secrets.settings.clone());
        api = Some(state);
        setup = Some((db, secrets));
    }
    let app = router(&config, api)?;
    let listener = tokio::net::TcpListener::bind(&config.server.bind).await?;
    // Issued only once this server owns its port, so a failed start keeps the live setup URL.
    if let Some((db, secrets)) = setup
        && ecom_identity::setup_required(&db).await?
    {
        match operator::print_setup_url(&db, &secrets).await {
            // Another node may finish setup between the check and the issue.
            Err(_) if !ecom_identity::setup_required(&db).await? => {}
            result => result?,
        }
    }
    axum::serve(listener, app).await?;
    Ok(())
}

pub fn commerce_ports(
    db: ecom_kernel::Db,
    plugins: std::sync::Arc<ecom_kernel::Plugins>,
) -> ecom_kernel::Ports {
    let mut ports = ecom_kernel::Ports::unimplemented();
    let files_root = std::env::var("ECOM_FILES_ROOT").unwrap_or_else(|_| "var/files".into());
    ports.store = std::sync::Arc::new(ecom_stores::Stores);
    ports.publication = std::sync::Arc::new(ecom_stores::Stores);
    ports.catalog_domain = std::sync::Arc::new(ecom_catalog::Catalog);
    ports.inventory = std::sync::Arc::new(ecom_inventory::Inventory::new(db.clone()));
    ports.pricing = std::sync::Arc::new(ecom_pricing::Pricing);
    ports.cart = std::sync::Arc::new(ecom_checkout::Checkout);
    ports.order = std::sync::Arc::new(ecom_orders::Orders);
    ports.payment = std::sync::Arc::new(ecom_payments::Payments::new(db.clone(), plugins));
    ports.customer = std::sync::Arc::new(ecom_customers::Customers);
    ports.file = std::sync::Arc::new(ecom_kernel::files::LocalFiles::new(db.clone(), files_root));
    ports.search = std::sync::Arc::new(ecom_platform::DatabaseSearch::new(db));
    ports
}

async fn prepare_data_plane(
    config: &Config,
) -> Result<Option<ecom_db::Pool>, Box<dyn std::error::Error + Send + Sync>> {
    if let Some(url) = config.database.url.as_deref() {
        if config.mode == "production" && ecom_db::Dialect::is_sqlite_url(url) {
            return Err("production refuses SQLite".into());
        }
        let pool = ecom_db::connect(url).await?;
        ecom_db::assert_app_role(&pool).await?;
        ecom_db::require_migrated(&pool).await?;
        let _ = ecom_jobs::relay_once(&pool, "ecom-app").await;
        return Ok(Some(pool));
    }
    if config.mode == "production" {
        return Err("production requires a PostgreSQL database URL".into());
    }
    // Development /health/live may start before migrate when no database URL is set.
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use figment::{Figment, providers::Serialized};

    #[test]
    fn defaults_mode_and_bind() {
        let config: Config = Figment::from(Serialized::defaults(Config::default()))
            .extract()
            .unwrap();
        assert_eq!(config.mode, "development");
        assert_eq!(config.server.bind, "0.0.0.0:8080");
    }

    #[test]
    fn rejects_unknown_mode() {
        assert!(validate_mode("producton").is_err());
        assert!(validate_mode("development").is_ok());
        assert!(validate_mode("production").is_ok());
    }
}
