use crate::error::HostError;
use crate::manifest::{Manifest, declared_capabilities, host_api_matches};
use crate::package::{Package, bundled_package, digest_hex};
use crate::runtime::{CallState, Runtime, contract_name};
use ecom_db::Pool;
use ecom_kernel::PluginSnapshot;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;
use wasmtime::component::InstancePre;

#[derive(Clone)]
pub struct CachedPlugin {
    pub component: Vec<u8>,
    pub manifest: Arc<Manifest>,
    pub bundled: bool,
    pub instance: Option<InstancePre<CallState>>,
    pub grants: Arc<Vec<(String, String)>>,
}

/// Immutable plugin set published to requests and jobs.
#[derive(Clone)]
pub struct RegistrySnapshot {
    pub generation: u64,
    pub plugins: HashMap<String, CachedPlugin>,
    #[allow(dead_code)]
    pub standby: HashMap<String, CachedPlugin>,
}

fn sqlite_plugin_mutex(plugin: &str) -> Arc<AsyncMutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<AsyncMutex<()>>>>> = OnceLock::new();
    let mut locks = LOCKS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .expect("sqlite plugin locks");
    locks
        .entry(plugin.to_string())
        .or_insert_with(|| Arc::new(AsyncMutex::new(())))
        .clone()
}

pub struct HostInner {
    pub pool: Pool,
    pub runtime: Runtime,
    pub generation: AtomicU64,
    pub plugins: Mutex<HashMap<String, CachedPlugin>>,
    pub standby: Mutex<HashMap<String, CachedPlugin>>,
    pub pending: Mutex<HashMap<String, (Package, Option<InstancePre<CallState>>)>>,
    pub registry: RwLock<Arc<RegistrySnapshot>>,
    pub cache_dir: Mutex<PathBuf>,
    plugin_locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}

impl HostInner {
    pub fn snapshot(&self) -> PluginSnapshot {
        let registry = self.registry.read().expect("plugin registry").clone();
        PluginSnapshot::with_payload(registry.generation, registry)
    }

    pub fn set_cache_dir(&self, dir: PathBuf) {
        *self.cache_dir.lock().expect("plugin cache dir") = dir;
    }

    pub(crate) fn cache_root(&self) -> PathBuf {
        self.cache_dir.lock().expect("plugin cache dir").clone()
    }

    fn publish_registry(&self) {
        let plugins = self.plugins.lock().expect("plugin cache").clone();
        let standby = self.standby.lock().expect("standby plugins").clone();
        let generation = self.generation.load(Ordering::SeqCst);
        *self.registry.write().expect("plugin registry") = Arc::new(RegistrySnapshot {
            generation,
            plugins,
            standby,
        });
    }

    async fn lock_plugin(&self, plugin: &str) -> Result<PluginLock, HostError> {
        let mutex = if self.pool.dialect() == ecom_db::Dialect::Sqlite {
            // SQLite has no advisory lock, so every host in this process shares one mutex per plugin.
            sqlite_plugin_mutex(plugin)
        } else {
            let mut locks = self.plugin_locks.lock().expect("plugin locks");
            locks
                .entry(plugin.to_string())
                .or_insert_with(|| Arc::new(AsyncMutex::new(())))
                .clone()
        };
        let memory = mutex.lock_owned().await;
        let hold = if self.pool.dialect() == ecom_db::Dialect::Postgres {
            let tx = self.pool.begin_global().await?;
            tx.conn()
                .execute_unprepared("SET LOCAL lock_timeout = '30s'")
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "SELECT pg_advisory_xact_lock($1)",
                    [plugin_lock_key(plugin).into()],
                ))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            Some(tx)
        } else {
            None
        };
        Ok(PluginLock {
            _memory: memory,
            hold,
        })
    }

    /// Publishes the version the database currently marks active for this plugin.
    async fn publish_db_active(&self, plugin: &str) -> Result<(), HostError> {
        let backend = match self.pool.dialect() {
            ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
            ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
        };
        let tx = self.pool.begin_global().await?;
        let status_sql = if backend == DatabaseBackend::Postgres {
            "SELECT i.status AS status, v.version AS version, v.digest AS digest, v.source_kind AS source_kind, v.source_ref AS source_ref, i.bundled AS bundled \
             FROM plugin_installations i \
             LEFT JOIN plugin_versions v ON v.plugin_id = i.id AND v.status = 'active' \
             WHERE i.key = $1"
        } else {
            "SELECT i.status AS status, v.version AS version, v.digest AS digest, v.source_kind AS source_kind, v.source_ref AS source_ref, i.bundled AS bundled \
             FROM plugin_installations i \
             LEFT JOIN plugin_versions v ON v.plugin_id = i.id AND v.status = 'active' \
             WHERE i.key = ?"
        };
        let row = tx
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                status_sql,
                [plugin.into()],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        let Some(row) = row else {
            tx.rollback().await?;
            self.plugins.lock().expect("plugin cache").remove(plugin);
            self.standby.lock().expect("standby plugins").remove(plugin);
            self.publish_registry();
            return Ok(());
        };
        let status: String = row
            .try_get("", "status")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        if status != "installed" {
            tx.rollback().await?;
            self.plugins.lock().expect("plugin cache").remove(plugin);
            self.standby.lock().expect("standby plugins").remove(plugin);
            self.publish_registry();
            return Ok(());
        }
        let version: Option<String> = row.try_get("", "version").ok();
        let digest: Option<String> = row.try_get("", "digest").ok();
        let source_kind: Option<String> = row.try_get("", "source_kind").ok();
        let source_ref: Option<String> = row.try_get("", "source_ref").ok();
        let bundled = match backend {
            DatabaseBackend::Postgres => row.try_get::<bool>("", "bundled").unwrap_or(false),
            _ => row.try_get::<i32>("", "bundled").unwrap_or(0) != 0,
        };
        tx.rollback().await?;
        let (Some(version), Some(digest), Some(source_kind), Some(source_ref)) =
            (version, digest, source_kind, source_ref)
        else {
            return Ok(());
        };
        let installed = InstalledRow {
            key: plugin.to_string(),
            version,
            digest,
            source_kind,
            source_ref,
            bundled,
        };
        let package = if bundled || installed.source_kind == "bundled" {
            bundled_package(plugin)?
        } else {
            load_stored_package(self, &installed)?
        };
        self.cache_package(&package, None).await
    }

    /// Writes declared bundled grants when an already-active version has no capability rows.
    pub async fn backfill_bundled_grants(&self, key: &str) -> Result<(), HostError> {
        let package = bundled_package(key)?;
        let backend = match self.pool.dialect() {
            ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
            ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
        };
        let tx = self.pool.begin_global().await?;
        let sql = if backend == DatabaseBackend::Postgres {
            "SELECT i.id::text AS plugin_id, v.id::text AS version_id FROM plugin_installations i \
             JOIN plugin_versions v ON v.plugin_id = i.id \
             WHERE i.key = $1 AND i.status = 'installed' AND v.status = 'active'"
        } else {
            "SELECT i.id AS plugin_id, v.id AS version_id FROM plugin_installations i \
             JOIN plugin_versions v ON v.plugin_id = i.id \
             WHERE i.key = ? AND i.status = 'installed' AND v.status = 'active'"
        };
        let Some(row) = tx
            .conn()
            .query_one_raw(Statement::from_sql_and_values(backend, sql, [key.into()]))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?
        else {
            tx.rollback().await?;
            return Ok(());
        };
        let (plugin_id, version_id) = if backend == DatabaseBackend::Postgres {
            let plugin_id: String = row
                .try_get("", "plugin_id")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            let version_id: String = row
                .try_get("", "version_id")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            (
                plugin_id.into(),
                Uuid::parse_str(&version_id)
                    .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
            )
        } else {
            let plugin_id: Vec<u8> = row
                .try_get("", "plugin_id")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            let version_id: Vec<u8> = row
                .try_get("", "version_id")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            (
                plugin_id.into(),
                Uuid::from_slice(&version_id)
                    .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
            )
        };
        let existing_sql = if backend == DatabaseBackend::Postgres {
            "SELECT 1 FROM plugin_capabilities WHERE plugin_version_id = $1::uuid LIMIT 1"
        } else {
            "SELECT 1 FROM plugin_capabilities WHERE plugin_version_id = ? LIMIT 1"
        };
        let existing = tx
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                existing_sql,
                [id_value(backend, &version_id)],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        if existing.is_none() {
            if let Err(err) =
                record_capabilities(tx.conn(), backend, plugin_id, &version_id, &package, false)
                    .await
            {
                tx.rollback().await?;
                // Another startup may have written the same rows.
                let retry = self.pool.begin_global().await?;
                let again = retry
                    .conn()
                    .query_one_raw(Statement::from_sql_and_values(
                        backend,
                        existing_sql,
                        [id_value(backend, &version_id)],
                    ))
                    .await
                    .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
                retry.rollback().await?;
                if again.is_none() {
                    return Err(err);
                }
                return Ok(());
            }
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn install(&self, package: Package, installed_by: &str) -> Result<(), HostError> {
        self.install_with(package, installed_by, false).await
    }

    pub async fn install_with(
        &self,
        package: Package,
        installed_by: &str,
        approve: bool,
    ) -> Result<(), HostError> {
        host_api_matches(&package.manifest.host_api)?;
        let pre = self.runtime.compile(&package.component).await?;
        self.runtime.self_test(&pre).await?;
        self.runtime
            .require_exports(&pre, &package.manifest)
            .await?;
        let id = package.manifest.id.clone();
        let lock = self.lock_plugin(&id).await?;
        let activated = persist_install(self, &package, installed_by, None, approve).await?;
        if let Err(err) = persist_stored_package(self, &package) {
            lock.release().await?;
            return Err(err);
        }
        let published = if activated {
            if let Err(err) = self.activate_ready_version(&package).await {
                lock.release().await?;
                return Err(err);
            }
            self.pending.lock().expect("pending plugins").remove(&id);
            self.publish_db_active(&id).await
        } else {
            self.pending
                .lock()
                .expect("pending plugins")
                .insert(id, (package, Some(pre)));
            Ok(())
        };
        lock.release().await?;
        published
    }

    pub async fn reload_installed(&self) -> Result<(), HostError> {
        load_generation(self).await?;
        for row in list_active_installs(self).await? {
            let lock = self.lock_plugin(&row.key).await?;
            // Another reload may have activated a newer row while this one waited for the lock.
            let Some(row) = list_active_installs(self)
                .await?
                .into_iter()
                .find(|current| current.key == row.key)
            else {
                lock.release().await?;
                continue;
            };
            let reloaded = self.reload_installed_one(&row).await;
            if reloaded.is_ok() {
                self.publish_db_active(&row.key).await?;
            }
            lock.release().await?;
            reloaded?;
        }
        Ok(())
    }

    async fn reload_installed_one(&self, row: &InstalledRow) -> Result<(), HostError> {
        if !row.bundled && row.source_kind != "bundled" {
            let package = load_stored_package(self, row)?;
            stored_component_matches(self, row, &package)?;
            host_api_matches(&package.manifest.host_api)?;
            match self.runtime.compile(&package.component).await {
                Ok(pre) => {
                    if let Err(err) = self.runtime.self_test(&pre).await {
                        if self
                            .plugins
                            .lock()
                            .expect("plugin cache")
                            .contains_key(&row.key)
                        {
                            return Err(err);
                        }
                        return Err(err);
                    }
                    self.runtime
                        .require_exports(&pre, &package.manifest)
                        .await?;
                    self.cache_package(&package, Some(pre)).await?;
                }
                Err(err) => {
                    if self
                        .plugins
                        .lock()
                        .expect("plugin cache")
                        .contains_key(&row.key)
                    {
                        return Err(err);
                    }
                    return Err(err);
                }
            }
            return Ok(());
        }
        let package = bundled_package(&row.key)?;
        let digest = digest_hex(&package.component);
        if digest != row.digest {
            let installed = semver::Version::parse(&row.version)
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            let embedded = semver::Version::parse(&package.manifest.version)
                .map_err(|e| HostError::new("invalid_manifest", e.to_string()))?;
            if embedded.cmp_precedence(&installed) != std::cmp::Ordering::Greater {
                return Err(digest_mismatch(&row.key));
            }
            host_api_matches(&package.manifest.host_api)?;
            let pre = match self.runtime.compile(&package.component).await {
                Ok(pre) => pre,
                Err(err) => return Err(err),
            };
            if let Err(err) = self.runtime.self_test(&pre).await {
                return Err(err);
            }
            let activated =
                persist_install(self, &package, "system", Some(&row.digest), false).await?;
            persist_stored_package(self, &package)?;
            if activated {
                self.activate_ready_version(&package).await?;
                self.pending
                    .lock()
                    .expect("pending plugins")
                    .remove(&package.manifest.id);
                self.cache_package(&package, Some(pre)).await?;
            } else {
                self.pending
                    .lock()
                    .expect("pending plugins")
                    .insert(package.manifest.id.clone(), (package, Some(pre)));
            }
            return Ok(());
        }
        host_api_matches(&package.manifest.host_api)?;
        self.backfill_bundled_grants(&row.key).await?;
        persist_stored_package(self, &package)?;
        self.cache_package(&package, None).await?;
        Ok(())
    }

    /// Replaces the entry for this id. Reload reuses an instance whose component is unchanged.
    pub async fn cache_package(
        &self,
        package: &Package,
        instance: Option<InstancePre<CallState>>,
    ) -> Result<(), HostError> {
        let serves = package
            .manifest
            .providers
            .iter()
            .any(|provider| contract_name(&provider.contract).is_some())
            || !package.manifest.required_exports().is_empty();
        let instance = if !serves {
            None
        } else {
            let instance = instance.or_else(|| {
                self.plugins
                    .lock()
                    .expect("plugin cache")
                    .get(&package.manifest.id)
                    .filter(|cached| cached.component == package.component)
                    .and_then(|cached| cached.instance.clone())
            });
            Some(match instance {
                Some(instance) => instance,
                None => self.runtime.compile(&package.component).await?,
            })
        };
        let grants = Arc::new(load_active_grants(self, &package.manifest.id).await);
        let next = CachedPlugin {
            component: package.component.clone(),
            manifest: Arc::new(package.manifest.clone()),
            bundled: package.bundled,
            instance,
            grants,
        };
        {
            let mut plugins = self.plugins.lock().expect("plugin cache");
            if let Some(previous) = plugins.get(&package.manifest.id)
                && previous.component != next.component
            {
                self.standby
                    .lock()
                    .expect("standby plugins")
                    .insert(package.manifest.id.clone(), previous.clone());
            }
            plugins.insert(package.manifest.id.clone(), next);
        }
        self.publish_registry();
        Ok(())
    }

    /// Resolves `<plugin id>:<key>`, or a bare key that prefers bundled providers.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn providers(&self, contract: &str) -> Vec<ecom_kernel::ProviderInfo> {
        self.providers_in(&self.snapshot(), contract)
    }

    pub fn providers_in(
        &self,
        snapshot: &PluginSnapshot,
        contract: &str,
    ) -> Vec<ecom_kernel::ProviderInfo> {
        let plugins = snapshot_plugins(self, snapshot);
        plugins
            .values()
            .filter(|plugin| plugin.instance.is_some())
            .flat_map(|plugin| {
                plugin
                    .manifest
                    .providers
                    .iter()
                    .filter(|offered| contract_name(&offered.contract) == Some(contract))
                    .map(|offered| ecom_kernel::ProviderInfo {
                        plugin_id: plugin.manifest.id.clone(),
                        key: offered.key.clone(),
                        label: offered.label.clone(),
                        features: offered.features.clone(),
                        storefront_adapter: offered.storefront_adapter.clone(),
                        secrets: offered.secrets.clone(),
                    })
            })
            .collect()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn provider(&self, contract: &str, provider: &str) -> Option<(CachedPlugin, String)> {
        self.provider_in(&self.snapshot(), contract, provider)
    }

    pub fn provider_in(
        &self,
        snapshot: &PluginSnapshot,
        contract: &str,
        provider: &str,
    ) -> Option<(CachedPlugin, String)> {
        let plugins = snapshot_plugins(self, snapshot);
        let offers = |plugin: &CachedPlugin, key: &str| {
            plugin.instance.is_some()
                && plugin.manifest.providers.iter().any(|offered| {
                    offered.key == key && contract_name(&offered.contract) == Some(contract)
                })
        };
        if let Some((id, key)) = provider.split_once(':') {
            return plugins
                .get(id)
                .filter(|plugin| offers(plugin, key))
                .map(|plugin| (plugin.clone(), key.to_string()));
        }
        let matches: Vec<&CachedPlugin> = plugins
            .values()
            .filter(|plugin| offers(plugin, provider))
            .collect();
        let bundled: Vec<&CachedPlugin> = matches.iter().copied().filter(|p| p.bundled).collect();
        let candidates = if bundled.is_empty() { matches } else { bundled };
        match candidates.as_slice() {
            [only] => Some(((*only).clone(), provider.to_string())),
            _ => None,
        }
    }
}

pub(crate) fn snapshot_plugins(
    host: &HostInner,
    snapshot: &PluginSnapshot,
) -> HashMap<String, CachedPlugin> {
    snapshot
        .payload::<RegistrySnapshot>()
        .map(|registry| registry.plugins.clone())
        .unwrap_or_else(|| host.plugins.lock().expect("plugin cache").clone())
}

fn digest_mismatch(key: &str) -> HostError {
    HostError::new(
        "invalid_package",
        format!("installed {key} digest does not match bundled component bytes"),
    )
}

/// True when another node already made this digest the active version.
async fn already_active(
    conn: &impl ConnectionTrait,
    backend: DatabaseBackend,
    plugin_id: sea_orm::Value,
    replacing: &str,
    digest: &str,
) -> Result<bool, HostError> {
    let select = if backend == DatabaseBackend::Postgres {
        "SELECT digest FROM plugin_versions WHERE plugin_id = $1::uuid AND status = 'active'"
    } else {
        "SELECT digest FROM plugin_versions WHERE plugin_id = ? AND status = 'active'"
    };
    let row = conn
        .query_one_raw(Statement::from_sql_and_values(backend, select, [plugin_id]))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let active: Option<String> = row
        .map(|row| row.try_get("", "digest"))
        .transpose()
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    match active.as_deref() {
        Some(active) if active == digest => Ok(true),
        Some(active) if active == replacing => Ok(false),
        None => Ok(false),
        _ => Err(HostError::new(
            "invalid_package",
            "installed plugin changed during upgrade",
        )),
    }
}

fn id_value(backend: DatabaseBackend, id: &Uuid) -> sea_orm::Value {
    if backend == DatabaseBackend::Postgres {
        id.to_string().into()
    } else {
        id.as_bytes().to_vec().into()
    }
}

struct KeptVersion {
    id: Uuid,
    version: String,
    digest: String,
    status: String,
}

async fn installation_status(
    conn: &impl ConnectionTrait,
    backend: DatabaseBackend,
    plugin: &str,
) -> Result<Option<String>, HostError> {
    let sql = if backend == DatabaseBackend::Postgres {
        "SELECT status FROM plugin_installations WHERE key = $1"
    } else {
        "SELECT status FROM plugin_installations WHERE key = ?"
    };
    let row = conn
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [plugin.into()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    row.map(|row| {
        row.try_get("", "status")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))
    })
    .transpose()
}

async fn kept_version(
    conn: &impl ConnectionTrait,
    backend: DatabaseBackend,
    plugin_id: &sea_orm::Value,
    column: &str,
    value: &str,
) -> Result<Option<KeptVersion>, HostError> {
    let sql = if backend == DatabaseBackend::Postgres {
        format!(
            "SELECT id::text AS id, version, digest, status FROM plugin_versions \
             WHERE plugin_id = $1::uuid AND {column} = $2"
        )
    } else {
        format!(
            "SELECT id, version, digest, status FROM plugin_versions \
             WHERE plugin_id = ? AND {column} = ?"
        )
    };
    let Some(row) = conn
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [plugin_id.clone(), value.into()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?
    else {
        return Ok(None);
    };
    let id = if backend == DatabaseBackend::Postgres {
        let raw: String = row
            .try_get("", "id")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        Uuid::parse_str(&raw).map_err(|e| HostError::new("invalid_package", e.to_string()))?
    } else {
        let raw: Vec<u8> = row
            .try_get("", "id")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        Uuid::from_slice(&raw).map_err(|e| HostError::new("invalid_package", e.to_string()))?
    };
    Ok(Some(KeptVersion {
        id,
        version: row
            .try_get("", "version")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
        digest: row
            .try_get("", "digest")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
        status: row
            .try_get("", "status")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
    }))
}

/// Picks the kept row a reinstall may reuse. Digest and version must name the same row.
async fn reusable_version(
    conn: &impl ConnectionTrait,
    backend: DatabaseBackend,
    plugin_id: &sea_orm::Value,
    version: &str,
    digest: &str,
    uninstalled: bool,
    upgrade: bool,
) -> Result<Option<Uuid>, HostError> {
    let by_digest = kept_version(conn, backend, plugin_id, "digest", digest).await?;
    let by_version = kept_version(conn, backend, plugin_id, "version", version).await?;
    let kept = match (by_digest, by_version) {
        (Some(digest_row), Some(version_row)) if digest_row.id != version_row.id => {
            return Err(HostError::new(
                "invalid_package",
                "package digest and version name different kept rows",
            ));
        }
        (Some(row), _) | (None, Some(row)) => row,
        (None, None) => return Ok(None),
    };
    if kept.version != version && !upgrade {
        return Err(HostError::new(
            "invalid_package",
            "package digest already belongs to another kept version",
        ));
    }
    if upgrade && kept.digest == digest {
        return Ok(Some(kept.id));
    }
    if !uninstalled {
        if kept.status == "active" && kept.digest == digest {
            return Ok(Some(kept.id));
        }
        return Err(HostError::new(
            "invalid_package",
            "kept version cannot be rewritten while the plugin is installed",
        ));
    }
    Ok(Some(kept.id))
}

async fn persist_install(
    host: &HostInner,
    package: &Package,
    installed_by: &str,
    replacing: Option<&str>,
    approve: bool,
) -> Result<bool, HostError> {
    let dialect = host.pool.dialect();
    let tx = host.pool.begin_global().await?;
    let plugin_id = Uuid::now_v7();
    let mut version_id = Uuid::now_v7();
    let mut reused = false;
    let change_id = Uuid::now_v7();
    let digest = package
        .digest
        .clone()
        .unwrap_or_else(|| digest_hex(&package.component));
    let publisher = package
        .manifest
        .id
        .split('.')
        .next()
        .unwrap_or("ecom")
        .to_string();
    let table_prefix = ecom_db::schema::declarative::table_prefix(&package.manifest.id);
    let manifest_json = serde_json::to_string(
        &toml::from_str::<toml::Value>(&package.manifest_toml)
            .map_err(|e| HostError::new("invalid_manifest", e.to_string()))?,
    )
    .map_err(|e| HostError::new("invalid_manifest", e.to_string()))?;
    let kind = package
        .manifest
        .kind
        .clone()
        .unwrap_or_else(|| "extension".into());
    let storage_key = format!(
        "plugins/{}/{}/{digest}.ecompkg",
        package.manifest.id, package.manifest.version
    );

    match dialect {
        ecom_db::Dialect::Postgres => {
            let uninstalled =
                installation_status(tx.conn(), DatabaseBackend::Postgres, &package.manifest.id)
                    .await?
                    .as_deref()
                    == Some("uninstalled");
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "INSERT INTO plugin_installations \
                     (id, key, publisher, kind, status, bundled, active_version_id, previous_version_id, table_prefix, created_at, updated_at) \
                     VALUES ($1::uuid, $2, $3, $4, 'installed', $5, NULL, NULL, $6, now(), now()) \
                     ON CONFLICT (key) DO UPDATE SET updated_at = now(), bundled = EXCLUDED.bundled, status = 'installed'",
                    [
                        plugin_id.to_string().into(),
                        package.manifest.id.clone().into(),
                        publisher.into(),
                        kind.into(),
                        package.bundled.into(),
                        table_prefix.into(),
                    ],
                ))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            let row = tx
                .conn()
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "SELECT id::text AS id FROM plugin_installations WHERE key = $1",
                    [package.manifest.id.clone().into()],
                ))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?
                .ok_or_else(|| HostError::new("invalid_package", "installation missing"))?;
            let stored_id: String = row
                .try_get("", "id")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            if let Some(replacing) = replacing
                && already_active(
                    tx.conn(),
                    DatabaseBackend::Postgres,
                    stored_id.clone().into(),
                    replacing,
                    &digest,
                )
                .await?
            {
                tx.rollback().await?;
                return Ok(true);
            }
            match reusable_version(
                tx.conn(),
                DatabaseBackend::Postgres,
                &stored_id.clone().into(),
                &package.manifest.version,
                &digest,
                uninstalled,
                replacing.is_some(),
            )
            .await
            {
                Ok(Some(kept)) => {
                    version_id = kept;
                    reused = true;
                }
                Ok(None) => {}
                Err(err) => {
                    tx.rollback().await?;
                    return Err(err);
                }
            }
            if reused && !uninstalled && replacing.is_none() {
                tx.commit().await?;
                return Ok(true);
            }
            if reused {
                tx.conn()
                    .execute_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Postgres,
                        "UPDATE plugin_versions SET version = $1, host_api = $2, status = 'pending_approval', \
                         digest = $3, size_bytes = $4, storage_key = $5, source_kind = $6, source_ref = $7, manifest = $8::jsonb, \
                         installed_by = $9, approved_by = NULL, approved_at = NULL, activated_at = NULL, \
                         updated_at = now() WHERE id = $10::uuid",
                        [
                            package.manifest.version.clone().into(),
                            package.manifest.host_api.clone().into(),
                            digest.clone().into(),
                            (package.component.len() as i64).into(),
                            storage_key.clone().into(),
                            package.source_kind.to_string().into(),
                            package.source_ref.clone().into(),
                            manifest_json.clone().into(),
                            installed_by.to_string().into(),
                            version_id.to_string().into(),
                        ],
                    ))
                    .await
                    .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            }
            if !reused {
                tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "INSERT INTO plugin_versions \
                     (id, plugin_id, version, host_api, status, digest, storage_key, size_bytes, source_kind, source_ref, manifest, installed_by, created_at, updated_at) \
                     VALUES ($1::uuid, $2::uuid, $3, $4, 'pending_approval', $5, $6, $7, $8, $9, $10::jsonb, $11, now(), now())",
                    [
                        version_id.to_string().into(),
                        stored_id.clone().into(),
                        package.manifest.version.clone().into(),
                        package.manifest.host_api.clone().into(),
                        digest.into(),
                        storage_key.into(),
                        (package.component.len() as i64).into(),
                        package.source_kind.to_string().into(),
                        package.source_ref.clone().into(),
                        manifest_json.into(),
                        installed_by.to_string().into(),
                    ],
                ))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            }
            record_capabilities(
                tx.conn(),
                DatabaseBackend::Postgres,
                stored_id.clone().into(),
                &version_id,
                package,
                reused,
            )
            .await?;
            let activated = finish_install(
                host,
                tx.conn(),
                DatabaseBackend::Postgres,
                stored_id.clone().into(),
                &version_id,
                package,
                installed_by,
                approve,
                change_id,
            )
            .await?;
            tx.commit().await?;
            return Ok(activated);
        }
        ecom_db::Dialect::Sqlite => {
            let uninstalled =
                installation_status(tx.conn(), DatabaseBackend::Sqlite, &package.manifest.id)
                    .await?
                    .as_deref()
                    == Some("uninstalled");
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Sqlite,
                    "INSERT INTO plugin_installations \
                     (id, key, publisher, kind, status, bundled, table_prefix, created_at, updated_at) \
                     VALUES (?, ?, ?, ?, 'installed', ?, ?, datetime('now'), datetime('now')) \
                     ON CONFLICT(key) DO UPDATE SET updated_at = datetime('now'), bundled = excluded.bundled, status = 'installed'",
                    [
                        plugin_id.as_bytes().to_vec().into(),
                        package.manifest.id.clone().into(),
                        publisher.into(),
                        kind.into(),
                        (package.bundled as i32).into(),
                        table_prefix.into(),
                    ],
                ))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            let row = tx
                .conn()
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Sqlite,
                    "SELECT id FROM plugin_installations WHERE key = ?",
                    [package.manifest.id.clone().into()],
                ))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?
                .ok_or_else(|| HostError::new("invalid_package", "installation missing"))?;
            let stored_id: Vec<u8> = row
                .try_get("", "id")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            if let Some(replacing) = replacing
                && already_active(
                    tx.conn(),
                    DatabaseBackend::Sqlite,
                    stored_id.clone().into(),
                    replacing,
                    &digest,
                )
                .await?
            {
                tx.rollback().await?;
                return Ok(true);
            }
            match reusable_version(
                tx.conn(),
                DatabaseBackend::Sqlite,
                &stored_id.clone().into(),
                &package.manifest.version,
                &digest,
                uninstalled,
                replacing.is_some(),
            )
            .await
            {
                Ok(Some(kept)) => {
                    version_id = kept;
                    reused = true;
                }
                Ok(None) => {}
                Err(err) => {
                    tx.rollback().await?;
                    return Err(err);
                }
            }
            if reused && !uninstalled && replacing.is_none() {
                tx.commit().await?;
                return Ok(true);
            }
            if reused {
                tx.conn()
                    .execute_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Sqlite,
                        "UPDATE plugin_versions SET version = ?, host_api = ?, status = 'pending_approval', \
                         digest = ?, size_bytes = ?, storage_key = ?, source_kind = ?, source_ref = ?, manifest = ?, \
                         installed_by = ?, approved_by = NULL, approved_at = NULL, \
                         activated_at = NULL, updated_at = datetime('now') WHERE id = ?",
                        [
                            package.manifest.version.clone().into(),
                            package.manifest.host_api.clone().into(),
                            digest.clone().into(),
                            (package.component.len() as i64).into(),
                            storage_key.clone().into(),
                            package.source_kind.to_string().into(),
                            package.source_ref.clone().into(),
                            manifest_json.clone().into(),
                            installed_by.to_string().into(),
                            version_id.as_bytes().to_vec().into(),
                        ],
                    ))
                    .await
                    .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            }
            if !reused {
                tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Sqlite,
                    "INSERT INTO plugin_versions \
                     (id, plugin_id, version, host_api, status, digest, storage_key, size_bytes, source_kind, source_ref, manifest, installed_by, created_at, updated_at) \
                     VALUES (?, ?, ?, ?, 'pending_approval', ?, ?, ?, ?, ?, ?, ?, datetime('now'), datetime('now'))",
                    [
                        version_id.as_bytes().to_vec().into(),
                        stored_id.clone().into(),
                        package.manifest.version.clone().into(),
                        package.manifest.host_api.clone().into(),
                        digest.into(),
                        storage_key.into(),
                        (package.component.len() as i64).into(),
                        package.source_kind.to_string().into(),
                        package.source_ref.clone().into(),
                        manifest_json.into(),
                        installed_by.to_string().into(),
                    ],
                ))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            }
            record_capabilities(
                tx.conn(),
                DatabaseBackend::Sqlite,
                stored_id.clone().into(),
                &version_id,
                package,
                reused,
            )
            .await?;
            let activated = finish_install(
                host,
                tx.conn(),
                DatabaseBackend::Sqlite,
                stored_id.clone().into(),
                &version_id,
                package,
                installed_by,
                approve,
                change_id,
            )
            .await?;
            tx.commit().await?;
            return Ok(activated);
        }
    }
}

struct InstalledRow {
    key: String,
    version: String,
    digest: String,
    source_kind: String,
    source_ref: String,
    bundled: bool,
}

async fn list_active_installs(host: &HostInner) -> Result<Vec<InstalledRow>, HostError> {
    let dialect = host.pool.dialect();
    let tx = host.pool.begin_global().await?;
    let rows = match dialect {
        ecom_db::Dialect::Postgres => tx
            .conn()
            .query_all_raw(Statement::from_string(
                DatabaseBackend::Postgres,
                "SELECT i.key AS plugin_key, v.version AS version, v.digest AS digest, v.source_kind AS source_kind, v.source_ref AS source_ref, i.bundled AS bundled \
                 FROM plugin_installations i \
                 JOIN plugin_versions v ON v.plugin_id = i.id \
                 WHERE i.status = 'installed' AND v.status = 'active'"
                    .to_string(),
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
        ecom_db::Dialect::Sqlite => tx
            .conn()
            .query_all_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT i.key AS plugin_key, v.version AS version, v.digest AS digest, v.source_kind AS source_kind, v.source_ref AS source_ref, i.bundled AS bundled \
                 FROM plugin_installations i \
                 JOIN plugin_versions v ON v.plugin_id = i.id \
                 WHERE i.status = 'installed' AND v.status = 'active'"
                    .to_string(),
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
    };
    let mut installed = Vec::new();
    for row in rows {
        let bundled = match dialect {
            ecom_db::Dialect::Postgres => row
                .try_get::<bool>("", "bundled")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
            ecom_db::Dialect::Sqlite => {
                row.try_get::<i32>("", "bundled")
                    .map_err(|e| HostError::new("invalid_package", e.to_string()))?
                    != 0
            }
        };
        installed.push(InstalledRow {
            key: row
                .try_get("", "plugin_key")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
            version: row
                .try_get("", "version")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
            digest: row
                .try_get("", "digest")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
            source_kind: row
                .try_get("", "source_kind")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
            source_ref: row
                .try_get("", "source_ref")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
            bundled,
        });
    }
    tx.rollback().await?;
    Ok(installed)
}

pub fn host_from_parts(pool: Pool, runtime: Runtime) -> Arc<HostInner> {
    let cache_dir = std::env::var_os("ECOM_PLUGINS__CACHE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("ecom-plugin-cache"));
    Arc::new(HostInner {
        pool,
        runtime,
        generation: AtomicU64::new(0),
        plugins: Mutex::new(HashMap::new()),
        standby: Mutex::new(HashMap::new()),
        pending: Mutex::new(HashMap::new()),
        registry: RwLock::new(Arc::new(RegistrySnapshot {
            generation: 0,
            plugins: HashMap::new(),
            standby: HashMap::new(),
        })),
        cache_dir: Mutex::new(cache_dir),
        plugin_locks: Mutex::new(HashMap::new()),
    })
}

struct PluginLock {
    _memory: tokio::sync::OwnedMutexGuard<()>,
    hold: Option<ecom_db::tx::DbTx>,
}

impl PluginLock {
    async fn release(mut self) -> Result<(), HostError> {
        if let Some(hold) = self.hold.take() {
            hold.commit().await?;
        }
        Ok(())
    }
}

fn plugin_lock_key(plugin: &str) -> i64 {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(plugin.as_bytes());
    i64::from_be_bytes(digest[..8].try_into().expect("digest prefix"))
}

async fn record_capabilities(
    conn: &impl ConnectionTrait,
    backend: DatabaseBackend,
    plugin_id: sea_orm::Value,
    version_id: &Uuid,
    package: &Package,
    reused: bool,
) -> Result<(), HostError> {
    let prior = if reused {
        let granted = version_grants(conn, backend, version_id).await?;
        let delete = if backend == DatabaseBackend::Postgres {
            "DELETE FROM plugin_capabilities WHERE plugin_version_id = $1::uuid"
        } else {
            "DELETE FROM plugin_capabilities WHERE plugin_version_id = ?"
        };
        conn.execute_raw(Statement::from_sql_and_values(
            backend,
            delete,
            [id_value(backend, version_id)],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        granted
    } else {
        prior_grants(conn, backend, plugin_id).await?
    };
    let declared = declared_capabilities(&package.manifest.capabilities);
    for (kind, value) in declared {
        let granted = package.bundled
            || prior
                .iter()
                .any(|(prior_kind, prior_value)| prior_kind == &kind && prior_value == &value);
        let status = if granted { "granted" } else { "requested" };
        let row_id = Uuid::now_v7();
        if backend == DatabaseBackend::Postgres {
            conn.execute_raw(Statement::from_sql_and_values(
                backend,
                "INSERT INTO plugin_capabilities \
                 (id, plugin_version_id, kind, value, status, decided_by, decided_at, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, $3, $4, $5, $6, CASE WHEN $5 = 'granted' THEN now() ELSE NULL END, now(), now())",
                [
                    row_id.to_string().into(),
                    version_id.to_string().into(),
                    kind.into(),
                    value.into(),
                    status.into(),
                    if granted {
                        "install".into()
                    } else {
                        sea_orm::Value::String(None)
                    },
                ],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        } else {
            conn.execute_raw(Statement::from_sql_and_values(
                backend,
                "INSERT INTO plugin_capabilities \
                 (id, plugin_version_id, kind, value, status, decided_by, decided_at, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, CASE WHEN ? = 'granted' THEN datetime('now') ELSE NULL END, datetime('now'), datetime('now'))",
                [
                    row_id.as_bytes().to_vec().into(),
                    version_id.as_bytes().to_vec().into(),
                    kind.into(),
                    value.into(),
                    status.into(),
                    if granted {
                        "install".into()
                    } else {
                        sea_orm::Value::String(None)
                    },
                    status.into(),
                ],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        }
    }
    Ok(())
}

async fn version_grants(
    conn: &impl ConnectionTrait,
    backend: DatabaseBackend,
    version_id: &Uuid,
) -> Result<Vec<(String, String)>, HostError> {
    let sql = if backend == DatabaseBackend::Postgres {
        "SELECT kind, value FROM plugin_capabilities \
         WHERE plugin_version_id = $1::uuid AND status = 'granted'"
    } else {
        "SELECT kind, value FROM plugin_capabilities \
         WHERE plugin_version_id = ? AND status = 'granted'"
    };
    let rows = conn
        .query_all_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [id_value(backend, version_id)],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let mut grants = Vec::new();
    for row in rows {
        grants.push((
            row.try_get("", "kind")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
            row.try_get("", "value")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
        ));
    }
    Ok(grants)
}

async fn prior_grants(
    conn: &impl ConnectionTrait,
    backend: DatabaseBackend,
    plugin_id: sea_orm::Value,
) -> Result<Vec<(String, String)>, HostError> {
    let sql = if backend == DatabaseBackend::Postgres {
        "SELECT c.kind AS kind, c.value AS value FROM plugin_capabilities c \
         JOIN plugin_versions v ON v.id = c.plugin_version_id \
         WHERE v.plugin_id = $1::uuid AND v.status = 'active' AND c.status = 'granted'"
    } else {
        "SELECT c.kind AS kind, c.value AS value FROM plugin_capabilities c \
         JOIN plugin_versions v ON v.id = c.plugin_version_id \
         WHERE v.plugin_id = ? AND v.status = 'active' AND c.status = 'granted'"
    };
    let rows = conn
        .query_all_raw(Statement::from_sql_and_values(backend, sql, [plugin_id]))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let mut grants = Vec::new();
    for row in rows {
        grants.push((
            row.try_get("", "kind")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
            row.try_get("", "value")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
        ));
    }
    Ok(grants)
}

async fn finish_install(
    host: &HostInner,
    conn: &impl ConnectionTrait,
    backend: DatabaseBackend,
    plugin_id: sea_orm::Value,
    version_id: &Uuid,
    _package: &Package,
    installed_by: &str,
    approve: bool,
    change_id: Uuid,
) -> Result<bool, HostError> {
    if approve {
        grant_requested(conn, backend, version_id, installed_by).await?;
    }
    if has_requested(conn, backend, version_id).await? {
        return Ok(false);
    }
    let _ = (
        host,
        conn,
        backend,
        plugin_id,
        version_id,
        installed_by,
        change_id,
    );
    // Activate after the install transaction commits so plugin DDL can see the row.
    Ok(true)
}

async fn has_requested(
    conn: &impl ConnectionTrait,
    backend: DatabaseBackend,
    version_id: &Uuid,
) -> Result<bool, HostError> {
    let sql = if backend == DatabaseBackend::Postgres {
        "SELECT 1 FROM plugin_capabilities WHERE plugin_version_id = $1::uuid AND status = 'requested' LIMIT 1"
    } else {
        "SELECT 1 FROM plugin_capabilities WHERE plugin_version_id = ? AND status = 'requested' LIMIT 1"
    };
    let row = conn
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [id_value(backend, version_id)],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    Ok(row.is_some())
}

async fn grant_requested(
    conn: &impl ConnectionTrait,
    backend: DatabaseBackend,
    version_id: &Uuid,
    decided_by: &str,
) -> Result<(), HostError> {
    let sql = if backend == DatabaseBackend::Postgres {
        "UPDATE plugin_capabilities SET status = 'granted', decided_by = $1, decided_at = now(), updated_at = now() \
         WHERE plugin_version_id = $2::uuid AND status = 'requested'"
    } else {
        "UPDATE plugin_capabilities SET status = 'granted', decided_by = ?, decided_at = datetime('now'), updated_at = datetime('now') \
         WHERE plugin_version_id = ? AND status = 'requested'"
    };
    conn.execute_raw(Statement::from_sql_and_values(
        backend,
        sql,
        [decided_by.into(), id_value(backend, version_id)],
    ))
    .await
    .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    Ok(())
}

async fn activate_version(
    host: &HostInner,
    conn: &impl ConnectionTrait,
    backend: DatabaseBackend,
    plugin_id: sea_orm::Value,
    version_id: &Uuid,
    decided_by: &str,
    change_id: Uuid,
) -> Result<(), HostError> {
    if backend == DatabaseBackend::Postgres {
        conn.execute_raw(Statement::from_sql_and_values(
            backend,
            "UPDATE plugin_versions SET status = 'retired', updated_at = now() \
             WHERE plugin_id = $1::uuid AND status = 'standby'",
            [plugin_id.clone()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        let previous = conn
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                "SELECT id::text AS id FROM plugin_versions \
                 WHERE plugin_id = $1::uuid AND status = 'active' AND id <> $2::uuid",
                [plugin_id.clone(), version_id.to_string().into()],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        conn.execute_raw(Statement::from_sql_and_values(
            backend,
            "UPDATE plugin_versions SET status = 'standby', updated_at = now() \
             WHERE plugin_id = $1::uuid AND status = 'active' AND id <> $2::uuid",
            [plugin_id.clone(), version_id.to_string().into()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        conn.execute_raw(Statement::from_sql_and_values(
            backend,
            "UPDATE plugin_versions SET status = 'active', approved_by = $1, approved_at = now(), \
             activated_at = now(), updated_at = now() WHERE id = $2::uuid",
            [decided_by.into(), version_id.to_string().into()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        let previous_id = previous
            .as_ref()
            .and_then(|row| row.try_get::<String>("", "id").ok());
        conn.execute_raw(Statement::from_sql_and_values(
            backend,
            "UPDATE plugin_installations SET active_version_id = $1::uuid, previous_version_id = $2::uuid, updated_at = now() WHERE id = $3::uuid",
            [
                version_id.to_string().into(),
                previous_id
                    .map(sea_orm::Value::from)
                    .unwrap_or(sea_orm::Value::String(None)),
                plugin_id.clone(),
            ],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        conn.execute_unprepared(
            "UPDATE plugin_registry_states SET generation = generation + 1, updated_at = now() WHERE singleton",
        )
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        let gen_row = conn
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Postgres,
                "SELECT generation FROM plugin_registry_states WHERE singleton",
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?
            .ok_or_else(|| HostError::new("invalid_package", "registry state missing"))?;
        let generation: i64 = gen_row
            .try_get("", "generation")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        conn.execute_raw(Statement::from_sql_and_values(
            backend,
            "INSERT INTO plugin_registry_changes (id, generation, kind, plugin_id, created_at, updated_at) \
             VALUES ($1::uuid, $2, 'plugin', $3::uuid, now(), now())",
            [change_id.to_string().into(), generation.into(), plugin_id],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        host.generation.store(generation as u64, Ordering::SeqCst);
    } else {
        conn.execute_raw(Statement::from_sql_and_values(
            backend,
            "UPDATE plugin_versions SET status = 'retired', updated_at = datetime('now') \
             WHERE plugin_id = ? AND status = 'standby'",
            [plugin_id.clone()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        let previous = conn
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                "SELECT id FROM plugin_versions \
                 WHERE plugin_id = ? AND status = 'active' AND id <> ?",
                [plugin_id.clone(), version_id.as_bytes().to_vec().into()],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        conn.execute_raw(Statement::from_sql_and_values(
            backend,
            "UPDATE plugin_versions SET status = 'standby', updated_at = datetime('now') \
             WHERE plugin_id = ? AND status = 'active' AND id <> ?",
            [plugin_id.clone(), version_id.as_bytes().to_vec().into()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        conn.execute_raw(Statement::from_sql_and_values(
            backend,
            "UPDATE plugin_versions SET status = 'active', approved_by = ?, approved_at = datetime('now'), \
             activated_at = datetime('now'), updated_at = datetime('now') WHERE id = ?",
            [decided_by.into(), version_id.as_bytes().to_vec().into()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        let previous_id = previous
            .as_ref()
            .and_then(|row| row.try_get::<Vec<u8>>("", "id").ok());
        conn.execute_raw(Statement::from_sql_and_values(
            backend,
            "UPDATE plugin_installations SET active_version_id = ?, previous_version_id = ?, updated_at = datetime('now') WHERE id = ?",
            [
                version_id.as_bytes().to_vec().into(),
                previous_id
                    .map(sea_orm::Value::from)
                    .unwrap_or(sea_orm::Value::Bytes(None)),
                plugin_id,
            ],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        conn.execute_unprepared(
            "UPDATE plugin_registry_states SET generation = generation + 1, updated_at = datetime('now') WHERE singleton = 1",
        )
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        host.generation.fetch_add(1, Ordering::SeqCst);
    }
    Ok(())
}

async fn load_active_grants(host: &HostInner, plugin_key: &str) -> Vec<(String, String)> {
    let backend = match host.pool.dialect() {
        ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
    };
    let sql = if backend == DatabaseBackend::Postgres {
        "SELECT c.kind AS kind, c.value AS value FROM plugin_capabilities c \
         JOIN plugin_versions v ON v.id = c.plugin_version_id \
         JOIN plugin_installations i ON i.id = v.plugin_id \
         WHERE i.key = $1 AND v.status = 'active' AND c.status = 'granted'"
    } else {
        "SELECT c.kind AS kind, c.value AS value FROM plugin_capabilities c \
         JOIN plugin_versions v ON v.id = c.plugin_version_id \
         JOIN plugin_installations i ON i.id = v.plugin_id \
         WHERE i.key = ? AND v.status = 'active' AND c.status = 'granted'"
    };
    let Ok(tx) = host.pool.begin_global().await else {
        return Vec::new();
    };
    let Ok(rows) = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [plugin_key.into()],
        ))
        .await
    else {
        let _ = tx.rollback().await;
        return Vec::new();
    };
    let mut grants = Vec::new();
    for row in rows {
        if let (Ok(kind), Ok(value)) = (row.try_get("", "kind"), row.try_get("", "value")) {
            grants.push((kind, value));
        }
    }
    let _ = tx.rollback().await;
    grants
}

impl HostInner {
    pub async fn decide_capability(
        &self,
        plugin: &str,
        version: &str,
        kind: &str,
        value: &str,
        grant: bool,
        decided_by: &str,
    ) -> Result<bool, HostError> {
        let lock = self.lock_plugin(plugin).await?;
        let decided = self
            .decide_capability_locked(plugin, version, kind, value, grant, decided_by)
            .await;
        lock.release().await?;
        decided
    }

    pub(crate) async fn decide_capabilities_atomic(
        &self,
        plugin: &str,
        version: &str,
        decisions: &[(String, String, String)],
        decided_by: &str,
    ) -> Result<(), HostError> {
        let lock = self.lock_plugin(plugin).await?;
        let decided = self
            .decide_capabilities_locked(plugin, version, decisions, decided_by)
            .await;
        lock.release().await?;
        decided
    }

    async fn decide_capabilities_locked(
        &self,
        plugin: &str,
        version: &str,
        decisions: &[(String, String, String)],
        decided_by: &str,
    ) -> Result<(), HostError> {
        let backend = match self.pool.dialect() {
            ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
            ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
        };
        // Activation reads the cached package, so refuse the save before any grant is written.
        stored_package_for(self, plugin, version)?;
        let rows = self.capability_rows(plugin, version).await?;
        let requested: Vec<_> = rows
            .iter()
            .filter(|row| row.2 == "requested")
            .cloned()
            .collect();
        if requested.is_empty() {
            let already = decisions.len() == rows.len()
                && decisions.iter().all(|(kind, value, status)| {
                    rows.iter()
                        .any(|row| row.0 == *kind && row.1 == *value && row.2 == *status)
                });
            if !already {
                return Err(HostError::new(
                    "invalid_package",
                    "capability decisions must cover every requested row",
                ));
            }
            return self
                .activate_if_pending(plugin, version, decided_by, backend)
                .await;
        }
        if requested.len() != decisions.len()
            || requested.iter().any(|(kind, value, _)| {
                !decisions
                    .iter()
                    .any(|(got_kind, got_value, _)| got_kind == kind && got_value == value)
            })
        {
            return Err(HostError::new(
                "invalid_package",
                "capability decisions must cover every requested row",
            ));
        }
        let tx = self.pool.begin_global().await?;
        let (_plugin_id, version_id) = pending_ids(tx.conn(), backend, plugin, version).await?;
        for (kind, value, status) in decisions {
            let next = match status.as_str() {
                "granted" => "granted",
                "denied" => "denied",
                _ => {
                    tx.rollback().await?;
                    return Err(HostError::new(
                        "invalid_package",
                        "capability status must be granted or denied",
                    ));
                }
            };
            let updated = if backend == DatabaseBackend::Postgres {
                tx.conn()
                    .execute_raw(Statement::from_sql_and_values(
                        backend,
                        "UPDATE plugin_capabilities SET status = $1, decided_by = $2, decided_at = now(), updated_at = now() \
                         WHERE plugin_version_id = $3::uuid AND kind = $4 AND value = $5 AND status = 'requested'",
                        [
                            next.into(),
                            decided_by.into(),
                            version_id.to_string().into(),
                            kind.clone().into(),
                            value.clone().into(),
                        ],
                    ))
                    .await
            } else {
                tx.conn()
                    .execute_raw(Statement::from_sql_and_values(
                        backend,
                        "UPDATE plugin_capabilities SET status = ?, decided_by = ?, decided_at = datetime('now'), updated_at = datetime('now') \
                         WHERE plugin_version_id = ? AND kind = ? AND value = ? AND status = 'requested'",
                        [
                            next.into(),
                            decided_by.into(),
                            version_id.as_bytes().to_vec().into(),
                            kind.clone().into(),
                            value.clone().into(),
                        ],
                    ))
                    .await
            }
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            if updated.rows_affected() == 0 {
                tx.rollback().await?;
                return Err(HostError::new(
                    "invalid_package",
                    "requested capability was not found",
                ));
            }
        }
        if has_requested(tx.conn(), backend, &version_id).await? {
            tx.rollback().await?;
            return Err(HostError::new(
                "invalid_package",
                "capability decisions must cover every requested row",
            ));
        }
        tx.commit().await?;
        self.activate_if_pending(plugin, version, decided_by, backend)
            .await
    }

    async fn activate_if_pending(
        &self,
        plugin: &str,
        version: &str,
        decided_by: &str,
        backend: DatabaseBackend,
    ) -> Result<(), HostError> {
        let tx = self.pool.begin_global().await?;
        let pending = pending_ids(tx.conn(), backend, plugin, version).await;
        let (plugin_id, version_id) = match pending {
            Ok(ids) => ids,
            Err(err) if err.message == "pending plugin version was not found" => {
                tx.rollback().await?;
                return Ok(());
            }
            Err(err) => {
                tx.rollback().await?;
                return Err(err);
            }
        };
        if let Err(err) = check_version_package(self, tx.conn(), backend, plugin, version).await {
            tx.rollback().await?;
            return Err(err);
        }
        tx.commit().await?;
        let package = stored_package_for(self, plugin, version)?;
        crate::plugin_data::apply_migrations(&self.pool, &package, plugin, version_id).await?;
        let tx = self.pool.begin_global().await?;
        activate_version(
            self,
            tx.conn(),
            backend,
            plugin_id,
            &version_id,
            decided_by,
            Uuid::now_v7(),
        )
        .await?;
        tx.commit().await?;
        self.publish_db_active(plugin).await?;
        Ok(())
    }

    async fn decide_capability_locked(
        &self,
        plugin: &str,
        version: &str,
        kind: &str,
        value: &str,
        grant: bool,
        decided_by: &str,
    ) -> Result<bool, HostError> {
        let backend = match self.pool.dialect() {
            ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
            ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
        };
        let tx = self.pool.begin_global().await?;
        let (plugin_id, version_id) = pending_ids(tx.conn(), backend, plugin, version).await?;
        let status = if grant { "granted" } else { "denied" };
        let updated = if backend == DatabaseBackend::Postgres {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend,
                    "UPDATE plugin_capabilities SET status = $1, decided_by = $2, decided_at = now(), updated_at = now() \
                     WHERE plugin_version_id = $3::uuid AND kind = $4 AND value = $5 AND status = 'requested'",
                    [
                        status.into(),
                        decided_by.into(),
                        version_id.to_string().into(),
                        kind.into(),
                        value.into(),
                    ],
                ))
                .await
        } else {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend,
                    "UPDATE plugin_capabilities SET status = ?, decided_by = ?, decided_at = datetime('now'), updated_at = datetime('now') \
                     WHERE plugin_version_id = ? AND kind = ? AND value = ? AND status = 'requested'",
                    [
                        status.into(),
                        decided_by.into(),
                        version_id.as_bytes().to_vec().into(),
                        kind.into(),
                        value.into(),
                    ],
                ))
                .await
        }
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        if updated.rows_affected() == 0 {
            tx.rollback().await?;
            return Err(HostError::new(
                "invalid_package",
                "requested capability was not found",
            ));
        }
        if has_requested(tx.conn(), backend, &version_id).await? {
            tx.commit().await?;
            return Ok(false);
        }
        if let Err(err) = check_version_package(self, tx.conn(), backend, plugin, version).await {
            tx.rollback().await?;
            return Err(err);
        }
        tx.commit().await?;
        let package = stored_package_for(self, plugin, version)?;
        crate::plugin_data::apply_migrations(&self.pool, &package, plugin, version_id).await?;
        let tx = self.pool.begin_global().await?;
        activate_version(
            self,
            tx.conn(),
            backend,
            plugin_id,
            &version_id,
            decided_by,
            Uuid::now_v7(),
        )
        .await?;
        tx.commit().await?;
        self.publish_db_active(plugin).await?;
        Ok(true)
    }

    pub async fn approve_version(
        &self,
        plugin: &str,
        version: &str,
        decided_by: &str,
    ) -> Result<(), HostError> {
        let lock = self.lock_plugin(plugin).await?;
        let approved = self
            .approve_version_locked(plugin, version, decided_by)
            .await;
        lock.release().await?;
        approved
    }

    async fn approve_version_locked(
        &self,
        plugin: &str,
        version: &str,
        decided_by: &str,
    ) -> Result<(), HostError> {
        let backend = match self.pool.dialect() {
            ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
            ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
        };
        let tx = self.pool.begin_global().await?;
        let (plugin_id, version_id) = pending_ids(tx.conn(), backend, plugin, version).await?;
        if let Err(err) = check_version_package(self, tx.conn(), backend, plugin, version).await {
            tx.rollback().await?;
            return Err(err);
        }
        grant_requested(tx.conn(), backend, &version_id, decided_by).await?;
        tx.commit().await?;
        let package = stored_package_for(self, plugin, version)?;
        crate::plugin_data::apply_migrations(&self.pool, &package, plugin, version_id).await?;
        let tx = self.pool.begin_global().await?;
        activate_version(
            self,
            tx.conn(),
            backend,
            plugin_id,
            &version_id,
            decided_by,
            Uuid::now_v7(),
        )
        .await?;
        tx.commit().await?;
        self.publish_db_active(plugin).await?;
        Ok(())
    }

    pub async fn reject_version(&self, plugin: &str, version: &str) -> Result<(), HostError> {
        let backend = match self.pool.dialect() {
            ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
            ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
        };
        let tx = self.pool.begin_global().await?;
        let (_, version_id) = pending_ids(tx.conn(), backend, plugin, version).await?;
        let sql = if backend == DatabaseBackend::Postgres {
            "UPDATE plugin_versions SET status = 'rejected', updated_at = now() WHERE id = $1::uuid"
        } else {
            "UPDATE plugin_versions SET status = 'rejected', updated_at = datetime('now') WHERE id = ?"
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend,
                sql,
                [id_value(backend, &version_id)],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        tx.commit().await?;
        self.pending.lock().expect("pending plugins").remove(plugin);
        Ok(())
    }

    pub async fn rollback(&self, plugin: &str) -> Result<(), HostError> {
        let lock = self.lock_plugin(plugin).await?;
        let previous = self
            .plugins
            .lock()
            .expect("plugin cache")
            .get(plugin)
            .cloned();
        let standby = self
            .standby
            .lock()
            .expect("standby plugins")
            .get(plugin)
            .cloned();
        let result = rollback_plugin(self, plugin).await;
        let published = if result.is_ok() {
            self.publish_db_active(plugin).await
        } else {
            Ok(())
        };
        if result.is_err() || published.is_err() {
            {
                let mut plugins = self.plugins.lock().expect("plugin cache");
                let mut held = self.standby.lock().expect("standby plugins");
                match previous {
                    Some(plugin_entry) => {
                        plugins.insert(plugin.to_string(), plugin_entry);
                    }
                    None => {
                        plugins.remove(plugin);
                    }
                }
                match standby {
                    Some(plugin_entry) => {
                        held.insert(plugin.to_string(), plugin_entry);
                    }
                    None => {
                        held.remove(plugin);
                    }
                }
            }
            self.publish_registry();
        }
        lock.release().await?;
        result?;
        published
    }

    pub async fn uninstall(&self, plugin: &str) -> Result<(), HostError> {
        let lock = self.lock_plugin(plugin).await?;
        let result = uninstall_plugin(self, plugin).await;
        if result.is_ok() {
            self.publish_db_active(plugin).await?;
        }
        lock.release().await?;
        result
    }

    pub async fn enable_for_store(
        &self,
        tenant: &ecom_kernel::TenantContext,
        plugin: &str,
    ) -> Result<(), HostError> {
        set_store_plugin(self, tenant, plugin, true).await
    }

    pub async fn disable_for_store(
        &self,
        tenant: &ecom_kernel::TenantContext,
        plugin: &str,
    ) -> Result<(), HostError> {
        set_store_plugin(self, tenant, plugin, false).await
    }

    pub async fn purge(&self, plugin: &str) -> Result<(), HostError> {
        let lock = self.lock_plugin(plugin).await?;
        let result = purge_plugin(self, plugin).await;
        lock.release().await?;
        result
    }
}

async fn pending_ids(
    conn: &impl ConnectionTrait,
    backend: DatabaseBackend,
    plugin: &str,
    version: &str,
) -> Result<(sea_orm::Value, Uuid), HostError> {
    let sql = if backend == DatabaseBackend::Postgres {
        "SELECT i.id::text AS plugin_id, v.id::text AS version_id FROM plugin_installations i \
         JOIN plugin_versions v ON v.plugin_id = i.id \
         WHERE i.key = $1 AND v.version = $2 AND v.status = 'pending_approval' \
         FOR UPDATE OF v"
    } else {
        "SELECT i.id AS plugin_id, v.id AS version_id FROM plugin_installations i \
         JOIN plugin_versions v ON v.plugin_id = i.id \
         WHERE i.key = ? AND v.version = ? AND v.status = 'pending_approval'"
    };
    let row = conn
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [plugin.into(), version.into()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?
        .ok_or_else(|| HostError::new("invalid_package", "pending plugin version was not found"))?;
    if backend == DatabaseBackend::Postgres {
        let plugin_id: String = row
            .try_get("", "plugin_id")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        let version_id: String = row
            .try_get("", "version_id")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        Ok((
            plugin_id.into(),
            Uuid::parse_str(&version_id)
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
        ))
    } else {
        let plugin_id: Vec<u8> = row
            .try_get("", "plugin_id")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        let version_id: Vec<u8> = row
            .try_get("", "version_id")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        Ok((
            plugin_id.into(),
            Uuid::from_slice(&version_id)
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
        ))
    }
}

async fn check_version_package(
    host: &HostInner,
    conn: &impl ConnectionTrait,
    backend: DatabaseBackend,
    plugin: &str,
    version: &str,
) -> Result<(), HostError> {
    let row = load_version_row(conn, backend, plugin, version).await?;
    if row.bundled || row.source_kind == "bundled" {
        return Ok(());
    }
    load_stored_package(host, &row)?;
    Ok(())
}

async fn load_version_row(
    conn: &impl ConnectionTrait,
    backend: DatabaseBackend,
    plugin: &str,
    version: &str,
) -> Result<InstalledRow, HostError> {
    let sql = if backend == DatabaseBackend::Postgres {
        "SELECT v.version AS version, v.digest AS digest, v.source_kind AS source_kind, v.source_ref AS source_ref, i.bundled AS bundled \
         FROM plugin_installations i \
         JOIN plugin_versions v ON v.plugin_id = i.id \
         WHERE i.key = $1 AND v.version = $2"
    } else {
        "SELECT v.version AS version, v.digest AS digest, v.source_kind AS source_kind, v.source_ref AS source_ref, i.bundled AS bundled \
         FROM plugin_installations i \
         JOIN plugin_versions v ON v.plugin_id = i.id \
         WHERE i.key = ? AND v.version = ?"
    };
    let row = conn
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [plugin.into(), version.into()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?
        .ok_or_else(|| HostError::new("invalid_package", "plugin version was not found"))?;
    let bundled = match backend {
        DatabaseBackend::Postgres => row
            .try_get::<bool>("", "bundled")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
        _ => {
            row.try_get::<i32>("", "bundled")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?
                != 0
        }
    };
    let installed = InstalledRow {
        key: plugin.to_string(),
        version: row
            .try_get("", "version")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
        digest: row
            .try_get("", "digest")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
        source_kind: row
            .try_get("", "source_kind")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
        source_ref: row
            .try_get("", "source_ref")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
        bundled,
    };
    Ok(installed)
}

fn stored_package_for(host: &HostInner, plugin: &str, version: &str) -> Result<Package, HostError> {
    let dir = stored_package_dir(host, plugin, version);
    if dir.join("plugin.toml").is_file() || dir.join("manifest.toml").is_file() {
        let mut package = crate::package::read_package_dir(&dir)?;
        verified_migrations(&dir, &mut package)?;
        return Ok(package);
    }
    crate::package::bundled_package(plugin)
}

fn verified_migrations(dir: &std::path::Path, package: &mut Package) -> Result<(), HostError> {
    let archive = dir.join("package.ecompkg");
    let verified = if archive.is_file() {
        let bytes =
            fs::read(&archive).map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        let migrations = crate::package::archive_migrations(&bytes)?;
        package.archive = Some(bytes);
        migrations
    } else {
        read_migration_snapshot(&dir.join("verified-migrations"))?
    };
    if verified != package.migrations {
        return Err(HostError::new(
            "invalid_package",
            "cached plugin migrations no longer match the installed package",
        ));
    }
    package.migrations = verified;
    Ok(())
}

fn read_migration_snapshot(dir: &std::path::Path) -> Result<Vec<(String, String)>, HostError> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| HostError::new("invalid_package", e.to_string()))? {
        let entry = entry.map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".toml") {
            let source = fs::read_to_string(entry.path())
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            files.push((name, source));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

impl HostInner {
    async fn activate_ready_version(&self, package: &Package) -> Result<(), HostError> {
        let backend = match self.pool.dialect() {
            ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
            ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
        };
        let lookup = self.pool.begin_global().await?;
        let version_id = version_id_for(
            lookup.conn(),
            backend,
            &package.manifest.id,
            &package.manifest.version,
        )
        .await?;
        let status_sql = if backend == DatabaseBackend::Postgres {
            "SELECT status FROM plugin_versions WHERE id = $1::uuid"
        } else {
            "SELECT status FROM plugin_versions WHERE id = ?"
        };
        let status_row = lookup
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                status_sql,
                [id_value(backend, &version_id)],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?
            .ok_or_else(|| HostError::new("invalid_package", "plugin version was not found"))?;
        let status: String = status_row
            .try_get("", "status")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        lookup.commit().await?;
        if status == "active" {
            return Ok(());
        }
        crate::plugin_data::apply_migrations(&self.pool, package, &package.manifest.id, version_id)
            .await?;
        let tx = self.pool.begin_global().await?;
        let plugin_id = installation_id(tx.conn(), backend, &package.manifest.id).await?;
        activate_version(
            self,
            tx.conn(),
            backend,
            plugin_id,
            &version_id,
            "cli",
            Uuid::now_v7(),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

async fn version_id_for(
    conn: &impl ConnectionTrait,
    backend: DatabaseBackend,
    plugin: &str,
    version: &str,
) -> Result<Uuid, HostError> {
    let sql = if backend == DatabaseBackend::Postgres {
        "SELECT v.id::text AS id FROM plugin_versions v JOIN plugin_installations i ON i.id = v.plugin_id \
         WHERE i.key = $1 AND v.version = $2"
    } else {
        "SELECT v.id FROM plugin_versions v JOIN plugin_installations i ON i.id = v.plugin_id \
         WHERE i.key = ? AND v.version = ?"
    };
    let row = conn
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [plugin.into(), version.into()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?
        .ok_or_else(|| HostError::new("invalid_package", "plugin version was not found"))?;
    match backend {
        DatabaseBackend::Postgres => {
            let text: String = row
                .try_get("", "id")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            text.parse()
                .map_err(|e: uuid::Error| HostError::new("invalid_package", e.to_string()))
        }
        _ => {
            let bytes: Vec<u8> = row
                .try_get("", "id")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            Uuid::from_slice(&bytes).map_err(|e| HostError::new("invalid_package", e.to_string()))
        }
    }
}

fn stored_package_dir(host: &HostInner, id: &str, version: &str) -> PathBuf {
    host.cache_root().join("plugins").join(id).join(version)
}

fn persist_stored_package(host: &HostInner, package: &Package) -> Result<(), HostError> {
    let dir = stored_package_dir(host, &package.manifest.id, &package.manifest.version);
    fs::create_dir_all(&dir).map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let manifest_name = if package.manifest_toml.contains("id =") {
        "plugin.toml"
    } else {
        "manifest.toml"
    };
    fs::write(dir.join(manifest_name), &package.manifest_toml)
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let component_name = package
        .manifest
        .component
        .clone()
        .unwrap_or_else(|| "component.wasm".into());
    fs::write(dir.join(component_name), &package.component)
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let migrations = dir.join("migrations");
    let _ = fs::remove_dir_all(&migrations);
    if !package.migrations.is_empty() {
        fs::create_dir_all(&migrations)
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        for (name, source) in &package.migrations {
            fs::write(migrations.join(name), source)
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        }
    }
    let verified = dir.join("verified-migrations");
    let _ = fs::remove_dir_all(&verified);
    if !package.migrations.is_empty() {
        fs::create_dir_all(&verified)
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        for (name, source) in &package.migrations {
            fs::write(verified.join(name), source)
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        }
    }
    let archive_path = dir.join("package.ecompkg");
    if let Some(archive) = &package.archive {
        fs::write(&archive_path, archive)
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    } else if archive_path.exists() {
        fs::remove_file(&archive_path)
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    }
    Ok(())
}

fn stored_component_matches(
    host: &HostInner,
    row: &InstalledRow,
    package: &Package,
) -> Result<(), HostError> {
    let archive = stored_package_dir(host, &row.key, &row.version).join("package.ecompkg");
    if archive.is_file() {
        let bytes =
            fs::read(&archive).map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        let component_name = package
            .manifest
            .component
            .clone()
            .unwrap_or_else(|| "component.wasm".into());
        let (digest, component) = crate::package::archive_component(&bytes, &component_name)?;
        if digest == row.digest && component == package.component {
            return Ok(());
        }
    } else if digest_hex(&package.component) == row.digest {
        return Ok(());
    }
    Err(HostError::new(
        "invalid_package",
        format!(
            "stored component for {} does not match the active digest",
            row.key
        ),
    ))
}

fn load_stored_package(host: &HostInner, row: &InstalledRow) -> Result<Package, HostError> {
    let dir = stored_package_dir(host, &row.key, &row.version);
    if dir.join("plugin.toml").is_file() || dir.join("manifest.toml").is_file() {
        let mut package = crate::package::read_package_dir(&dir)?;
        verified_migrations(&dir, &mut package)?;
        package.source_kind = match row.source_kind.as_str() {
            "url" => "url",
            "oci" => "oci",
            "bundled" => "bundled",
            _ => "file",
        };
        package.source_ref = row.source_ref.clone();
        package.bundled = row.bundled;
        stored_component_matches(host, row, &package)?;
        return Ok(package);
    }
    let source = Path::new(&row.source_ref);
    if source.is_dir() {
        let package = crate::package::read_package_dir(source)?;
        stored_component_matches(host, row, &package)?;
        return Ok(package);
    }
    Err(HostError::new(
        "invalid_package",
        format!("stored package for {} is missing", row.key),
    ))
}

async fn load_generation(host: &HostInner) -> Result<(), HostError> {
    let backend = match host.pool.dialect() {
        ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
    };
    let tx = host.pool.begin_global().await?;
    let sql = if backend == DatabaseBackend::Postgres {
        "SELECT generation FROM plugin_registry_states WHERE singleton"
    } else {
        "SELECT generation FROM plugin_registry_states WHERE singleton = 1"
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_string(backend, sql))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?
        .ok_or_else(|| HostError::new("invalid_package", "registry state missing"))?;
    let generation: i64 = row
        .try_get("", "generation")
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    tx.rollback().await?;
    host.generation.store(generation as u64, Ordering::SeqCst);
    host.publish_registry();
    Ok(())
}

async fn bump_generation(host: &HostInner) -> Result<(), HostError> {
    let dialect = host.pool.dialect();
    let tx = host.pool.begin_global().await?;
    match dialect {
        ecom_db::Dialect::Postgres => {
            tx.conn()
                .execute_unprepared(
                    "UPDATE plugin_registry_states SET generation = generation + 1, updated_at = now() WHERE singleton",
                )
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            let gen_row = tx
                .conn()
                .query_one_raw(Statement::from_string(
                    DatabaseBackend::Postgres,
                    "SELECT generation FROM plugin_registry_states WHERE singleton",
                ))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?
                .ok_or_else(|| HostError::new("invalid_package", "registry state missing"))?;
            let generation: i64 = gen_row
                .try_get("", "generation")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            host.generation.store(generation as u64, Ordering::SeqCst);
        }
        ecom_db::Dialect::Sqlite => {
            tx.conn()
                .execute_unprepared(
                    "UPDATE plugin_registry_states SET generation = generation + 1, updated_at = datetime('now') WHERE singleton = 1",
                )
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            host.generation.fetch_add(1, Ordering::SeqCst);
        }
    }
    tx.commit().await?;
    host.publish_registry();
    Ok(())
}

async fn rollback_plugin(host: &HostInner, plugin: &str) -> Result<(), HostError> {
    let backend = match host.pool.dialect() {
        ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
    };
    let tx = host.pool.begin_global().await?;
    let sql = if backend == DatabaseBackend::Postgres {
        "SELECT i.id::text AS plugin_id, a.id::text AS active_id, s.id::text AS standby_id, s.version AS standby_version \
         FROM plugin_installations i \
         JOIN plugin_versions a ON a.id = i.active_version_id \
         JOIN plugin_versions s ON s.plugin_id = i.id AND s.status = 'standby' \
         WHERE i.key = $1 AND i.status = 'installed'"
    } else {
        "SELECT i.id AS plugin_id, a.id AS active_id, s.id AS standby_id, s.version AS standby_version \
         FROM plugin_installations i \
         JOIN plugin_versions a ON a.id = i.active_version_id \
         JOIN plugin_versions s ON s.plugin_id = i.id AND s.status = 'standby' \
         WHERE i.key = ? AND i.status = 'installed'"
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [plugin.into()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?
        .ok_or_else(|| HostError::new("no_previous_version", "no standby version to restore"))?;
    let (_plugin_id, active_id, standby_id, standby_version) =
        if backend == DatabaseBackend::Postgres {
            let _plugin_id: String = row
                .try_get("", "plugin_id")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            let active_id: String = row
                .try_get("", "active_id")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            let standby_id: String = row
                .try_get("", "standby_id")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            let standby_version: String = row
                .try_get("", "standby_version")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            (
                _plugin_id,
                Uuid::parse_str(&active_id)
                    .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
                Uuid::parse_str(&standby_id)
                    .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
                standby_version,
            )
        } else {
            let plugin_id: Vec<u8> = row
                .try_get("", "plugin_id")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            let active_id: Vec<u8> = row
                .try_get("", "active_id")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            let standby_id: Vec<u8> = row
                .try_get("", "standby_id")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            let standby_version: String = row
                .try_get("", "standby_version")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            let _ = plugin_id;
            (
                String::new(),
                Uuid::from_slice(&active_id)
                    .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
                Uuid::from_slice(&standby_id)
                    .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
                standby_version,
            )
        };
    if let Err(err) =
        check_version_package(host, tx.conn(), backend, plugin, &standby_version).await
    {
        tx.rollback().await?;
        return Err(err);
    }
    if backend == DatabaseBackend::Postgres {
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend,
                "UPDATE plugin_versions SET status = 'standby', updated_at = now() WHERE id = $1::uuid",
                [active_id.to_string().into()],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend,
                "UPDATE plugin_versions SET status = 'active', activated_at = now(), updated_at = now() WHERE id = $1::uuid",
                [standby_id.to_string().into()],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend,
                "UPDATE plugin_installations SET active_version_id = $1::uuid, previous_version_id = $2::uuid, updated_at = now() \
                 WHERE key = $3",
                [
                    standby_id.to_string().into(),
                    active_id.to_string().into(),
                    plugin.into(),
                ],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    } else {
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend,
                "UPDATE plugin_versions SET status = 'standby', updated_at = datetime('now') WHERE id = ?",
                [active_id.as_bytes().to_vec().into()],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend,
                "UPDATE plugin_versions SET status = 'active', activated_at = datetime('now'), updated_at = datetime('now') WHERE id = ?",
                [standby_id.as_bytes().to_vec().into()],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend,
                "UPDATE plugin_installations SET active_version_id = ?, previous_version_id = ?, updated_at = datetime('now') \
                 WHERE key = ?",
                [
                    standby_id.as_bytes().to_vec().into(),
                    active_id.as_bytes().to_vec().into(),
                    plugin.into(),
                ],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    }
    tx.commit().await?;
    {
        let mut plugins = host.plugins.lock().expect("plugin cache");
        let mut standby = host.standby.lock().expect("standby plugins");
        if let (Some(active), Some(previous)) = (plugins.remove(plugin), standby.remove(plugin)) {
            plugins.insert(plugin.to_string(), previous);
            standby.insert(plugin.to_string(), active);
        }
    }
    bump_generation(host).await?;
    if !host
        .plugins
        .lock()
        .expect("plugin cache")
        .contains_key(plugin)
    {
        host.publish_db_active(plugin).await?;
    }
    Ok(())
}

async fn uninstall_plugin(host: &HostInner, plugin: &str) -> Result<(), HostError> {
    if store_selects_bundled_default(host, plugin).await? {
        return Err(HostError::new(
            "plugin_in_use",
            "bundled default provider is still selected by a store",
        ));
    }
    let backend = match host.pool.dialect() {
        ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
    };
    let tx = host.pool.begin_global().await?;
    let installation = installation_id(tx.conn(), backend, plugin).await?;
    if backend == DatabaseBackend::Postgres {
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend,
                "UPDATE plugin_installations SET status = 'uninstalled', uninstalled_at = now(), updated_at = now() WHERE key = $1",
                [plugin.into()],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        for store_id in visible_store_ids(tx.conn(), host.pool.dialect()).await? {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend,
                    "SELECT set_config('app.store_id', $1, true)",
                    [store_id.to_string().into()],
                ))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend,
                    "UPDATE store_plugins SET status = 'disabled', disabled_at = now(), updated_at = now() WHERE plugin_id = $1::uuid",
                    [installation.clone()],
                ))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        }
    } else {
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend,
                "UPDATE plugin_installations SET status = 'uninstalled', uninstalled_at = datetime('now'), updated_at = datetime('now') WHERE key = ?",
                [plugin.into()],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend,
                "UPDATE store_plugins SET status = 'disabled', disabled_at = datetime('now'), updated_at = datetime('now') WHERE plugin_id = ?",
                [installation],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    }
    tx.commit().await?;
    host.plugins.lock().expect("plugin cache").remove(plugin);
    host.standby.lock().expect("standby plugins").remove(plugin);
    bump_generation(host).await?;
    Ok(())
}

async fn purge_plugin(host: &HostInner, plugin: &str) -> Result<(), HostError> {
    let backend = match host.pool.dialect() {
        ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
    };
    let tx = host.pool.begin_global().await?;
    let status_sql = if backend == DatabaseBackend::Postgres {
        "SELECT status FROM plugin_installations WHERE key = $1"
    } else {
        "SELECT status FROM plugin_installations WHERE key = ?"
    };
    let status: String = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            status_sql,
            [plugin.into()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?
        .ok_or_else(|| HostError::new("invalid_package", "plugin is not installed"))?
        .try_get("", "status")
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    if status != "uninstalled" {
        tx.rollback().await?;
        return Err(HostError::new(
            "invalid_package",
            "purge requires the plugin to be uninstalled",
        ));
    }
    tx.commit().await?;
    crate::plugin_data::drop_plugin_tables(&host.pool, plugin).await?;
    let tx = host.pool.begin_global().await?;
    let installation = installation_id(tx.conn(), backend, plugin).await?;
    if backend == DatabaseBackend::Postgres {
        for store_id in visible_store_ids(tx.conn(), host.pool.dialect()).await? {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend,
                    "SELECT set_config('app.store_id', $1, true)",
                    [store_id.to_string().into()],
                ))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            ecom_kernel::custom_fields::drop_plugin_definitions(
                tx.conn(),
                host.pool.dialect(),
                store_id,
                plugin,
            )
            .await
            .map_err(|e| HostError::new("invalid_package", e))?;
            for sql in [
                "DELETE FROM store_plugin_secrets WHERE store_plugin_id IN (SELECT id FROM store_plugins WHERE plugin_id = $1::uuid)",
                "DELETE FROM plugin_webhook_endpoints WHERE store_plugin_id IN (SELECT id FROM store_plugins WHERE plugin_id = $1::uuid)",
                "DELETE FROM plugin_inbound_webhooks WHERE store_plugin_id IN (SELECT id FROM store_plugins WHERE plugin_id = $1::uuid)",
                "DELETE FROM store_plugins WHERE plugin_id = $1::uuid",
            ] {
                tx.conn()
                    .execute_raw(Statement::from_sql_and_values(
                        backend,
                        sql,
                        [installation.clone()],
                    ))
                    .await
                    .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            }
        }
    } else {
        for store_id in visible_store_ids(tx.conn(), host.pool.dialect()).await? {
            ecom_kernel::custom_fields::drop_plugin_definitions(
                tx.conn(),
                host.pool.dialect(),
                store_id,
                plugin,
            )
            .await
            .map_err(|e| HostError::new("invalid_package", e))?;
        }
        for sql in [
            "DELETE FROM store_plugin_secrets WHERE store_plugin_id IN (SELECT id FROM store_plugins WHERE plugin_id = ?)",
            "DELETE FROM plugin_webhook_endpoints WHERE store_plugin_id IN (SELECT id FROM store_plugins WHERE plugin_id = ?)",
            "DELETE FROM plugin_inbound_webhooks WHERE store_plugin_id IN (SELECT id FROM store_plugins WHERE plugin_id = ?)",
            "DELETE FROM store_plugins WHERE plugin_id = ?",
        ] {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend,
                    sql,
                    [installation.clone()],
                ))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        }
    }
    let clear_sql = if backend == DatabaseBackend::Postgres {
        "UPDATE plugin_installations SET active_version_id = NULL, previous_version_id = NULL, updated_at = now() WHERE key = $1"
    } else {
        "UPDATE plugin_installations SET active_version_id = NULL, previous_version_id = NULL, updated_at = datetime('now') WHERE key = ?"
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend,
            clear_sql,
            [plugin.into()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let capability_sql = if backend == DatabaseBackend::Postgres {
        "DELETE FROM plugin_capabilities WHERE plugin_version_id IN (SELECT id FROM plugin_versions WHERE plugin_id = $1::uuid)"
    } else {
        "DELETE FROM plugin_capabilities WHERE plugin_version_id IN (SELECT id FROM plugin_versions WHERE plugin_id = ?)"
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend,
            capability_sql,
            [installation.clone()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let version_sql = if backend == DatabaseBackend::Postgres {
        "DELETE FROM plugin_versions WHERE plugin_id = $1::uuid"
    } else {
        "DELETE FROM plugin_versions WHERE plugin_id = ?"
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend,
            version_sql,
            [installation],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    tx.commit().await?;
    let dir = host.cache_root().join("plugins").join(plugin);
    let _ = fs::remove_dir_all(dir);
    Ok(())
}

async fn installation_id(
    conn: &impl ConnectionTrait,
    backend: DatabaseBackend,
    plugin: &str,
) -> Result<sea_orm::Value, HostError> {
    let sql = if backend == DatabaseBackend::Postgres {
        "SELECT id::text AS id FROM plugin_installations WHERE key = $1"
    } else {
        "SELECT id FROM plugin_installations WHERE key = ?"
    };
    let row = conn
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [plugin.into()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?
        .ok_or_else(|| HostError::new("invalid_package", "plugin is not installed"))?;
    if backend == DatabaseBackend::Postgres {
        let id: String = row
            .try_get("", "id")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        Ok(id.into())
    } else {
        let id: Vec<u8> = row
            .try_get("", "id")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        Ok(id.into())
    }
}

async fn list_store_page(
    conn: &impl ConnectionTrait,
    dialect: ecom_db::Dialect,
    after: Option<Uuid>,
) -> Result<Vec<Uuid>, HostError> {
    match ecom_db::system::list_store_ids(conn, dialect, after, 1000).await {
        Ok(stores) => Ok(stores),
        Err(_) if dialect == ecom_db::Dialect::Postgres => {
            conn.execute_unprepared("SET LOCAL ROLE ecom_system")
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            let stores = ecom_db::system::list_store_ids(conn, dialect, after, 1000)
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            conn.execute_unprepared("RESET ROLE")
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            Ok(stores)
        }
        Err(err) => Err(HostError::new("invalid_package", err.to_string())),
    }
}

async fn visible_store_ids(
    conn: &impl ConnectionTrait,
    dialect: ecom_db::Dialect,
) -> Result<Vec<Uuid>, HostError> {
    let mut stores = Vec::new();
    let mut after = None;
    loop {
        let page = list_store_page(conn, dialect, after).await?;
        let short = page.len() < 1000;
        after = page.last().copied();
        stores.extend(page);
        if short {
            return Ok(stores);
        }
    }
}

async fn store_selects_bundled_default(host: &HostInner, plugin: &str) -> Result<bool, HostError> {
    let bundled = crate::package::bundled_package(plugin).ok();
    let Some(package) = bundled else {
        return Ok(false);
    };
    if package.manifest.default_enabled != Some(true) {
        return Ok(false);
    }
    let backend = match host.pool.dialect() {
        ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
    };
    let tx = host.pool.begin_global().await?;
    let installation = match installation_id(tx.conn(), backend, plugin).await {
        Ok(id) => id,
        Err(_) => {
            tx.rollback().await?;
            return Ok(false);
        }
    };
    let dialect = host.pool.dialect();
    let stores = visible_store_ids(tx.conn(), dialect).await?;
    let platform_default = package.manifest.providers.iter().any(|provider| {
        matches!(
            contract_name(&provider.contract),
            Some("tax" | "delivery-rate" | "email-delivery" | "pricing" | "inventory" | "search")
        )
    });
    if platform_default && !stores.is_empty() {
        tx.rollback().await?;
        return Ok(true);
    }
    for store_id in stores {
        if dialect == ecom_db::Dialect::Postgres {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "SELECT set_config('app.store_id', $1, true)",
                    [store_id.to_string().into()],
                ))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        }
        let enabled_sql = if backend == DatabaseBackend::Postgres {
            "SELECT 1 FROM store_plugins WHERE plugin_id = $1::uuid AND status = 'enabled' LIMIT 1"
        } else {
            "SELECT 1 FROM store_plugins WHERE plugin_id = ? AND status = 'enabled' LIMIT 1"
        };
        let enabled = tx
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                enabled_sql,
                [installation.clone()],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        if enabled.is_some() {
            tx.rollback().await?;
            return Ok(true);
        }
        let provider_sql = if backend == DatabaseBackend::Postgres {
            "SELECT 1 FROM payment_methods WHERE provider = $1 OR provider LIKE $2 LIMIT 1"
        } else {
            "SELECT 1 FROM payment_methods WHERE provider = ? OR provider LIKE ? LIMIT 1"
        };
        let selected = tx
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                provider_sql,
                [plugin.into(), format!("{plugin}:%").into()],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        if selected.is_some() {
            tx.rollback().await?;
            return Ok(true);
        }
    }
    tx.rollback().await?;
    Ok(false)
}

async fn set_store_plugin(
    host: &HostInner,
    tenant: &ecom_kernel::TenantContext,
    plugin: &str,
    enabled: bool,
) -> Result<(), HostError> {
    let backend = match host.pool.dialect() {
        ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
    };
    let global = host.pool.begin_global().await?;
    let installation = installation_id(global.conn(), backend, plugin).await?;
    let version: String = {
        let sql = if backend == DatabaseBackend::Postgres {
            "SELECT v.version FROM plugin_versions v JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = $1 AND v.status = 'active'"
        } else {
            "SELECT v.version FROM plugin_versions v JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = ? AND v.status = 'active'"
        };
        global
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                sql,
                [plugin.into()],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?
            .ok_or_else(|| HostError::new("plugin_not_active", "plugin is not active"))?
            .try_get("", "version")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?
    };
    let manifest_toml: String = {
        let sql = if backend == DatabaseBackend::Postgres {
            "SELECT manifest FROM plugin_versions v JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = $1 AND v.status = 'active'"
        } else {
            "SELECT manifest FROM plugin_versions v JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = ? AND v.status = 'active'"
        };
        let row = global
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                sql,
                [plugin.into()],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?
            .ok_or_else(|| HostError::new("plugin_not_active", "plugin is not active"))?;
        match backend {
            DatabaseBackend::Postgres => {
                let value: serde_json::Value = row
                    .try_get("", "manifest")
                    .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
                value.to_string()
            }
            _ => row
                .try_get("", "manifest")
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
        }
    };
    global.commit().await?;
    let manifest: crate::manifest::Manifest = if manifest_toml.trim_start().starts_with('{') {
        serde_json::from_str(&manifest_toml)
            .map_err(|e| HostError::new("invalid_manifest", e.to_string()))?
    } else {
        crate::manifest::parse_manifest(&manifest_toml)?
    };
    let db = ecom_kernel::Db::new(host.pool.clone());
    let tx = db
        .begin(tenant)
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let status = if enabled { "enabled" } else { "disabled" };
    let sql = match host.pool.dialect() {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO store_plugins (id, store_id, plugin_id, status, config_version, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, $4, $5, now(), now()) \
             ON CONFLICT (store_id, plugin_id) DO UPDATE SET status = EXCLUDED.status, updated_at = now()"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO store_plugins (id, store_id, plugin_id, status, config_version, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, datetime('now'), datetime('now')) \
             ON CONFLICT (store_id, plugin_id) DO UPDATE SET status = excluded.status, updated_at = datetime('now')"
        }
    };
    let installation_uuid = match &installation {
        sea_orm::Value::String(Some(text)) => text
            .parse::<Uuid>()
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
        sea_orm::Value::Bytes(Some(bytes)) => {
            Uuid::from_slice(bytes).map_err(|e| HostError::new("invalid_package", e.to_string()))?
        }
        _ => return Err(HostError::new("invalid_package", "plugin id is invalid")),
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [
                crate::plugin_data::uuid_val(host.pool.dialect(), Uuid::now_v7()),
                crate::plugin_data::uuid_val(host.pool.dialect(), tenant.store_id()),
                installation.clone(),
                status.into(),
                version.into(),
            ],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    if enabled {
        let fields = manifest
            .custom_fields
            .iter()
            .map(|field| ecom_kernel::custom_fields::FieldDecl {
                resource: field.resource.clone(),
                key: field.key.clone(),
                field_type: field.field_type.clone(),
                label: field.label.clone().unwrap_or_else(|| field.key.clone()),
                storefront_visible: field.storefront_visible,
                storefront_writable: field.storefront_writable,
                seller_writable: field.seller_writable,
                searchable: field.searchable,
                sortable: field.sortable,
                readonly: field.readonly,
            })
            .collect::<Vec<_>>();
        ecom_kernel::custom_fields::write_definitions(&tx, plugin, &fields)
            .await
            .map_err(|e| HostError::new("invalid_package", e))?;
    }
    tx.commit()
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let _ = installation_uuid;
    bump_generation(host).await?;
    Ok(())
}
