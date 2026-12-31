use crate::error::HostError;
use crate::manifest::{Manifest, host_api_matches};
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
}

pub struct HostInner {
    pub pool: Pool,
    pub runtime: Runtime,
    pub generation: AtomicU64,
    pub plugins: Mutex<HashMap<String, CachedPlugin>>,
}

impl HostInner {
    pub fn snapshot(&self) -> PluginSnapshot {
        PluginSnapshot::new(self.generation.load(Ordering::SeqCst))
    }

    pub async fn install(&self, package: Package, installed_by: &str) -> Result<(), HostError> {
        host_api_matches(&package.manifest.host_api)?;
        let pre = self.runtime.compile(&package.component).await?;
        self.runtime.self_test(&pre).await?;
        persist_install(self, &package, installed_by, None).await?;
        self.cache_package(&package, Some(pre)).await?;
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
                persist_install(self, &package, "system", Some(&row.digest)).await?;
                self.cache_package(&package, Some(pre)).await?;
                continue;
            }
            host_api_matches(&package.manifest.host_api)?;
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
        self.plugins.lock().expect("plugin cache").insert(
            package.manifest.id.clone(),
            CachedPlugin {
                component: package.component.clone(),
                manifest: Arc::new(package.manifest.clone()),
                bundled: package.bundled,
                instance,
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

/// Retires the active version `replacing` names. False when another node already upgraded it.
async fn retire_active(
    conn: &impl ConnectionTrait,
    backend: DatabaseBackend,
    plugin_id: sea_orm::Value,
    replacing: &str,
    digest: &str,
) -> Result<bool, HostError> {
    let (select, retire) = if backend == DatabaseBackend::Postgres {
        (
            "SELECT digest FROM plugin_versions WHERE plugin_id = $1::uuid AND status = 'active'",
            "UPDATE plugin_versions SET status = 'retired', updated_at = now() WHERE plugin_id = $1::uuid AND status = 'active'",
        )
    } else {
        (
            "SELECT digest FROM plugin_versions WHERE plugin_id = ? AND status = 'active'",
            "UPDATE plugin_versions SET status = 'retired', updated_at = datetime('now') WHERE plugin_id = ? AND status = 'active'",
        )
    };
    let row = conn
        .query_one_raw(Statement::from_sql_and_values(
            backend,
            select,
            [plugin_id.clone()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let active: Option<String> = row
        .map(|row| row.try_get("", "digest"))
        .transpose()
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    match active.as_deref() {
        Some(active) if active == digest => Ok(false),
        Some(active) if active == replacing => {
            conn.execute_raw(Statement::from_sql_and_values(backend, retire, [plugin_id]))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            Ok(true)
        }
        _ => Err(HostError::new(
            "invalid_package",
            "installed plugin changed during upgrade",
        )),
    }
}

async fn persist_install(
    host: &HostInner,
    package: &Package,
    installed_by: &str,
    replacing: Option<&str>,
) -> Result<(), HostError> {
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
                && !retire_active(
                    tx.conn(),
                    DatabaseBackend::Postgres,
                    stored_id.clone().into(),
                    replacing,
                    &digest,
                )
                .await?
            {
                tx.rollback().await?;
                return Ok(());
            }
            if replacing.is_some() {
                let reactivated = tx
                    .conn()
                    .query_one_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Postgres,
                        "UPDATE plugin_versions SET version = $1, host_api = $2, status = 'active', \
                         storage_key = $3, source_kind = $4, source_ref = $5, manifest = $6::jsonb, \
                         installed_by = $7, approved_by = $7, approved_at = now(), activated_at = now(), \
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
                     (id, plugin_id, version, host_api, status, digest, storage_key, size_bytes, source_kind, source_ref, manifest, installed_by, approved_by, approved_at, activated_at, created_at, updated_at) \
                     VALUES ($1::uuid, $2::uuid, $3, $4, 'active', $5, $6, $7, $8, $9, $10::jsonb, $11, $11, now(), now(), now(), now())",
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
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "UPDATE plugin_installations SET active_version_id = $1::uuid, updated_at = now() WHERE id = $2::uuid",
                    [version_id.to_string().into(), stored_id.clone().into()],
                ))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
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
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "INSERT INTO plugin_registry_changes (id, generation, kind, plugin_id, created_at, updated_at) \
                     VALUES ($1::uuid, $2, 'plugin', $3::uuid, now(), now())",
                    [
                        change_id.to_string().into(),
                        generation.into(),
                        stored_id.into(),
                    ],
                ))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            host.generation.store(generation as u64, Ordering::SeqCst);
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
                && !retire_active(
                    tx.conn(),
                    DatabaseBackend::Sqlite,
                    stored_id.clone().into(),
                    replacing,
                    &digest,
                )
                .await?
            {
                tx.rollback().await?;
                return Ok(());
            }
            if replacing.is_some() {
                let reactivated = tx
                    .conn()
                    .query_one_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Sqlite,
                        "UPDATE plugin_versions SET version = ?, host_api = ?, status = 'active', \
                         storage_key = ?, source_kind = ?, source_ref = ?, manifest = ?, \
                         installed_by = ?, approved_by = ?, approved_at = datetime('now'), \
                         activated_at = datetime('now'), updated_at = datetime('now') \
                         WHERE plugin_id = ? AND digest = ? RETURNING id",
                        [
                            package.manifest.version.clone().into(),
                            package.manifest.host_api.clone().into(),
                            storage_key.clone().into(),
                            package.source_kind.to_string().into(),
                            package.source_ref.clone().into(),
                            manifest_json.clone().into(),
                            installed_by.to_string().into(),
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
                     (id, plugin_id, version, host_api, status, digest, storage_key, size_bytes, source_kind, source_ref, manifest, installed_by, approved_by, approved_at, activated_at, created_at, updated_at) \
                     VALUES (?, ?, ?, ?, 'active', ?, ?, ?, ?, ?, ?, ?, ?, datetime('now'), datetime('now'), datetime('now'), datetime('now'))",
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
                        installed_by.to_string().into(),
                    ],
                ))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            }
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Sqlite,
                    "UPDATE plugin_installations SET active_version_id = ?, updated_at = datetime('now') WHERE id = ?",
                    [version_id.as_bytes().to_vec().into(), stored_id.into()],
                ))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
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
    Ok(())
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
    })
}
