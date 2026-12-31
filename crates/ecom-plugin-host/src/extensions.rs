//! Host callers for hook, route, job, calculator, and checkout-requirement exports.

use crate::error::HostError;
use crate::lifecycle::{CachedPlugin, HostInner, snapshot_plugins};
use ecom_kernel::{PluginInvokeError, PluginSnapshot, TenantContext};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

tokio::task_local! {
    static ROUTE_TX: Arc<tokio::sync::Mutex<Option<ecom_kernel::Tx>>>;
}

/// Enqueues on the route transaction when a route call is running.
pub(crate) async fn route_enqueue(payload: &Value) -> Option<Result<Uuid, HostError>> {
    let slot = ROUTE_TX.try_with(Clone::clone).ok()?;
    let mut guard = slot.lock().await;
    let tx = guard.as_mut()?;
    Some(enqueue_and_stamp(tx, payload).await)
}

async fn enqueue_and_stamp(tx: &mut ecom_kernel::Tx, payload: &Value) -> Result<Uuid, HostError> {
    let id = tx
        .enqueue("plugins.run_job", &payload.to_string())
        .await
        .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
    let mut stamped = payload.clone();
    stamped["id"] = json!(id.to_string());
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "UPDATE outbox_events SET payload = $1::jsonb WHERE id = $2::uuid AND store_id = $3::uuid"
        }
        ecom_db::Dialect::Sqlite => "UPDATE outbox_events SET payload = ? WHERE id = ? AND store_id = ?",
    };
    let values = match tx.dialect() {
        ecom_db::Dialect::Postgres => vec![
            stamped.to_string().into(),
            id.to_string().into(),
            tx.store_id().to_string().into(),
        ],
        ecom_db::Dialect::Sqlite => vec![
            stamped.to_string().into(),
            id.as_bytes().to_vec().into(),
            tx.store_id().as_bytes().to_vec().into(),
        ],
    };
    let backend = match tx.dialect() {
        ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(backend, sql, values))
        .await
        .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
    Ok(id)
}

fn invoke_err(err: HostError) -> PluginInvokeError {
    PluginInvokeError {
        code: err.code,
        message: err.message,
    }
}

fn pinned(host: &HostInner) -> PluginSnapshot {
    ecom_kernel::current_plugin_snapshot().unwrap_or_else(|| host.snapshot())
}

fn plugin_of(host: &HostInner, id: &str) -> Option<CachedPlugin> {
    snapshot_plugins(host, &pinned(host)).get(id).cloned()
}

async fn store_enabled(
    host: &HostInner,
    tenant: &TenantContext,
    plugin: &str,
) -> Result<bool, HostError> {
    // Cart reads already hold a tenant transaction. A second SQLite checkout waits on that
    // connection, so SQLite reads store_plugins on the pool. PostgreSQL still needs a tenant
    // transaction because FORCE RLS hides the row otherwise.
    let row = if host.pool.dialect() == ecom_db::Dialect::Sqlite {
        host.pool
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
                "SELECT sp.status FROM store_plugins sp \
                 JOIN plugin_installations i ON i.id = sp.plugin_id \
                 WHERE sp.store_id = ? AND i.key = ?",
                [tenant.store_id().as_bytes().to_vec().into(), plugin.into()],
            ))
            .await
            .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?
    } else {
        let db = ecom_kernel::Db::new(host.pool.clone());
        let tx = db
            .begin_read(tenant)
            .await
            .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
        let row = tx
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "SELECT sp.status FROM store_plugins sp \
                 JOIN plugin_installations i ON i.id = sp.plugin_id \
                 WHERE sp.store_id = $1::uuid AND i.key = $2",
                [tenant.store_id().to_string().into(), plugin.into()],
            ))
            .await
            .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
        tx.commit()
            .await
            .map_err(|e| HostError::new("plugin_unavailable", e.to_string()))?;
        row
    };
    Ok(row
        .and_then(|row| row.try_get::<String>("", "status").ok())
        .is_some_and(|status| status == "enabled"))
}

async fn call_plugin(
    host: &HostInner,
    tenant: &TenantContext,
    plugin: &CachedPlugin,
    interface: &str,
    function: &str,
    args: &[Value],
) -> Result<Value, HostError> {
    call_plugin_binding(host, tenant, plugin, interface, function, args, "default").await
}

async fn call_plugin_binding(
    host: &HostInner,
    tenant: &TenantContext,
    plugin: &CachedPlugin,
    interface: &str,
    function: &str,
    args: &[Value],
    binding_key: &str,
) -> Result<Value, HostError> {
    let pre = plugin
        .instance
        .clone()
        .ok_or_else(|| HostError::new("plugin_unavailable", "plugin is not loaded"))?;
    host.runtime
        .call_guest(
            &pre,
            plugin.manifest.clone(),
            plugin.grants.clone(),
            tenant,
            interface,
            function,
            args,
            host.pool.clone(),
            binding_key,
        )
        .await
}

fn hook_kind(point: &str) -> &'static str {
    if point.ends_with(".observe") {
        "observe"
    } else if point.ends_with(".context") {
        "context"
    } else {
        "validate"
    }
}

pub(crate) async fn dispatch_hook(
    host: &HostInner,
    tenant: &TenantContext,
    point: &str,
    payload: Value,
) -> Result<Value, PluginInvokeError> {
    let key = point.strip_prefix("hook:").unwrap_or(point);
    let mut hooks: Vec<(i32, String, CachedPlugin)> = snapshot_plugins(host, &pinned(host))
        .into_iter()
        .filter(|(_, plugin)| {
            plugin
                .manifest
                .extensions
                .iter()
                .any(|ext| ext.point == point || ext.point == format!("hook:{key}"))
        })
        .map(|(id, plugin)| {
            let priority = plugin
                .manifest
                .extensions
                .iter()
                .find(|ext| ext.point == point || ext.point == format!("hook:{key}"))
                .map(|ext| ext.priority)
                .unwrap_or(100);
            (priority, id, plugin)
        })
        .collect();
    hooks.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut order = Vec::new();
    let mut context = json!({});
    for (_, id, plugin) in hooks {
        if !store_enabled(host, tenant, &id)
            .await
            .map_err(invoke_err)?
        {
            continue;
        }
        let input = json!({
            "key": key,
            "kind": hook_kind(point),
            "payload": payload.to_string(),
            "context": context.to_string(),
        });
        let output = call_plugin(host, tenant, &plugin, "hook", "run", &[input])
            .await
            .map_err(invoke_err)?;
        order.push(id.clone());
        if let Some(reject) = output.get("reject") {
            return Ok(json!({ "order": order, "reject": reject }));
        }
        if let Some(contribute) = output.get("contribute") {
            if let Some(map) = context.as_object_mut() {
                map.insert(id, contribute.clone());
            }
        }
    }
    Ok(json!({ "order": order, "context": context }))
}

pub(crate) fn match_route<'a>(
    plugin: &'a CachedPlugin,
    surface: &str,
    method: &str,
    rest: &str,
) -> Option<&'a crate::manifest::RouteDecl> {
    let path = if rest.starts_with('/') {
        rest.to_string()
    } else {
        format!("/{rest}")
    };
    plugin.manifest.routes.iter().find(|route| {
        route.surface == surface
            && route.method.eq_ignore_ascii_case(method)
            && route.path == path
    })
}

pub(crate) async fn handle_route(
    host: &HostInner,
    tenant: &TenantContext,
    plugin_id: &str,
    surface: &str,
    method: &str,
    rest: &str,
    body: Option<Value>,
) -> Result<Value, PluginInvokeError> {
    let plugin = plugin_of(host, plugin_id).ok_or_else(|| PluginInvokeError {
        code: "record_not_found",
        message: "plugin was not found".into(),
    })?;
    if !store_enabled(host, tenant, plugin_id)
        .await
        .map_err(invoke_err)?
    {
        return Err(PluginInvokeError {
            code: "record_not_found",
            message: "plugin was not found".into(),
        });
    }
    let route = match_route(&plugin, surface, method, rest).ok_or_else(|| PluginInvokeError {
        code: "route_not_found",
        message: "plugin route was not found".into(),
    })?;
    let request = json!({
        "route_id": route.id,
        "method": method,
        "path_params": [],
        "query": [],
        "headers": [],
        "body": body.map(|value| value.to_string()),
    });
    let db = ecom_kernel::Db::new(host.pool.clone());
    let tx = db.begin(tenant).await.map_err(|e| PluginInvokeError {
        code: "plugin_unavailable",
        message: e.to_string(),
    })?;
    let slot = Arc::new(tokio::sync::Mutex::new(Some(tx)));
    let called = ROUTE_TX
        .scope(
            slot.clone(),
            call_plugin(host, tenant, &plugin, "route-handler", "handle", &[request]),
        )
        .await;
    let tx = slot.lock().await.take().ok_or_else(|| PluginInvokeError {
        code: "plugin_unavailable",
        message: "plugin route transaction was lost".into(),
    })?;
    let response = match called {
        Ok(response) => {
            tx.commit().await.map_err(|e| PluginInvokeError {
                code: "plugin_unavailable",
                message: e.to_string(),
            })?;
            response
        }
        Err(err) => {
            let _ = tx.rollback().await;
            return Err(invoke_err(err));
        }
    };
    Ok(json!({
        "status": response.get("status").cloned().unwrap_or(json!(200)),
        "body": response.get("body").cloned().unwrap_or(Value::Null),
        "permission": route.permission,
        "access": route.access.clone().unwrap_or_else(|| "customer".into()),
    }))
}

pub(crate) async fn run_job(
    host: &HostInner,
    tenant: &TenantContext,
    payload: &Value,
) -> Result<Value, PluginInvokeError> {
    let plugin_id = payload
        .get("plugin")
        .and_then(Value::as_str)
        .ok_or_else(|| PluginInvokeError {
            code: "invalid",
            message: "plugin job is missing plugin".into(),
        })?;
    let name = payload
        .get("job")
        .and_then(Value::as_str)
        .ok_or_else(|| PluginInvokeError {
            code: "invalid",
            message: "plugin job is missing job".into(),
        })?;
    let plugin = plugin_of(host, plugin_id).ok_or_else(|| PluginInvokeError {
        code: "plugin_unavailable",
        message: "plugin is unavailable".into(),
    })?;
    if !plugin.manifest.jobs.iter().any(|job| job.name == name) {
        return Err(PluginInvokeError {
            code: "invalid",
            message: "job is not declared".into(),
        });
    }
    if !store_enabled(host, tenant, plugin_id)
        .await
        .map_err(invoke_err)?
    {
        return Err(PluginInvokeError {
            code: "plugin_unavailable",
            message: "plugin is not enabled".into(),
        });
    }
    let job_id = payload
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && *id != "job")
        .ok_or_else(|| PluginInvokeError {
            code: "invalid",
            message: "plugin job is missing id".into(),
        })?;
    let job = json!({
        "id": job_id,
        "name": name,
        "payload": payload.get("payload").cloned().unwrap_or(json!({})).to_string(),
        "checkpoint": null,
        "scheduled": false,
    });
    call_plugin(host, tenant, &plugin, "job-runner", "run", &[job])
        .await
        .map_err(invoke_err)
}

pub(crate) async fn compute_calculator(
    host: &HostInner,
    tenant: &TenantContext,
    plugin_id: &str,
    key: &str,
    purchase: Value,
) -> Result<Value, PluginInvokeError> {
    let plugin = plugin_of(host, plugin_id).ok_or_else(|| PluginInvokeError {
        code: "plugin_unavailable",
        message: "plugin is unavailable".into(),
    })?;
    if !store_enabled(host, tenant, plugin_id)
        .await
        .map_err(invoke_err)?
    {
        return Err(PluginInvokeError {
            code: "plugin_unavailable",
            message: "plugin is unavailable".into(),
        });
    }
    let declared = plugin.manifest.extensions.iter().any(|ext| {
        ext.point.starts_with("calculator:") && ext.key == key
    });
    if !declared {
        return Err(PluginInvokeError {
            code: "invalid",
            message: "calculator is not declared".into(),
        });
    }
    let request = json!([{
        "binding": { "key": key, "config": "{}" },
        "target": { "purchase": purchase },
    }]);
    let results = call_plugin_binding(
        host,
        tenant,
        &plugin,
        "calculator",
        "compute",
        &[request],
        key,
    )
    .await
    .map_err(invoke_err)?;
    Ok(results)
}

pub(crate) async fn checkout_requirements(
    host: &HostInner,
    tenant: &TenantContext,
    cart: Value,
    completing: bool,
) -> Result<Vec<Value>, PluginInvokeError> {
    let mut out = Vec::new();
    let mut plugins: Vec<(String, CachedPlugin)> = snapshot_plugins(host, &pinned(host))
        .into_iter()
        .filter(|(_, plugin)| {
            plugin
                .manifest
                .extensions
                .iter()
                .any(|ext| ext.point == "checkout_requirement")
        })
        .collect();
    plugins.sort_by(|a, b| a.0.cmp(&b.0));
    for (id, plugin) in plugins {
        let enabled = match ecom_kernel::current_enabled_plugins() {
            Some(enabled) => enabled.iter().any(|plugin| plugin == &id),
            None => store_enabled(host, tenant, &id).await.map_err(invoke_err)?,
        };
        if !enabled {
            continue;
        }
        let binding = json!({ "key": "default", "config": "{}" });
        let rows = call_plugin(
            host,
            tenant,
            &plugin,
            "checkout-requirement",
            "evaluate",
            &[binding, cart.clone(), json!(completing)],
        )
        .await
        .map_err(invoke_err)?;
        let Some(rows) = rows.as_array() else {
            continue;
        };
        for row in rows {
            let satisfied = row.get("satisfied").and_then(Value::as_bool).unwrap_or(false);
            if satisfied {
                continue;
            }
            let code = row
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("required");
            out.push(json!({
                "step": row.get("step").and_then(Value::as_str).unwrap_or("confirm"),
                "code": format!("{id}.{code}"),
                "message": row.get("message").cloned().unwrap_or(Value::Null),
            }));
        }
    }
    Ok(out)
}

pub(crate) async fn admin_permission_keys(
    host: &HostInner,
    tenant: &TenantContext,
) -> Vec<String> {
    let mut keys = Vec::new();
    for (id, plugin) in snapshot_plugins(host, &pinned(host)) {
        if !store_enabled(host, tenant, &id).await.unwrap_or(false) {
            continue;
        }
        for permission in &plugin.manifest.permissions {
            keys.push(format!("read_{}", permission.scope));
            if permission.write {
                keys.push(format!("write_{}", permission.scope));
            }
        }
        for route in &plugin.manifest.routes {
            if let Some(permission) = &route.permission {
                keys.push(permission.clone());
            }
        }
    }
    keys
}

pub(crate) fn route_permission(
    host: &HostInner,
    plugin_id: &str,
    surface: &str,
    method: &str,
    rest: &str,
) -> Option<String> {
    let plugin = plugin_of(host, plugin_id)?;
    match_route(&plugin, surface, method, rest).and_then(|route| route.permission.clone())
}

pub(crate) fn route_access(
    host: &HostInner,
    plugin_id: &str,
    surface: &str,
    method: &str,
    rest: &str,
) -> Option<String> {
    let plugin = plugin_of(host, plugin_id)?;
    let route = match_route(&plugin, surface, method, rest)?;
    Some(
        route
            .access
            .clone()
            .unwrap_or_else(|| "customer".into()),
    )
}
