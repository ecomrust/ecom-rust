use crate::error::HostError;
use crate::manifest::{Manifest, declared_capabilities, host_api_matches};
use crate::package::{Package, bundled_package, digest_hex};
use crate::runtime::{CallState, Runtime, contract_name};
use ecom_db::Pool;
use ecom_kernel::PluginSnapshot;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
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

pub struct HostInner {
    pub pool: Pool,
    pub runtime: Runtime,
    pub generation: AtomicU64,
    pub plugins: Mutex<HashMap<String, CachedPlugin>>,
    pub pending: Mutex<HashMap<String, (Package, Option<InstancePre<CallState>>)>>,
}

impl HostInner {
    pub fn snapshot(&self) -> PluginSnapshot {
        PluginSnapshot::new(self.generation.load(Ordering::SeqCst))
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
            if let Err(err) = record_capabilities(
                tx.conn(),
                backend,
                plugin_id,
                &version_id,
                &package,
                false,
            )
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
        let id = package.manifest.id.clone();
        let activated = persist_install(self, &package, installed_by, None, approve).await?;
        if activated {
            self.pending.lock().expect("pending plugins").remove(&id);
            self.cache_package(&package, Some(pre)).await?;
        } else {
            self.pending
                .lock()
                .expect("pending plugins")
                .insert(id, (package, Some(pre)));
        }
        Ok(())
    }

    pub async fn reload_installed(&self) -> Result<(), HostError> {
        for row in list_active_installs(self).await? {
            if !row.bundled && row.source_kind != "bundled" {
                continue;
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
                let pre = self.runtime.compile(&package.component).await?;
                self.runtime.self_test(&pre).await?;
                let activated =
                    persist_install(self, &package, "system", Some(&row.digest), false).await?;
                if activated {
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
                continue;
            }
            host_api_matches(&package.manifest.host_api)?;
            self.backfill_bundled_grants(&row.key).await?;
            self.cache_package(&package, None).await?;
        }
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
            .any(|provider| contract_name(&provider.contract).is_some());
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
        self.plugins.lock().expect("plugin cache").insert(
            package.manifest.id.clone(),
            CachedPlugin {
                component: package.component.clone(),
                manifest: Arc::new(package.manifest.clone()),
                bundled: package.bundled,
                instance,
                grants,
            },
        );
        Ok(())
    }

    /// Resolves `<plugin id>:<key>`, or a bare key that prefers bundled providers.
    pub fn providers(&self, contract: &str) -> Vec<ecom_kernel::ProviderInfo> {
        let plugins = self.plugins.lock().expect("plugin cache");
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

    pub fn provider(&self, contract: &str, provider: &str) -> Option<(CachedPlugin, String)> {
        let plugins = self.plugins.lock().expect("plugin cache");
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
    let table_prefix = format!(
        "p_{}",
        package
            .manifest
            .id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect::<String>()
    );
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
            if replacing.is_some() {
                let reactivated = tx
                    .conn()
                    .query_one_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Postgres,
                        "UPDATE plugin_versions SET version = $1, host_api = $2, status = 'pending_approval', \
                         storage_key = $3, source_kind = $4, source_ref = $5, manifest = $6::jsonb, \
                         installed_by = $7, approved_by = NULL, approved_at = NULL, activated_at = NULL, \
                         updated_at = now() WHERE plugin_id = $8::uuid AND digest = $9 RETURNING id::text AS id",
                        [
                            package.manifest.version.clone().into(),
                            package.manifest.host_api.clone().into(),
                            storage_key.clone().into(),
                            package.source_kind.to_string().into(),
                            package.source_ref.clone().into(),
                            manifest_json.clone().into(),
                            installed_by.to_string().into(),
                            stored_id.clone().into(),
                            digest.clone().into(),
                        ],
                    ))
                    .await
                    .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
                if let Some(row) = reactivated {
                    let id: String = row
                        .try_get("", "id")
                        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
                    version_id = Uuid::parse_str(&id)
                        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
                    reused = true;
                }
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
            if replacing.is_some() {
                let reactivated = tx
                    .conn()
                    .query_one_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Sqlite,
                        "UPDATE plugin_versions SET version = ?, host_api = ?, status = 'pending_approval', \
                         storage_key = ?, source_kind = ?, source_ref = ?, manifest = ?, \
                         installed_by = ?, approved_by = NULL, approved_at = NULL, \
                         activated_at = NULL, updated_at = datetime('now') \
                         WHERE plugin_id = ? AND digest = ? RETURNING id",
                        [
                            package.manifest.version.clone().into(),
                            package.manifest.host_api.clone().into(),
                            storage_key.clone().into(),
                            package.source_kind.to_string().into(),
                            package.source_ref.clone().into(),
                            manifest_json.clone().into(),
                            installed_by.to_string().into(),
                            stored_id.clone().into(),
                            digest.clone().into(),
                        ],
                    ))
                    .await
                    .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
                if let Some(row) = reactivated {
                    let id: Vec<u8> = row
                        .try_get("", "id")
                        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
                    version_id = Uuid::from_slice(&id)
                        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
                    reused = true;
                }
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
                "SELECT i.key AS plugin_key, v.version AS version, v.digest AS digest, v.source_kind AS source_kind, i.bundled AS bundled \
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
                "SELECT i.key AS plugin_key, v.version AS version, v.digest AS digest, v.source_kind AS source_kind, i.bundled AS bundled \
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
            bundled,
        });
    }
    tx.rollback().await?;
    Ok(installed)
}

pub fn host_from_parts(pool: Pool, runtime: Runtime) -> Arc<HostInner> {
    Arc::new(HostInner {
        pool,
        runtime,
        generation: AtomicU64::new(0),
        plugins: Mutex::new(HashMap::new()),
        pending: Mutex::new(HashMap::new()),
    })
}

async fn record_capabilities(
    conn: &impl ConnectionTrait,
    backend: DatabaseBackend,
    plugin_id: sea_orm::Value,
    version_id: &Uuid,
    package: &Package,
    reused: bool,
) -> Result<(), HostError> {
    if reused {
        let sql = if backend == DatabaseBackend::Postgres {
            "SELECT 1 FROM plugin_capabilities WHERE plugin_version_id = $1::uuid LIMIT 1"
        } else {
            "SELECT 1 FROM plugin_capabilities WHERE plugin_version_id = ? LIMIT 1"
        };
        let existing = conn
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                sql,
                [id_value(backend, version_id)],
            ))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        if existing.is_some() {
            return Ok(());
        }
    }
    let prior = prior_grants(conn, backend, plugin_id).await?;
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
    package: &Package,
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
    activate_version(
        host,
        conn,
        backend,
        plugin_id,
        version_id,
        installed_by,
        change_id,
    )
    .await?;
    let _ = package;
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
        conn.execute_raw(Statement::from_sql_and_values(
            backend,
            "UPDATE plugin_installations SET active_version_id = $1::uuid, updated_at = now() WHERE id = $2::uuid",
            [version_id.to_string().into(), plugin_id.clone()],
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
        conn.execute_raw(Statement::from_sql_and_values(
            backend,
            "UPDATE plugin_installations SET active_version_id = ?, updated_at = datetime('now') WHERE id = ?",
            [version_id.as_bytes().to_vec().into(), plugin_id],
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
        let activated = if has_requested(tx.conn(), backend, &version_id).await? {
            false
        } else {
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
            true
        };
        tx.commit().await?;
        if activated {
            self.cache_pending(plugin).await?;
        }
        Ok(activated)
    }

    pub async fn approve_version(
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
        grant_requested(tx.conn(), backend, &version_id, decided_by).await?;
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
        self.cache_pending(plugin).await?;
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

    async fn cache_pending(&self, plugin: &str) -> Result<(), HostError> {
        let pending = self.pending.lock().expect("pending plugins").remove(plugin);
        if let Some((package, pre)) = pending {
            self.cache_package(&package, pre).await?;
        }
        Ok(())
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
