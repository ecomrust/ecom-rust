mod config;
pub mod operator;
mod portals;
pub mod secrets;

pub use config::PortalsConfig;
pub use ecom_api::commerce_ports;
pub use portals::router;

pub use config::{
    AuthConfig, Config, DatabaseConfig, FeaturesConfig, JobsConfig, KeyEntry, PluginsConfig,
    SecretsConfig, ServerConfig, TrustedPublisherKey, load_config, validate_mode,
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
    plugin_install_with(source, false).await
}

pub async fn plugin_install_with(
    source: &str,
    approve: bool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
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
    load_publisher_keys(&pool, &config).await?;
    let host = ecom_plugin_host::Host::new(pool.clone())?;
    if let Some(dir) = config.plugins.cache_dir.as_deref() {
        host.set_cache_dir(dir);
    }
    let kernel = ecom_kernel::Kernel::new(
        ecom_kernel::Db::new(pool.clone()),
        std::sync::Arc::new(host.plugins()),
    );
    let _ = kernel.plugins.snapshot();
    if ecom_plugin_host::bundled_source(source).is_some() {
        host.install(source).await?;
        return Ok(());
    }
    match ecom_plugin_host::fetch_source(source).await? {
        ecom_plugin_host::FetchedSource::Directory(package) => {
            // Unsigned packages still load only in development with plugins.allow_unsigned.
            require_unsigned_allowed(&config)?;
            install_prepared(&host, package, approve).await?;
        }
        ecom_plugin_host::FetchedSource::Archive {
            bytes,
            source_kind,
            source_ref,
        } => {
            let package = if ecom_plugin_host::archive_is_signed(&bytes)? {
                ecom_plugin_host::verify_signed_archive(&pool, &bytes, source_kind, source_ref)
                    .await?
            } else {
                require_unsigned_allowed(&config)?;
                ecom_plugin_host::open_unsigned_archive(&bytes, source_kind, source_ref)?
            };
            ecom_plugin_host::store_archive(
                &package,
                config
                    .plugins
                    .cache_dir
                    .as_deref()
                    .map(std::path::Path::new),
            )?;
            install_prepared(&host, package, approve).await?;
        }
    }
    Ok(())
}

async fn install_prepared(
    host: &ecom_plugin_host::Host,
    package: ecom_plugin_host::Package,
    approve: bool,
) -> Result<(), ecom_plugin_host::HostError> {
    if approve {
        host.install_package_approved(package).await
    } else {
        host.install_package(package).await
    }
}

fn split_plugin_version(
    spec: &str,
) -> Result<(&str, &str), Box<dyn std::error::Error + Send + Sync>> {
    spec.rsplit_once('@')
        .ok_or_else(|| "plugin version must be plugin@version".into())
}

async fn plugin_host() -> Result<ecom_plugin_host::Host, Box<dyn std::error::Error + Send + Sync>> {
    let config = load_config()?;
    let url = config
        .database
        .migration_url
        .as_deref()
        .or(config.database.url.as_deref())
        .ok_or(
            "ECOM_DATABASE__URL or ECOM_DATABASE__MIGRATION_URL is required for plugin commands",
        )?;
    let pool = ecom_db::connect(url).await?;
    ecom_db::require_migrated(&pool).await?;
    let host = ecom_plugin_host::Host::new(pool)?;
    if let Some(dir) = config.plugins.cache_dir.as_deref() {
        host.set_cache_dir(dir);
    }
    Ok(host)
}

pub async fn plugin_capability_grant(
    plugin_version: &str,
    kind: &str,
    value: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (plugin, version) = split_plugin_version(plugin_version)?;
    plugin_host()
        .await?
        .grant_capability(plugin, version, kind, value)
        .await?;
    Ok(())
}

pub async fn plugin_capability_deny(
    plugin_version: &str,
    kind: &str,
    value: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (plugin, version) = split_plugin_version(plugin_version)?;
    plugin_host()
        .await?
        .deny_capability(plugin, version, kind, value)
        .await?;
    Ok(())
}

pub async fn plugin_approve(
    plugin_version: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (plugin, version) = split_plugin_version(plugin_version)?;
    plugin_host().await?.approve(plugin, version).await?;
    Ok(())
}

pub async fn plugin_reject(
    plugin_version: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (plugin, version) = split_plugin_version(plugin_version)?;
    plugin_host().await?.reject(plugin, version).await?;
    Ok(())
}

pub async fn plugin_rollback(plugin: &str) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    plugin_host().await?.rollback(plugin).await?;
    Ok(())
}

pub async fn plugin_uninstall(
    plugin: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    plugin_host().await?.uninstall(plugin).await?;
    Ok(())
}

pub async fn plugin_purge(plugin: &str) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    plugin_host().await?.purge(plugin).await?;
    Ok(())
}

/// Rebuilds a local plugin and installs the signed package. Development only.
pub async fn plugin_dev(
    path: &str,
    once: bool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let config = load_config()?;
    if config.mode != "development" {
        return Err("plugin dev runs only in development".into());
    }
    let dir = std::path::PathBuf::from(path);
    let mut last_src = source_stamp(&dir)?;
    let package = ecom_plugin_host::plugin_build(&dir, None)?;
    plugin_install_with(package.to_str().unwrap(), true).await?;
    if once {
        return Ok(());
    }
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        let stamp = source_stamp(&dir)?;
        if stamp == last_src {
            continue;
        }
        bump_plugin_patch(&dir)?;
        let package = ecom_plugin_host::plugin_build(&dir, None)?;
        plugin_install_with(package.to_str().unwrap(), true).await?;
        last_src = source_stamp(&dir)?;
    }
}

fn source_stamp(dir: &std::path::Path) -> Result<u64, Box<dyn std::error::Error + Send + Sync>> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for name in ["plugin.toml", "src/lib.rs", "Cargo.toml"] {
        let path = dir.join(name);
        if path.is_file() {
            std::fs::read(&path)?.hash(&mut hasher);
        }
    }
    Ok(hasher.finish())
}

fn bump_plugin_patch(
    dir: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let path = dir.join("plugin.toml");
    let text = std::fs::read_to_string(&path)?;
    let mut out = String::new();
    for line in text.lines() {
        if let Some(version) = line.strip_prefix("version = \"") {
            let version = version.trim_end_matches('"');
            let parts: Vec<&str> = version.split('.').collect();
            let patch = parts
                .get(2)
                .and_then(|part| part.parse::<u64>().ok())
                .unwrap_or(0)
                + 1;
            if parts.len() >= 3 {
                let bumped = format!("{}.{}.{patch}", parts[0], parts[1]);
                out.push_str(&format!("version = \"{bumped}\"\n"));
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    std::fs::write(path, out)?;
    Ok(())
}

pub async fn plugin_policy(
    plugin: &str,
    point: &str,
    policy: &str,
    fallback: Option<&str>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    plugin_host()
        .await?
        .set_policy(plugin, point, policy, fallback)
        .await?;
    Ok(())
}

fn require_unsigned_allowed(
    config: &Config,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if config.mode != "development" || !config.plugins.allow_unsigned {
        return Err(
            "unsigned plugin packages load only in development with plugins.allow_unsigned".into(),
        );
    }
    Ok(())
}

/// Loads `plugins.trusted_keys` into `plugin_publisher_keys`.
pub async fn load_publisher_keys(
    pool: &ecom_db::Pool,
    config: &Config,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use base64::Engine;
    let mut keys = Vec::new();
    for key in &config.plugins.trusted_keys {
        let public_key = base64::engine::general_purpose::STANDARD
            .decode(key.public_key.trim())
            .map_err(|_| "plugins.trusted_keys public_key must be base64")?;
        keys.push(ecom_plugin_host::TrustedKey {
            publisher: key.publisher.clone(),
            key_id: key.key_id.clone(),
            public_key,
        });
    }
    ecom_plugin_host::load_trusted_keys(pool, &keys).await?;
    Ok(())
}

/// Help text naming every bundled plugin source.
pub fn plugin_sources_help() -> String {
    let sources: Vec<String> = ecom_plugin_host::BUNDLED_PLUGINS
        .iter()
        .map(|plugin| format!("bundled:{}", plugin.id))
        .collect();
    format!(
        "{}, a signed .ecompkg file, an HTTPS URL, an oci:// reference, or a package directory",
        sources.join(", ")
    )
}

pub async fn serve() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let config = load_config()?;
    let pool = prepare_data_plane(&config).await?;
    let mut api = None;
    let mut setup = None;
    let mut kernel_for_jobs = None;
    if let Some(pool) = pool {
        let secrets = secrets::resolve_secrets(&config, &std::env::current_dir()?)?;
        let host = ecom_plugin_host::Host::new(pool.clone())?;
        host.configure(config::host_config(&config)?);
        if let Some(dir) = config.plugins.cache_dir.as_deref() {
            host.set_cache_dir(dir);
        }
        load_publisher_keys(&pool, &config).await?;
        host.ensure_default_bundled().await?;
        host.reload_installed().await?;
        if config.mode == "development" {
            let poll = host.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    if ecom_kernel::sqlite_tx_held() {
                        continue;
                    }
                    let _ = poll.reload_installed().await;
                }
            });
        }
        let db = ecom_kernel::Db::new(pool.clone());
        let plugins = std::sync::Arc::new(host.plugins());
        let mut ports = commerce_ports(db.clone(), plugins.clone());
        if config.features.marketplace {
            ecom_api::enable_marketplace(&mut ports);
        }
        let kernel = ecom_kernel::Kernel::with_ports(db.clone(), plugins, ports);
        kernel
            .ports
            .webhooks
            .set_policy(config::webhook_policy(&config)?);
        if let Some(from) = &config.mail.from {
            kernel.ports.email.use_sender(from);
        }
        let _ = kernel.plugins.snapshot();
        kernel_for_jobs = Some(kernel.clone());
        let mut settings = secrets.settings.clone();
        settings.sandbox_origin = config.portals.sandbox_origin.clone();
        settings.marketplace = config.features.marketplace;
        let state = ecom_api::AppState::new(kernel.db.clone(), secrets.keys.clone(), kernel)
            .with_settings(settings);
        api = Some(state);
        setup = Some((db, secrets));
    }
    let app = router(&config, api)?;
    let listener = tokio::net::TcpListener::bind(&config.server.bind).await?;
    let _workers = match &kernel_for_jobs {
        Some(kernel) => start_jobs(&config.jobs, kernel).await?,
        None => None,
    };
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
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(())
}

/// Job handlers and event subscribers the server runs, wired to the kernel ports.
pub fn job_handlers(kernel: &ecom_kernel::Kernel, config: &JobsConfig) -> ecom_jobs::Jobs {
    let mut jobs = ecom_jobs::Jobs::new(kernel.db.clone());
    jobs.hold_plugins(kernel.plugins.clone());
    let retention = i64::from(config.outbox_retention_days) * 86_400;
    jobs.handle(ecom_jobs::PRUNE_OUTBOX, move |ctx| async move {
        ecom_jobs::prune_outbox(ctx.db.pool(), retention).await?;
        Ok(())
    });
    jobs.handle(ecom_inventory::EXPIRE_RESERVATIONS, |ctx| async move {
        ecom_inventory::expire_reservations(&ctx.db, ctx.tenant()?)
            .await
            .map_err(|err| ecom_jobs::JobError::retry(err.message))
    });
    jobs.handle(ecom_inventory::RECOUNT_LEVELS, |ctx| async move {
        let mut tx = ctx.db.begin(ctx.tenant()?).await?;
        ecom_inventory::admin::recount(&mut tx)
            .await
            .map_err(|err| ecom_jobs::JobError::retry(err.message))?;
        tx.commit().await?;
        Ok(())
    });
    let id = |value: &serde_json::Value| {
        value
            .as_str()
            .and_then(|raw| raw.parse::<uuid::Uuid>().ok())
            .ok_or_else(|| ecom_jobs::JobError::fatal("job payload has no valid id"))
    };
    let ports = kernel.ports.clone();
    jobs.handle(ecom_kernel::ports::SETTLE_CANCELLATION, move |ctx| {
        let ports = ports.clone();
        async move {
            let order = id(&ctx.payload["order_id"])?;
            ports
                .payment
                .settle_cancellation(ctx.tenant()?, &ports, order)
                .await
                .map_err(|err| ecom_jobs::JobError::retry(err.message))
        }
    });
    let ports = kernel.ports.clone();
    jobs.handle(ecom_kernel::ports::EXECUTE_REFUNDS, move |ctx| {
        let ports = ports.clone();
        async move {
            let refunds = ctx.payload["refund_ids"]
                .as_array()
                .ok_or_else(|| ecom_jobs::JobError::fatal("job payload has no refunds"))?
                .iter()
                .map(id)
                .collect::<Result<Vec<_>, _>>()?;
            ports
                .payment
                .execute_refunds(ctx.tenant()?, &ports, &refunds)
                .await
                .map_err(|err| ecom_jobs::JobError::retry(err.message))?;
            Ok(())
        }
    });
    let ports = kernel.ports.clone();
    jobs.handle(ecom_kernel::ports::CANCEL_SESSION, move |ctx| {
        let ports = ports.clone();
        async move {
            let session = id(&ctx.payload["session_id"])?;
            ports
                .payment
                .cancel_session(ctx.tenant()?, session)
                .await
                .map_err(|err| ecom_jobs::JobError::retry(err.message))
        }
    });
    let ports = kernel.ports.clone();
    jobs.handle(ecom_kernel::ports::RETURN_UNAPPLIED, move |ctx| {
        let ports = ports.clone();
        async move {
            let payment = id(&ctx.payload["payment_id"])?;
            ports
                .payment
                .return_unapplied(ctx.tenant()?, payment)
                .await
                .map_err(|err| ecom_jobs::JobError::retry(err.message))
        }
    });
    let ports = kernel.ports.clone();
    jobs.handle(ecom_kernel::ports::HANDLE_WEBHOOK, move |ctx| {
        let ports = ports.clone();
        async move {
            let webhook = id(&ctx.payload["webhook_id"])?;
            ports
                .payment
                .handle_webhook(ctx.tenant()?, &ports, webhook)
                .await
                .map_err(|err| ecom_jobs::JobError::retry(err.message))
        }
    });
    jobs.handle("payments.expire_sessions", |ctx| async move {
        ecom_payments::sessions::expire_sessions(&ctx.db, ctx.tenant()?)
            .await
            .map_err(|err| ecom_jobs::JobError::retry(err.message))?;
        Ok(())
    });
    let ports = kernel.ports.clone();
    jobs.handle("payments.flag_stale_operations", move |ctx| {
        let ports = ports.clone();
        async move {
            ecom_payments::lifecycle::flag_stale_operations(&ctx.db, ctx.tenant()?, &ports)
                .await
                .map_err(|err| ecom_jobs::JobError::retry(err.message))
        }
    });
    use ecom_kernel::ports::{
        FULFILLMENT_FULFILLED, ORDER_CANCELED, ORDER_PLACED, RETURN_REFUND_COMPLETED,
    };
    for (subscriber, events) in [
        ("orders.send_email", [ORDER_PLACED, ORDER_CANCELED]),
        (
            "email.dispatch",
            [FULFILLMENT_FULFILLED, RETURN_REFUND_COMPLETED],
        ),
    ] {
        let email = kernel.ports.email.clone();
        jobs.subscribe(subscriber, &events, move |ctx| {
            let email = email.clone();
            async move {
                ecom_platform::email::for_event(ctx.id, &ctx.name, &ctx.payload)
                    .map_err(|err| ecom_jobs::JobError::fatal(err.message))?;
                email
                    .dispatch(ctx.tenant()?, ctx.id, &ctx.name, &ctx.payload)
                    .await
                    .map_err(|err| ecom_jobs::JobError::retry(err.message))
            }
        });
    }
    let ports = kernel.ports.clone();
    jobs.subscribe(
        "customers.refresh_metrics",
        &[ORDER_PLACED, ORDER_CANCELED],
        move |ctx| {
            let ports = ports.clone();
            async move {
                let order = id(&ctx.payload["order_id"])?;
                let mut tx = ctx.db.begin(ctx.tenant()?).await?;
                ports
                    .customer
                    .refresh_metrics(&mut tx, &*ports.order, order)
                    .await
                    .map_err(|err| ecom_jobs::JobError::retry(err.message))?;
                tx.commit().await?;
                Ok(())
            }
        },
    );
    let ports = kernel.ports.clone();
    let auto_fulfill = move |ctx: ecom_jobs::JobCtx| {
        let ports = ports.clone();
        async move {
            let order = id(&ctx.payload["order_id"])?;
            ports
                .fulfillment
                .auto_fulfill(ctx.tenant()?, &ports, order)
                .await
                .map_err(|err| ecom_jobs::JobError::retry(err.message))
        }
    };
    use ecom_kernel::ports::AUTO_FULFILL;
    jobs.handle(AUTO_FULFILL, auto_fulfill.clone());
    jobs.subscribe(AUTO_FULFILL, &[ORDER_PLACED], auto_fulfill);
    let ports = kernel.ports.clone();
    jobs.subscribe(
        "fulfillment.send_digital_links",
        &[FULFILLMENT_FULFILLED],
        move |ctx| {
            let ports = ports.clone();
            async move {
                if ctx.payload["fulfillment_type"] != "digital"
                    || ctx.payload["notify_customer"] == false
                {
                    return Ok(());
                }
                let fulfillment = id(&ctx.payload["fulfillment_id"])?;
                ports
                    .fulfillment
                    .send_digital_links(ctx.tenant()?, &ports, fulfillment)
                    .await
                    .map_err(|err| ecom_jobs::JobError::retry(err.message))
            }
        },
    );
    use ecom_platform::{email, retry, webhooks};
    let mailer = kernel.ports.email.clone();
    jobs.handle(email::RETRY, move |ctx| {
        let mailer = mailer.clone();
        async move {
            let delivery = id(&ctx.payload["delivery_id"])?;
            mailer
                .retry(ctx.tenant()?, delivery, retry::scheduled(&ctx.payload))
                .await
                .map_err(|err| ecom_jobs::JobError::retry(err.message))
        }
    });
    let runtime = kernel.ports.webhooks.clone();
    let patterns = webhooks::event_patterns();
    let patterns: Vec<&str> = patterns.iter().map(String::as_str).collect();
    jobs.subscribe("webhooks.fan_out", &patterns, move |ctx| {
        let runtime = runtime.clone();
        async move {
            webhooks::fan_out(
                &ctx.db,
                &runtime,
                ctx.tenant()?,
                ctx.id,
                &ctx.name,
                &ctx.payload,
            )
            .await
            .map_err(|err| ecom_jobs::JobError::retry(err.message))
        }
    });
    let runtime = kernel.ports.webhooks.clone();
    jobs.handle(webhooks::DELIVER, move |ctx| {
        let runtime = runtime.clone();
        async move {
            let delivery = id(&ctx.payload["delivery_id"])?;
            webhooks::deliver(
                &ctx.db,
                &runtime,
                ctx.tenant()?,
                delivery,
                retry::scheduled(&ctx.payload),
            )
            .await
            .map_err(|err| ecom_jobs::JobError::retry(err.message))
        }
    });
    let runtime = kernel.ports.webhooks.clone();
    let ports = kernel.ports.clone();
    jobs.handle(retry::RECOVER, move |ctx| {
        let runtime = runtime.clone();
        let ports = ports.clone();
        async move {
            retry::recover(&ctx.db, &runtime, ctx.tenant()?)
                .await
                .map_err(|err| ecom_jobs::JobError::retry(err.message))?;
            ecom_platform::csv::purge_uploads(&ctx.db, &ports, ctx.tenant()?)
                .await
                .map_err(|err| ecom_jobs::JobError::retry(err.message))
        }
    });
    let ports = kernel.ports.clone();
    jobs.handle(ecom_identity::customer::SEND_PASSWORD_RESET, move |ctx| {
        let ports = ports.clone();
        async move {
            let email = ctx.payload["email"]
                .as_str()
                .ok_or_else(|| ecom_jobs::JobError::fatal("job payload has no email"))?;
            ecom_identity::customer::send_reset(&ctx.db, &ports, ctx.tenant()?, ctx.id, email)
                .await
                .map_err(|err| match err.code {
                    "storefront_url_missing" => ecom_jobs::JobError::fatal(err.message),
                    _ => ecom_jobs::JobError::retry(err.message),
                })
        }
    });
    let ports = kernel.ports.clone();
    jobs.handle(ecom_platform::csv::PROCESS, move |ctx| {
        let ports = ports.clone();
        async move {
            let import = id(&ctx.payload["import_id"])?;
            let run = ctx.payload["run"]
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or_else(|| ecom_jobs::JobError::fatal("job payload has no run"))?;
            ecom_platform::csv::process(&ctx.db, &ports, ctx.tenant()?, import, run)
                .await
                .map_err(|err| ecom_jobs::JobError::retry(err.message))
        }
    });
    let ports = kernel.ports.clone();
    jobs.handle(ecom_platform::csv::GENERATE, move |ctx| {
        let ports = ports.clone();
        async move {
            let export = id(&ctx.payload["export_id"])?;
            ecom_platform::csv::generate(&ctx.db, &ports, ctx.tenant()?, export)
                .await
                .map_err(|err| ecom_jobs::JobError::retry(err.message))
        }
    });
    jobs.handle(retry::PRUNE_LOGS, |ctx| async move {
        retry::prune_logs(&ctx.db, ctx.tenant()?)
            .await
            .map_err(|err| ecom_jobs::JobError::retry(err.message))
    });
    let marketplace = kernel.ports.seller.is_some();
    jobs.handle(ecom_marketplace::ENSURE_DEFAULTS, move |ctx| async move {
        if !marketplace {
            return Ok(());
        }
        let mut tx = ctx
            .db
            .begin(ctx.tenant()?)
            .await
            .map_err(|err| ecom_jobs::JobError::retry(err.to_string()))?;
        ecom_marketplace::ensure_defaults(&mut tx)
            .await
            .map_err(|err| ecom_jobs::JobError::retry(err.message))?;
        tx.commit()
            .await
            .map_err(|err| ecom_jobs::JobError::retry(err.to_string()))?;
        Ok(())
    });
    jobs
}

/// Start the relay and workers when `jobs.enabled` is set.
pub async fn start_jobs(
    config: &JobsConfig,
    kernel: &ecom_kernel::Kernel,
) -> Result<Option<ecom_jobs::Workers>, ecom_db::DbError> {
    if !config.enabled {
        return Ok(None);
    }
    job_handlers(kernel, config).start().await.map(Some)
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
