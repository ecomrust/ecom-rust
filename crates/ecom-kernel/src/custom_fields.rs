//! Namespaced custom fields stored beside core records.

use crate::tx::Tx;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use serde_json::{Map, Value, json};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct FieldDecl {
    pub resource: String,
    pub key: String,
    pub field_type: String,
    pub label: String,
    pub storefront_visible: bool,
    pub storefront_writable: bool,
    pub seller_writable: bool,
    pub searchable: bool,
    pub sortable: bool,
    pub readonly: bool,
}

pub async fn write_definitions(
    tx: &Tx,
    plugin_id: &str,
    fields: &[FieldDecl],
) -> Result<(), String> {
    let dialect = tx.dialect();
    let backend = backend(dialect);
    for (position, field) in fields.iter().enumerate() {
        let id = Uuid::now_v7();
        let sql = match dialect {
            ecom_db::Dialect::Postgres => {
                "INSERT INTO custom_field_definitions \
                 (id, store_id, resource_type, namespace, key, label, field_type, validations, \
                  storefront_visible, storefront_writable, seller_writable, searchable, sortable, \
                  collection_condition, plugin_id, readonly, position, metadata, created_at, updated_at) \
                 VALUES ($1::uuid, $2::uuid, $3, $4, $5, $6, $7, '{}'::jsonb, $8, $9, $10, $11, $12, false, $4, $13, $14, '{}'::jsonb, now(), now()) \
                 ON CONFLICT (store_id, resource_type, namespace, key) DO UPDATE SET \
                   label = EXCLUDED.label, updated_at = now()"
            }
            ecom_db::Dialect::Sqlite => {
                "INSERT INTO custom_field_definitions \
                 (id, store_id, resource_type, namespace, key, label, field_type, validations, \
                  storefront_visible, storefront_writable, seller_writable, searchable, sortable, \
                  collection_condition, plugin_id, readonly, position, metadata, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, '{}', ?, ?, ?, ?, ?, 0, ?, ?, ?, '{}', datetime('now'), datetime('now')) \
                 ON CONFLICT (store_id, resource_type, namespace, key) DO UPDATE SET \
                   label = excluded.label, updated_at = datetime('now')"
            }
        };
        let mut binds = vec![
            uuid_val(dialect, id),
            uuid_val(dialect, tx.store_id()),
            field.resource.clone().into(),
            plugin_id.into(),
            field.key.clone().into(),
            field.label.clone().into(),
            field.field_type.clone().into(),
            bool_val(dialect, field.storefront_visible),
            bool_val(dialect, field.storefront_writable),
            bool_val(dialect, field.seller_writable),
            bool_val(dialect, field.searchable),
            bool_val(dialect, field.sortable),
        ];
        if dialect == ecom_db::Dialect::Sqlite {
            binds.push(plugin_id.into());
        }
        binds.push(bool_val(dialect, field.readonly));
        binds.push((position as i32).into());
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(backend, sql, binds))
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub async fn write_value(
    tx: &Tx,
    plugin_id: &str,
    resource_type: &str,
    resource_id: Uuid,
    key: &str,
    value: Option<&Value>,
) -> Result<(), String> {
    let dialect = tx.dialect();
    let backend = backend(dialect);
    let key = key.rsplit('.').next().unwrap_or(key);
    let def_sql = match dialect {
        ecom_db::Dialect::Postgres => {
            "SELECT d.id::text AS id FROM custom_field_definitions d \
             WHERE d.store_id = $1::uuid AND d.resource_type = $2 AND d.namespace = $3 AND d.key = $4 \
             AND EXISTS (SELECT 1 FROM store_plugins p JOIN plugin_installations i ON i.id = p.plugin_id \
                         WHERE p.store_id = d.store_id AND i.key = $3 AND p.status = 'enabled')"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT d.id FROM custom_field_definitions d \
             WHERE d.store_id = ? AND d.resource_type = ? AND d.namespace = ? AND d.key = ? \
             AND EXISTS (SELECT 1 FROM store_plugins p JOIN plugin_installations i ON i.id = p.plugin_id \
                         WHERE p.store_id = d.store_id AND i.key = ? AND p.status = 'enabled')"
        }
    };
    let mut binds = vec![
        uuid_val(dialect, tx.store_id()),
        resource_type.into(),
        plugin_id.into(),
        key.into(),
    ];
    if dialect == ecom_db::Dialect::Sqlite {
        binds.push(plugin_id.into());
    }
    let def = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(backend, def_sql, binds))
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "custom field definition is missing".to_string())?;
    let definition_id = read_uuid(dialect, &def, "id")?;
    if value.is_none() || value == Some(&Value::Null) {
        let sql = match dialect {
            ecom_db::Dialect::Postgres => {
                "DELETE FROM custom_fields WHERE store_id = $1::uuid AND definition_id = $2::uuid \
                 AND resource_type = $3 AND resource_id = $4::uuid"
            }
            ecom_db::Dialect::Sqlite => {
                "DELETE FROM custom_fields WHERE store_id = ? AND definition_id = ? \
                 AND resource_type = ? AND resource_id = ?"
            }
        };
        tx.conn()
            .execute_raw(Statement::from_sql_and_values(
                backend,
                sql,
                [
                    uuid_val(dialect, tx.store_id()),
                    uuid_val(dialect, definition_id),
                    resource_type.into(),
                    uuid_val(dialect, resource_id),
                ],
            ))
            .await
            .map_err(|e| e.to_string())?;
        return Ok(());
    }
    let value = value.cloned().unwrap_or(Value::Null);
    let encoded = value.to_string();
    let text = value.as_str().map(str::to_string);
    let id = Uuid::now_v7();
    let sql = match dialect {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO custom_fields \
             (id, store_id, definition_id, resource_type, resource_id, value, value_text, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, $4, $5::uuid, $6::jsonb, $7, now(), now()) \
             ON CONFLICT (store_id, definition_id, resource_type, resource_id) DO UPDATE SET \
               value = EXCLUDED.value, value_text = EXCLUDED.value_text, updated_at = now()"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO custom_fields \
             (id, store_id, definition_id, resource_type, resource_id, value, value_text, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, datetime('now'), datetime('now')) \
             ON CONFLICT (store_id, definition_id, resource_type, resource_id) DO UPDATE SET \
               value = excluded.value, value_text = excluded.value_text, updated_at = datetime('now')"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [
                uuid_val(dialect, id),
                uuid_val(dialect, tx.store_id()),
                uuid_val(dialect, definition_id),
                resource_type.into(),
                uuid_val(dialect, resource_id),
                encoded.into(),
                text.into(),
            ],
        ))
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub async fn load_extensions(
    tx: &Tx,
    resource_type: &str,
    resource_id: Uuid,
) -> Result<Value, String> {
    load_extensions_filtered(tx, resource_type, resource_id, false).await
}

pub async fn load_storefront_extensions(
    tx: &Tx,
    resource_type: &str,
    resource_id: Uuid,
) -> Result<Value, String> {
    load_extensions_filtered(tx, resource_type, resource_id, true).await
}

async fn load_extensions_filtered(
    tx: &Tx,
    resource_type: &str,
    resource_id: Uuid,
    storefront_only: bool,
) -> Result<Value, String> {
    let dialect = tx.dialect();
    let backend = backend(dialect);
    let visible = if storefront_only {
        match dialect {
            ecom_db::Dialect::Postgres => " AND d.storefront_visible = TRUE",
            ecom_db::Dialect::Sqlite => " AND d.storefront_visible = 1",
        }
    } else {
        ""
    };
    let sql = match dialect {
        ecom_db::Dialect::Postgres => {
            format!(
                "SELECT d.namespace AS namespace, d.key AS key, f.value::text AS value \
             FROM custom_fields f \
             JOIN custom_field_definitions d ON d.store_id = f.store_id AND d.id = f.definition_id \
             WHERE f.store_id = $1::uuid AND f.resource_type = $2 AND f.resource_id = $3::uuid \
             AND (d.plugin_id IS NULL OR EXISTS ( \
               SELECT 1 FROM store_plugins p JOIN plugin_installations i ON i.id = p.plugin_id \
               WHERE p.store_id = f.store_id AND i.key = d.plugin_id AND p.status = 'enabled')){visible}"
            )
        }
        ecom_db::Dialect::Sqlite => {
            format!(
                "SELECT d.namespace AS namespace, d.key AS key, f.value AS value \
             FROM custom_fields f \
             JOIN custom_field_definitions d ON d.store_id = f.store_id AND d.id = f.definition_id \
             WHERE f.store_id = ? AND f.resource_type = ? AND f.resource_id = ? \
             AND (d.plugin_id IS NULL OR EXISTS ( \
               SELECT 1 FROM store_plugins p JOIN plugin_installations i ON i.id = p.plugin_id \
               WHERE p.store_id = f.store_id AND i.key = d.plugin_id AND p.status = 'enabled')){visible}"
            )
        }
    };
    let rows = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend,
            sql.as_str(),
            [
                uuid_val(dialect, tx.store_id()),
                resource_type.into(),
                uuid_val(dialect, resource_id),
            ],
        ))
        .await
        .map_err(|e| e.to_string())?;
    let mut extensions = Map::new();
    for row in rows {
        let namespace: String = row.try_get("", "namespace").map_err(|e| e.to_string())?;
        let key: String = row.try_get("", "key").map_err(|e| e.to_string())?;
        let raw: String = row.try_get("", "value").map_err(|e| e.to_string())?;
        let value: Value = serde_json::from_str(&raw).unwrap_or(Value::String(raw));
        let entry = extensions
            .entry(namespace)
            .or_insert_with(|| json!({}));
        if let Some(map) = entry.as_object_mut() {
            map.insert(key, value);
        }
    }
    Ok(Value::Object(extensions))
}

pub async fn drop_plugin_definitions(
    conn: &impl ConnectionTrait,
    dialect: ecom_db::Dialect,
    store_id: Uuid,
    plugin_id: &str,
) -> Result<(), String> {
    let backend = backend(dialect);
    let values = match dialect {
        ecom_db::Dialect::Postgres => {
            "DELETE FROM custom_fields WHERE store_id = $1::uuid AND definition_id IN \
             (SELECT id FROM custom_field_definitions WHERE store_id = $1::uuid AND plugin_id = $2)"
        }
        ecom_db::Dialect::Sqlite => {
            "DELETE FROM custom_fields WHERE store_id = ? AND definition_id IN \
             (SELECT id FROM custom_field_definitions WHERE store_id = ? AND plugin_id = ?)"
        }
    };
    let mut value_binds = vec![uuid_val(dialect, store_id)];
    if dialect == ecom_db::Dialect::Sqlite {
        value_binds.push(uuid_val(dialect, store_id));
    }
    value_binds.push(plugin_id.into());
    conn.execute_raw(Statement::from_sql_and_values(backend, values, value_binds))
        .await
        .map_err(|e| e.to_string())?;
    let choices = match dialect {
        ecom_db::Dialect::Postgres => {
            "DELETE FROM custom_field_choices WHERE store_id = $1::uuid AND definition_id IN \
             (SELECT id FROM custom_field_definitions WHERE store_id = $1::uuid AND plugin_id = $2)"
        }
        ecom_db::Dialect::Sqlite => {
            "DELETE FROM custom_field_choices WHERE store_id = ? AND definition_id IN \
             (SELECT id FROM custom_field_definitions WHERE store_id = ? AND plugin_id = ?)"
        }
    };
    let mut choice_binds = vec![uuid_val(dialect, store_id)];
    if dialect == ecom_db::Dialect::Sqlite {
        choice_binds.push(uuid_val(dialect, store_id));
    }
    choice_binds.push(plugin_id.into());
    conn.execute_raw(Statement::from_sql_and_values(backend, choices, choice_binds))
        .await
        .map_err(|e| e.to_string())?;
    let sql = match dialect {
        ecom_db::Dialect::Postgres => {
            "DELETE FROM custom_field_definitions WHERE store_id = $1::uuid AND plugin_id = $2"
        }
        ecom_db::Dialect::Sqlite => {
            "DELETE FROM custom_field_definitions WHERE store_id = ? AND plugin_id = ?"
        }
    };
    conn.execute_raw(Statement::from_sql_and_values(
        backend,
        sql,
        [uuid_val(dialect, store_id), plugin_id.into()],
    ))
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn backend(dialect: ecom_db::Dialect) -> DatabaseBackend {
    match dialect {
        ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
    }
}

fn uuid_val(dialect: ecom_db::Dialect, id: Uuid) -> sea_orm::Value {
    match dialect {
        ecom_db::Dialect::Postgres => id.to_string().into(),
        ecom_db::Dialect::Sqlite => id.as_bytes().to_vec().into(),
    }
}

fn bool_val(dialect: ecom_db::Dialect, value: bool) -> sea_orm::Value {
    match dialect {
        ecom_db::Dialect::Postgres => value.into(),
        ecom_db::Dialect::Sqlite => i32::from(value).into(),
    }
}

fn read_uuid(dialect: ecom_db::Dialect, row: &sea_orm::QueryResult, col: &str) -> Result<Uuid, String> {
    match dialect {
        ecom_db::Dialect::Postgres => {
            let text: String = row.try_get("", col).map_err(|e| e.to_string())?;
            text.parse().map_err(|e: uuid::Error| e.to_string())
        }
        ecom_db::Dialect::Sqlite => {
            let bytes: Vec<u8> = row.try_get("", col).map_err(|e| e.to_string())?;
            Uuid::from_slice(&bytes).map_err(|e| e.to_string())
        }
    }
}
