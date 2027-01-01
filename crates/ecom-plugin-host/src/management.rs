//! Admin plugin management reads and store configuration.

use crate::error::HostError;
use crate::lifecycle::HostInner;
use crate::manifest::{Manifest, parse_manifest};
use crate::package::{Package, archive_file};
use ecom_kernel::TenantContext;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use serde_json::{Value, json};
use std::fs;
use uuid::Uuid;

impl HostInner {
    pub async fn list_store_plugins(&self, tenant: &TenantContext) -> Result<Value, HostError> {
        let backend = backend(self);
        let tx = self.pool.begin_global().await?;
        let sql = "SELECT i.key AS plugin FROM plugin_installations i \
             WHERE i.status = 'installed' ORDER BY i.key";
        let rows = tx
            .conn()
            .query_all_raw(Statement::from_string(backend, sql))
            .await
            .map_err(db_err)?;
        tx.rollback().await?;
        let mut data = Vec::new();
        for row in rows {
            let plugin: String = row.try_get("", "plugin").map_err(db_err)?;
            data.push(self.plugin_view(tenant, &plugin, false).await?);
        }
        Ok(json!({ "data": data }))
    }

    pub async fn store_plugin_detail(
        &self,
        tenant: &TenantContext,
        plugin: &str,
    ) -> Result<Value, HostError> {
        self.plugin_view(tenant, plugin, true).await
    }

    pub async fn decide_capabilities(
        &self,
        plugin: &str,
        decisions: &[(String, String, String)],
        decided_by: &str,
    ) -> Result<(), HostError> {
        let version = self.approval_version(plugin).await?;
        self.decide_capabilities_atomic(plugin, &version, decisions, decided_by)
            .await
    }

    pub async fn configure_store_plugin(
        &self,
        tenant: &TenantContext,
        plugin: &str,
        config: &Value,
        revision: Option<i64>,
    ) -> Result<(), HostError> {
        let current = self.store_row(tenant, plugin).await?;
        if let (Some(expected), Some((_, _, current_revision, _))) = (revision, current.as_ref())
            && expected != *current_revision
        {
            return Err(HostError::new("conflict", "plugin settings changed"));
        }
        let manifest = self.active_manifest(plugin).await?;
        let mut config = config.clone();
        if let (Some(decl), Some(object)) = (manifest.config.as_ref(), config.as_object_mut()) {
            for key in decl.secrets.iter().chain(decl.internal.iter()) {
                object.remove(key);
            }
        }
        let backend = match self.pool.dialect() {
            ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
            ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
        };
        let installation = self.installation_uuid(plugin).await?;
        let db = ecom_kernel::Db::new(self.pool.clone());
        let tx = db.begin(tenant).await.map_err(db_err)?;
        let sql = match self.pool.dialect() {
            ecom_db::Dialect::Postgres => {
                "UPDATE store_plugins SET config = $1::jsonb, revision = revision + 1, updated_at = now() \
                 WHERE store_id = $2::uuid AND plugin_id = $3::uuid"
            }
            ecom_db::Dialect::Sqlite => {
                "UPDATE store_plugins SET config = ?, revision = revision + 1, updated_at = datetime('now') \
                 WHERE store_id = ? AND plugin_id = ?"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend,
                sql,
                [
                    config.to_string().into(),
                    crate::plugin_data::uuid_val(self.pool.dialect(), tenant.store_id()),
                    crate::plugin_data::uuid_val(self.pool.dialect(), installation),
                ],
            ))
            .await
            .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        Ok(())
    }

    pub async fn plugin_ui(
        &self,
        tenant: &TenantContext,
        permissions: &[String],
        sandbox_origin: Option<&str>,
        locale: &str,
    ) -> Result<Value, HostError> {
        let generation = self.generation.load(std::sync::atomic::Ordering::SeqCst);
        let listed = self.list_store_plugins(tenant).await?;
        let mut plugins = Vec::new();
        for item in listed["data"].as_array().cloned().unwrap_or_default() {
            let plugin = item["plugin"].as_str().unwrap_or_default();
            if item["status"] != "enabled" {
                continue;
            }
            let manifest = self.active_manifest(plugin).await?;
            let Some(ui) = manifest.ui.as_ref() else {
                continue;
            };
            let strings = self.locale_strings(plugin, locale).await?;
            let contributions = self
                .plugin_file(plugin, ui.contributions.as_deref().unwrap_or(""))
                .await
                .ok()
                .flatten()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .unwrap_or(json!({}));
            let mut contributions = filter_contributions(contributions, permissions);
            resolve_labels(&mut contributions, &strings);
            let mut screens = Vec::new();
            if let Some(origin) = sandbox_origin
                && let Some(digest) = item["digest"].as_str().filter(|digest| !digest.is_empty())
            {
                let label = plugin_label(plugin);
                let screen_origin = origin
                    .split_once("://")
                    .map(|(scheme, host)| format!("{scheme}://{label}.{host}"))
                    .unwrap_or_else(|| origin.to_string());
                for screen in &ui.screens {
                    if can(permissions, &screen.permission) {
                        screens.push(json!({
                            "id": screen.id,
                            "url": format!("{screen_origin}/{digest}/{}/index.html", screen.id),
                            "permission": screen.permission,
                        }));
                    }
                }
            }
            let used = used_routes(&contributions);
            let mut routes = serde_json::Map::new();
            for route in &manifest.routes {
                if route.surface != ui.portal {
                    continue;
                }
                let allowed = route
                    .permission
                    .as_deref()
                    .is_none_or(|permission| can(permissions, permission));
                if !allowed {
                    continue;
                }
                if screens.is_empty() && !used.contains(&route.id) {
                    continue;
                }
                routes.insert(
                    route.id.clone(),
                    json!({
                        "method": route.method,
                        "path": route.path,
                        "permission": route.permission,
                    }),
                );
            }
            let grants = self.active_grants(plugin).await?;
            let data_scopes = grants
                .iter()
                .filter(|(kind, _)| kind == "data")
                .filter_map(|(_, value)| value.split_once(':').map(|(_, scope)| scope.to_string()))
                .collect::<Vec<_>>();
            plugins.push(json!({
                "plugin": plugin,
                "version": item["version"],
                "name": item["name"],
                "status": item["status"],
                "contributions": contributions,
                "routes": routes,
                "screens": screens,
                "strings": strings,
                "data_scopes": data_scopes,
            }));
        }
        Ok(json!({ "generation": generation, "plugins": plugins }))
    }

    async fn locale_strings(
        &self,
        plugin: &str,
        locale: &str,
    ) -> Result<serde_json::Map<String, Value>, HostError> {
        let mut strings = self.read_locale(plugin, "en").await?;
        if locale != "en" {
            for (key, value) in self.read_locale(plugin, locale).await? {
                strings.insert(key, value);
            }
        }
        Ok(strings)
    }

    async fn read_locale(
        &self,
        plugin: &str,
        locale: &str,
    ) -> Result<serde_json::Map<String, Value>, HostError> {
        if locale.is_empty()
            || locale.contains("..")
            || !locale
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Ok(serde_json::Map::new());
        }
        let Some(bytes) = self
            .plugin_file(plugin, &format!("locales/{locale}.json"))
            .await?
        else {
            return Ok(serde_json::Map::new());
        };
        Ok(serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default())
    }

    pub async fn plugin_ui_data(
        &self,
        tenant: &TenantContext,
        plugin: &str,
        permissions: &[String],
        call: &Value,
    ) -> Result<Value, HostError> {
        let enabled = self
            .store_row(tenant, plugin)
            .await?
            .is_some_and(|(status, _, _, _)| status == "enabled");
        if !enabled {
            return Err(HostError::new(
                "plugin_unavailable",
                "plugin is not enabled",
            ));
        }
        let op = call.get("op").and_then(Value::as_str).unwrap_or("get");
        let resource = call
            .get("resource")
            .and_then(Value::as_str)
            .ok_or_else(|| HostError::new("invalid_package", "resource is required"))?;
        let write = matches!(op, "create" | "update" | "delete");
        let read_grant = format!("read:{resource}");
        let write_grant = format!("write:{resource}");
        let grants = self.active_grants(plugin).await?;
        let granted = grants.iter().any(|(kind, value)| {
            kind == "data" && (value == &write_grant || (!write && value == &read_grant))
        });
        if !granted {
            return Err(HostError::new(
                "capability_denied",
                "plugin data grant is missing",
            ));
        }
        let permission = format!("{}{resource}", if write { "write_" } else { "read_" });
        if !can(permissions, &permission) {
            return Err(HostError::new(
                "access_denied",
                "caller permission is missing",
            ));
        }
        Ok(call.clone())
    }

    pub async fn plugin_file(
        &self,
        plugin: &str,
        path: &str,
    ) -> Result<Option<Vec<u8>>, HostError> {
        if path.is_empty() || path.contains("..") {
            return Ok(None);
        }
        let version = self.active_version(plugin).await?;
        let dir = self
            .cache_root()
            .join("plugins")
            .join(plugin)
            .join(&version);
        let archive = dir.join("package.ecompkg");
        if archive.is_file() {
            let bytes = fs::read(&archive).map_err(io_err)?;
            return archive_file(&bytes, path);
        }
        let unpacked = dir.join(path);
        if unpacked.is_file() {
            return Ok(Some(fs::read(unpacked).map_err(io_err)?));
        }
        if let Some(source) = self.active_source_dir(plugin).await? {
            let file = source.join(path);
            if file.is_file() {
                return Ok(Some(fs::read(file).map_err(io_err)?));
            }
        }
        Ok(None)
    }

    async fn active_source_dir(
        &self,
        plugin: &str,
    ) -> Result<Option<std::path::PathBuf>, HostError> {
        let backend = backend(self);
        let tx = self.pool.begin_global().await?;
        let sql = if backend == DatabaseBackend::Postgres {
            "SELECT v.source_kind AS source_kind, v.source_ref AS source_ref \
             FROM plugin_versions v JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = $1 AND v.status = 'active'"
        } else {
            "SELECT v.source_kind AS source_kind, v.source_ref AS source_ref \
             FROM plugin_versions v JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = ? AND v.status = 'active'"
        };
        let row = tx
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                sql,
                [plugin.into()],
            ))
            .await
            .map_err(db_err)?;
        tx.rollback().await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let kind: String = row.try_get("", "source_kind").unwrap_or_default();
        let source: String = row.try_get("", "source_ref").unwrap_or_default();
        if kind == "file" {
            let dir = std::path::PathBuf::from(source);
            if dir.is_dir() {
                return Ok(Some(dir));
            }
        }
        Ok(None)
    }

    async fn plugin_view(
        &self,
        tenant: &TenantContext,
        plugin: &str,
        detail: bool,
    ) -> Result<Value, HostError> {
        let versions = self.version_summary(plugin).await?;
        let manifest = self
            .manifest_for(
                plugin,
                &versions.approval.as_ref().unwrap_or(&versions.active).0,
            )
            .await?;
        let store = self.store_row(tenant, plugin).await?;
        let status = store
            .as_ref()
            .map(|row| row.0.clone())
            .unwrap_or_else(|| "disabled".into());
        let version = versions
            .approval
            .as_ref()
            .map(|row| row.0.clone())
            .unwrap_or_else(|| versions.active.0.clone());
        let capabilities = self.capability_rows(plugin, &version).await?;
        let mut body = json!({
            "plugin": plugin,
            "name": manifest.name,
            "version": versions.active.0,
            "version_status": versions.approval.as_ref().map(|row| row.1.clone()).unwrap_or(versions.active.1.clone()),
            "status": status,
            "digest": versions.active.2,
            "active_version": versions.active.0,
            "standby_version": versions.standby,
            "capabilities": capabilities.iter().map(|(kind, value, status)| json!({
                "kind": kind, "value": value, "status": status
            })).collect::<Vec<_>>(),
        });
        if detail {
            let mut config = store.as_ref().map(|row| row.3.clone()).unwrap_or(json!({}));
            let declared = manifest.config.clone().unwrap_or_default();
            let stored = self.secret_keys(tenant, plugin).await?;
            if let Some(object) = config.as_object_mut() {
                for key in &declared.secrets {
                    object.remove(key);
                }
                for key in &stored {
                    object.insert(key.clone(), json!("********"));
                }
            }
            let schema = match declared.schema.as_deref() {
                Some(path) => self
                    .plugin_file(plugin, path)
                    .await?
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                    .unwrap_or(Value::Null),
                None => Value::Null,
            };
            body["config"] = config;
            body["revision"] = json!(store.as_ref().map(|row| row.2).unwrap_or(0));
            body["secret_keys"] = json!(declared.secrets);
            body["config_schema"] = schema;
            body["internal_keys"] = json!(declared.internal);
        }
        Ok(body)
    }

    async fn version_summary(&self, plugin: &str) -> Result<VersionSummary, HostError> {
        let backend = backend(self);
        let tx = self.pool.begin_global().await?;
        let sql = if backend == DatabaseBackend::Postgres {
            "SELECT v.version AS version, v.status AS status, v.digest AS digest \
             FROM plugin_versions v JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = $1 AND i.status = 'installed'"
        } else {
            "SELECT v.version AS version, v.status AS status, v.digest AS digest \
             FROM plugin_versions v JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = ? AND i.status = 'installed'"
        };
        let rows = tx
            .conn()
            .query_all_raw(Statement::from_sql_and_values(
                backend,
                sql,
                [plugin.into()],
            ))
            .await
            .map_err(db_err)?;
        tx.rollback().await?;
        if rows.is_empty() {
            return Err(HostError::new(
                "plugin_not_installed",
                "plugin is not installed",
            ));
        }
        let mut active = None;
        let mut approval = None;
        let mut standby = None;
        for row in rows {
            let version: String = row.try_get("", "version").map_err(db_err)?;
            let status: String = row.try_get("", "status").map_err(db_err)?;
            let digest: String = row.try_get("", "digest").map_err(db_err)?;
            match status.as_str() {
                "active" => active = Some((version, status, digest)),
                "pending_approval" => approval = Some((version, status, digest)),
                "standby" => standby = Some(version),
                _ => {}
            }
        }
        let active = if let Some(active) = active {
            active
        } else if let Some(pending) = approval.clone() {
            pending
        } else {
            return Err(HostError::new(
                "plugin_not_active",
                "plugin version is not active",
            ));
        };
        Ok(VersionSummary {
            active,
            approval,
            standby,
        })
    }

    pub(crate) async fn capability_rows(
        &self,
        plugin: &str,
        version: &str,
    ) -> Result<Vec<(String, String, String)>, HostError> {
        let backend = backend(self);
        let tx = self.pool.begin_global().await?;
        let sql = if backend == DatabaseBackend::Postgres {
            "SELECT c.kind AS kind, c.value AS value, c.status AS status \
             FROM plugin_capabilities c \
             JOIN plugin_versions v ON v.id = c.plugin_version_id \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = $1 AND v.version = $2 ORDER BY c.kind, c.value"
        } else {
            "SELECT c.kind AS kind, c.value AS value, c.status AS status \
             FROM plugin_capabilities c \
             JOIN plugin_versions v ON v.id = c.plugin_version_id \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = ? AND v.version = ? ORDER BY c.kind, c.value"
        };
        let rows = tx
            .conn()
            .query_all_raw(Statement::from_sql_and_values(
                backend,
                sql,
                [plugin.into(), version.into()],
            ))
            .await
            .map_err(db_err)?;
        tx.rollback().await?;
        let mut out = Vec::new();
        for row in rows {
            out.push((
                row.try_get("", "kind").map_err(db_err)?,
                row.try_get("", "value").map_err(db_err)?,
                row.try_get("", "status").map_err(db_err)?,
            ));
        }
        Ok(out)
    }

    async fn approval_version(&self, plugin: &str) -> Result<String, HostError> {
        let summary = self.version_summary(plugin).await?;
        Ok(summary
            .approval
            .map(|row| row.0)
            .unwrap_or(summary.active.0))
    }

    async fn active_version(&self, plugin: &str) -> Result<String, HostError> {
        Ok(self.version_summary(plugin).await?.active.0)
    }

    pub(crate) async fn screen_digest_matches(
        &self,
        plugin: &str,
        digest: &str,
    ) -> Result<bool, HostError> {
        let backend = backend(self);
        let tx = self.pool.begin_global().await?;
        let sql = if backend == DatabaseBackend::Postgres {
            "SELECT v.digest AS digest FROM plugin_versions v \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = $1 AND v.status IN ('active', 'standby')"
        } else {
            "SELECT v.digest AS digest FROM plugin_versions v \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = ? AND v.status IN ('active', 'standby')"
        };
        let rows = tx
            .conn()
            .query_all_raw(Statement::from_sql_and_values(
                backend,
                sql,
                [plugin.into()],
            ))
            .await
            .map_err(db_err)?;
        tx.rollback().await?;
        for row in rows {
            let stored: String = row.try_get("", "digest").map_err(db_err)?;
            if stored == digest {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) async fn active_manifest(&self, plugin: &str) -> Result<Manifest, HostError> {
        let version = self.active_version(plugin).await?;
        self.manifest_for(plugin, &version).await
    }

    async fn manifest_for(&self, plugin: &str, version: &str) -> Result<Manifest, HostError> {
        let backend = backend(self);
        let tx = self.pool.begin_global().await?;
        let sql = if backend == DatabaseBackend::Postgres {
            "SELECT v.manifest AS manifest FROM plugin_versions v \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = $1 AND v.version = $2"
        } else {
            "SELECT v.manifest AS manifest FROM plugin_versions v \
             JOIN plugin_installations i ON i.id = v.plugin_id \
             WHERE i.key = ? AND v.version = ?"
        };
        let row = tx
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                sql,
                [plugin.into(), version.into()],
            ))
            .await
            .map_err(db_err)?
            .ok_or_else(|| HostError::new("plugin_not_installed", "plugin is not installed"))?;
        tx.rollback().await?;
        let manifest = if backend == DatabaseBackend::Postgres {
            let value: Value = row.try_get("", "manifest").map_err(db_err)?;
            serde_json::from_value(value)
                .map_err(|e| HostError::new("invalid_manifest", e.to_string()))?
        } else {
            let text: String = row.try_get("", "manifest").map_err(db_err)?;
            if text.trim_start().starts_with('{') {
                serde_json::from_str(&text)
                    .map_err(|e| HostError::new("invalid_manifest", e.to_string()))?
            } else {
                parse_manifest(&text)?
            }
        };
        Ok(manifest)
    }

    async fn store_row(
        &self,
        tenant: &TenantContext,
        plugin: &str,
    ) -> Result<Option<(String, String, i64, Value)>, HostError> {
        let installation = match self.installation_uuid(plugin).await {
            Ok(id) => id,
            Err(_) => return Ok(None),
        };
        let db = ecom_kernel::Db::new(self.pool.clone());
        let tx = db.begin_read(tenant).await.map_err(db_err)?;
        let backend = backend(self);
        let sql = match self.pool.dialect() {
            ecom_db::Dialect::Postgres => {
                "SELECT status, config_version, revision, config FROM store_plugins \
                 WHERE store_id = $1::uuid AND plugin_id = $2::uuid"
            }
            ecom_db::Dialect::Sqlite => {
                "SELECT status, config_version, revision, config FROM store_plugins \
                 WHERE store_id = ? AND plugin_id = ?"
            }
        };
        let row = tx
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                sql,
                [
                    crate::plugin_data::uuid_val(self.pool.dialect(), tenant.store_id()),
                    crate::plugin_data::uuid_val(self.pool.dialect(), installation),
                ],
            ))
            .await
            .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let status: String = row.try_get("", "status").map_err(db_err)?;
        let version: String = row.try_get("", "config_version").map_err(db_err)?;
        let revision: i64 = row.try_get("", "revision").unwrap_or(1);
        let config = if backend == DatabaseBackend::Postgres {
            row.try_get("", "config").unwrap_or(json!({}))
        } else {
            let text: String = row.try_get("", "config").unwrap_or_else(|_| "{}".into());
            serde_json::from_str(&text).unwrap_or(json!({}))
        };
        Ok(Some((status, version, revision, config)))
    }

    async fn secret_keys(
        &self,
        tenant: &TenantContext,
        plugin: &str,
    ) -> Result<Vec<String>, HostError> {
        let Some(store_plugin) = self.store_plugin_id(tenant, plugin).await? else {
            return Ok(Vec::new());
        };
        let db = ecom_kernel::Db::new(self.pool.clone());
        let tx = db.begin_read(tenant).await.map_err(db_err)?;
        let backend = backend(self);
        let sql = match self.pool.dialect() {
            ecom_db::Dialect::Postgres => {
                "SELECT key FROM store_plugin_secrets WHERE store_id = $1::uuid AND store_plugin_id = $2::uuid AND binding_ref = '' ORDER BY key"
            }
            ecom_db::Dialect::Sqlite => {
                "SELECT key FROM store_plugin_secrets WHERE store_id = ? AND store_plugin_id = ? AND binding_ref = '' ORDER BY key"
            }
        };
        let rows = tx
            .conn()
            .query_all_raw(Statement::from_sql_and_values(
                backend,
                sql,
                [
                    crate::plugin_data::uuid_val(self.pool.dialect(), tenant.store_id()),
                    crate::plugin_data::uuid_val(self.pool.dialect(), store_plugin),
                ],
            ))
            .await
            .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        let mut keys = Vec::new();
        for row in rows {
            keys.push(row.try_get("", "key").map_err(db_err)?);
        }
        Ok(keys)
    }

    async fn store_plugin_id(
        &self,
        tenant: &TenantContext,
        plugin: &str,
    ) -> Result<Option<Uuid>, HostError> {
        let installation = match self.installation_uuid(plugin).await {
            Ok(id) => id,
            Err(_) => return Ok(None),
        };
        let db = ecom_kernel::Db::new(self.pool.clone());
        let tx = db.begin_read(tenant).await.map_err(db_err)?;
        let backend = backend(self);
        let sql = match self.pool.dialect() {
            ecom_db::Dialect::Postgres => {
                "SELECT id::text AS id FROM store_plugins WHERE store_id = $1::uuid AND plugin_id = $2::uuid"
            }
            ecom_db::Dialect::Sqlite => {
                "SELECT id FROM store_plugins WHERE store_id = ? AND plugin_id = ?"
            }
        };
        let row = tx
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                sql,
                [
                    crate::plugin_data::uuid_val(self.pool.dialect(), tenant.store_id()),
                    crate::plugin_data::uuid_val(self.pool.dialect(), installation),
                ],
            ))
            .await
            .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        let Some(row) = row else {
            return Ok(None);
        };
        if backend == DatabaseBackend::Postgres {
            let id: String = row.try_get("", "id").map_err(db_err)?;
            Ok(Some(Uuid::parse_str(&id).map_err(db_err)?))
        } else {
            let bytes: Vec<u8> = row.try_get("", "id").map_err(db_err)?;
            Ok(Some(Uuid::from_slice(&bytes).map_err(db_err)?))
        }
    }

    async fn installation_uuid(&self, plugin: &str) -> Result<Uuid, HostError> {
        let backend = backend(self);
        let tx = self.pool.begin_global().await?;
        let sql = if backend == DatabaseBackend::Postgres {
            "SELECT id::text AS id FROM plugin_installations WHERE key = $1 AND status = 'installed'"
        } else {
            "SELECT id FROM plugin_installations WHERE key = ? AND status = 'installed'"
        };
        let row = tx
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                sql,
                [plugin.into()],
            ))
            .await
            .map_err(db_err)?
            .ok_or_else(|| HostError::new("plugin_not_installed", "plugin is not installed"))?;
        tx.rollback().await?;
        if backend == DatabaseBackend::Postgres {
            let id: String = row.try_get("", "id").map_err(db_err)?;
            Uuid::parse_str(&id).map_err(|e| HostError::new("invalid_package", e.to_string()))
        } else {
            let id: Vec<u8> = row.try_get("", "id").map_err(db_err)?;
            Uuid::from_slice(&id).map_err(|e| HostError::new("invalid_package", e.to_string()))
        }
    }

    async fn active_grants(&self, plugin: &str) -> Result<Vec<(String, String)>, HostError> {
        let version = self.active_version(plugin).await?;
        Ok(self
            .capability_rows(plugin, &version)
            .await?
            .into_iter()
            .filter(|row| row.2 == "granted")
            .map(|row| (row.0, row.1))
            .collect())
    }
}

struct VersionSummary {
    active: (String, String, String),
    approval: Option<(String, String, String)>,
    standby: Option<String>,
}

pub fn plugin_label(plugin: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(plugin.as_bytes());
    base32(&digest)[..20].to_string()
}

fn base32(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut bits = 0u32;
    let mut nbits = 0;
    let mut out = String::new();
    for byte in bytes {
        bits = (bits << 8) | u32::from(*byte);
        nbits += 8;
        while nbits >= 5 {
            nbits -= 5;
            out.push(ALPHABET[((bits >> nbits) & 31) as usize] as char);
        }
    }
    if nbits > 0 {
        out.push(ALPHABET[((bits << (5 - nbits)) & 31) as usize] as char);
    }
    out
}

fn used_routes(value: &Value) -> std::collections::BTreeSet<String> {
    let mut used = std::collections::BTreeSet::new();
    let Some(map) = value.as_object() else {
        return used;
    };
    for rows in map.values() {
        if let Some(list) = rows.as_array() {
            for row in list {
                if let Some(route) = row.get("route").and_then(Value::as_str) {
                    used.insert(route.to_string());
                }
            }
        }
    }
    used
}

fn resolve_labels(value: &mut Value, strings: &serde_json::Map<String, Value>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                if key == "label" {
                    if let Some(text) = child.as_str().and_then(|label| label.strip_prefix('@')) {
                        if let Some(resolved) = strings.get(text).and_then(Value::as_str) {
                            *child = Value::String(resolved.to_string());
                        }
                    }
                } else {
                    resolve_labels(child, strings);
                }
            }
        }
        Value::Array(rows) => {
            for row in rows {
                resolve_labels(row, strings);
            }
        }
        _ => {}
    }
}

fn filter_contributions(mut value: Value, permissions: &[String]) -> Value {
    let Some(map) = value.as_object_mut() else {
        return value;
    };
    for rows in map.values_mut() {
        if let Some(list) = rows.as_array_mut() {
            list.retain(|row| {
                row.get("permission")
                    .and_then(Value::as_str)
                    .is_none_or(|permission| can(permissions, permission))
            });
        }
    }
    value
}

fn can(permissions: &[String], key: &str) -> bool {
    permissions.iter().any(|held| held == key)
        || key.strip_prefix("read_").is_some_and(|rest| {
            permissions
                .iter()
                .any(|held| held == &format!("write_{rest}"))
        })
}

fn backend(host: &HostInner) -> DatabaseBackend {
    match host.pool.dialect() {
        ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
    }
}

fn db_err(err: impl ToString) -> HostError {
    HostError::new("invalid_package", err.to_string())
}

fn io_err(err: std::io::Error) -> HostError {
    HostError::new("invalid_package", err.to_string())
}

#[allow(dead_code)]
fn _package_marker(_: &Package) {}
