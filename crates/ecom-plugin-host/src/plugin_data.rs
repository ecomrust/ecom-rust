//! Declarative plugin migrations and namespaced table access.

use crate::error::HostError;
use crate::imports::bindings::ecom::plugin::storage;
use crate::package::Package;
use ecom_db::Pool;
use ecom_db::schema::declarative::{self, ColumnDef, IndexDef, Operation};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, TransactionTrait};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct TableSchema {
    pub logical: String,
    pub physical: String,
    pub columns: BTreeMap<String, String>,
}

pub fn parse_migration(name: &str, source: &str) -> Result<Vec<Operation>, HostError> {
    let value: toml::Value = toml::from_str(source)
        .map_err(|e| HostError::new("invalid_package", format!("{name}: {e}")))?;
    let operations = value
        .get("operations")
        .and_then(|v| v.as_array())
        .ok_or_else(|| HostError::new("invalid_package", format!("{name} has no operations")))?;
    operations.iter().map(parse_operation).collect()
}

fn parse_operation(value: &toml::Value) -> Result<Operation, HostError> {
    let op = value
        .get("op")
        .and_then(|v| v.as_str())
        .ok_or_else(|| HostError::new("invalid_package", "migration operation is missing op"))?;
    let table = || {
        value
            .get("table")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| HostError::new("invalid_package", "migration operation needs a table"))
    };
    match op {
        "create_table" => Ok(Operation::CreateTable {
            table: table()?,
            columns: parse_columns(value.get("columns"))?,
            indexes: parse_indexes(value.get("indexes"))?,
            soft_delete: value
                .get("soft_delete")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        }),
        "add_column" => Ok(Operation::AddColumn {
            table: table()?,
            column: parse_column(value.get("column").ok_or_else(|| {
                HostError::new("invalid_package", "add_column needs a column")
            })?)?,
        }),
        "add_index" => Ok(Operation::AddIndex {
            table: table()?,
            columns: string_list(value.get("columns"))?,
            unique: value.get("unique").and_then(|v| v.as_bool()).unwrap_or(false),
        }),
        "drop_index" => Ok(Operation::DropIndex {
            table: table()?,
            columns: string_list(value.get("columns"))?,
        }),
        "widen_column" => Ok(Operation::WidenColumn {
            table: table()?,
            column: value
                .get("column")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            max_length: value
                .get("max_length")
                .and_then(|v| v.as_integer())
                .map(|n| n as u32),
            values: string_list(value.get("values")).unwrap_or_default(),
        }),
        "drop_column" => Ok(Operation::DropColumn {
            table: table()?,
            column: value
                .get("column")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
        }),
        "drop_table" => Ok(Operation::DropTable { table: table()? }),
        "rename_column" => Ok(Operation::RenameColumn {
            table: table()?,
            from: value
                .get("from")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            to: value
                .get("to")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
        }),
        "set_not_null" => Ok(Operation::SetNotNull {
            table: table()?,
            column: value
                .get("column")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
        }),
        other => Err(HostError::new(
            "invalid_package",
            format!("unknown migration operation {other}"),
        )),
    }
}

fn parse_columns(value: Option<&toml::Value>) -> Result<Vec<ColumnDef>, HostError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let items = value
        .as_array()
        .ok_or_else(|| HostError::new("invalid_package", "columns must be a list"))?;
    items.iter().map(parse_column).collect()
}

fn parse_column(value: &toml::Value) -> Result<ColumnDef, HostError> {
    let name = value
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| HostError::new("invalid_package", "column needs a name"))?
        .to_string();
    let ty = value
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("text")
        .to_string();
    let check = value.get("check");
    Ok(ColumnDef {
        name,
        ty,
        nullable: value
            .get("nullable")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        max_length: value
            .get("max_length")
            .and_then(|v| v.as_integer())
            .map(|n| n as u32),
        values: string_list(value.get("values")).unwrap_or_default(),
        default: value
            .get("default")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        check_min: check
            .and_then(|c| c.get("min"))
            .and_then(|v| v.as_integer()),
        check_max: check
            .and_then(|c| c.get("max"))
            .and_then(|v| v.as_integer()),
        resource: value
            .get("resource")
            .and_then(|v| v.as_str())
            .map(str::to_string),
    })
}

fn parse_indexes(value: Option<&toml::Value>) -> Result<Vec<IndexDef>, HostError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let items = value
        .as_array()
        .ok_or_else(|| HostError::new("invalid_package", "indexes must be a list"))?;
    items
        .iter()
        .map(|item| {
            Ok(IndexDef {
                columns: string_list(item.get("columns"))?,
                unique: item.get("unique").and_then(|v| v.as_bool()).unwrap_or(false),
            })
        })
        .collect()
}

fn string_list(value: Option<&toml::Value>) -> Result<Vec<String>, HostError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let items = value
        .as_array()
        .ok_or_else(|| HostError::new("invalid_package", "expected a list of names"))?;
    items
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .ok_or_else(|| HostError::new("invalid_package", "expected a name"))
        })
        .collect()
}

fn check_migration_numbers(files: &[(String, String)]) -> Result<(), HostError> {
    for (index, (name, _)) in files.iter().enumerate() {
        let expected = format!("{:04}_", index + 1);
        let numbered = name.len() > 9
            && name.as_bytes().get(4) == Some(&b'_')
            && name.ends_with(".toml")
            && name.as_bytes()[..4].iter().all(u8::is_ascii_digit);
        if !numbered || !name.starts_with(&expected) {
            return Err(HostError::new(
                "invalid_package",
                "plugin migrations must be numbered without gaps",
            ));
        }
    }
    Ok(())
}

pub async fn apply_storage_timeout(
    conn: &impl ConnectionTrait,
    dialect: ecom_db::Dialect,
) -> Result<(), HostError> {
    if dialect == ecom_db::Dialect::Postgres {
        conn.execute_unprepared("SET LOCAL statement_timeout = '2s'")
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    }
    Ok(())
}

pub async fn sqlite_storage_deadline<T>(
    future: impl std::future::Future<Output = T>,
) -> Result<T, HostError> {
    tokio::time::timeout(std::time::Duration::from_secs(2), future)
        .await
        .map_err(|_| HostError::new("unavailable", "storage statement timed out"))
}

pub fn checksum(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub async fn apply_migrations(
    pool: &Pool,
    package: &Package,
    plugin_key: &str,
    version_id: Uuid,
) -> Result<(), HostError> {
    let ddl = ddl_pool(pool).await?;
    let backend = backend(ddl.dialect());
    let installation = installation_row(&ddl, plugin_key).await?;
    let previous = previous_installed(&ddl, installation.0, version_id).await?;
    let mut applied = applied_migrations(&ddl, installation.0).await?;
    if !applied.is_empty() {
        for (sequence, name, digest) in &applied {
            let Some((pkg_name, source)) = package.migrations.get((*sequence as usize).saturating_sub(1)) else {
                return Err(HostError::new(
                    "invalid_package",
                    "plugin package is missing a previously applied migration",
                ));
            };
            if pkg_name != name || checksum(source.as_bytes()) != *digest {
                return Err(HostError::new(
                    "invalid_package",
                    format!("plugin migration {name} does not match the applied checksum"),
                ));
            }
        }
    }
    if package.migrations.is_empty() {
        return Ok(());
    }
    check_migration_numbers(&package.migrations)?;
    for (index, (name, source)) in package.migrations.iter().enumerate() {
        let sequence = (index as i32) + 1;
        let digest = checksum(source.as_bytes());
        if let Some(existing) = applied.iter().find(|row| row.0 == sequence) {
            if existing.1 != *name || existing.2 != digest {
                return Err(HostError::new(
                    "invalid_package",
                    format!("plugin migration {name} does not match the applied checksum"),
                ));
            }
            continue;
        }
        if sequence as usize != applied.len() + 1 {
            return Err(HostError::new(
                "invalid_package",
                "plugin migrations must be numbered without gaps",
            ));
        }
        let operations = parse_migration(name, source)?;
        let destructive = operations.iter().any(Operation::destructive);
        if destructive && previous {
            return Err(HostError::new(
                "invalid_package",
                "destructive plugin migration refused while the previous version is installed",
            ));
        }
        let mut planned = BTreeMap::new();
        for applied_source in applied_sources(&ddl, installation.0).await? {
            for operation in parse_migration("applied", &applied_source)? {
                apply_schema(&mut planned, &installation.1, operation)?;
            }
        }
        for operation in &operations {
            apply_schema(&mut planned, &installation.1, operation.clone())?;
        }
        if planned.len() > 20 {
            return Err(HostError::new(
                "invalid_package",
                "plugin schema exceeds the table limit",
            ));
        }
        let concurrent = ddl.dialect() == ecom_db::Dialect::Postgres;
        let mut sql = Vec::new();
        let mut concurrent_sql = Vec::new();
        for operation in &operations {
            if concurrent {
                if let Operation::AddIndex {
                    table,
                    columns,
                    unique,
                } = operation
                {
                    concurrent_sql.push(
                        declarative::concurrent_index_sql(&installation.1, table, columns, *unique)
                            .map_err(|e| HostError::new("invalid_package", e))?,
                    );
                    continue;
                }
            }
            sql.extend(
                declarative::render(ddl.dialect(), &installation.1, std::slice::from_ref(operation))
                    .map_err(|e| HostError::new("invalid_package", e))?,
            );
        }
        let operations_json = source;
        if concurrent_sql.is_empty() {
            let tx = ddl
                .conn()
                .begin()
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            for stmt in &sql {
                tx.execute_unprepared(stmt)
                    .await
                    .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            }
            record_migration(&tx, &ddl, backend, installation.0, version_id, sequence, name, &digest, operations_json, destructive).await?;
            tx.commit()
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        } else {
            let tx = ddl
                .conn()
                .begin()
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            for stmt in &sql {
                tx.execute_unprepared(stmt)
                    .await
                    .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            }
            tx.commit()
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            for operation in &operations {
                if let Operation::AddIndex {
                    table,
                    columns,
                    unique,
                } = operation
                {
                    apply_concurrent_index(&ddl, &installation.1, table, columns, *unique).await?;
                }
            }
            let tx = ddl
                .conn()
                .begin()
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            record_migration(&tx, &ddl, backend, installation.0, version_id, sequence, name, &digest, operations_json, destructive).await?;
            tx.commit()
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        }
        applied.push((sequence, name.clone(), digest));
        continue;
    }
    Ok(())
}

async fn apply_concurrent_index(
    ddl: &Pool,
    prefix: &str,
    table: &str,
    columns: &[String],
    unique: bool,
) -> Result<(), HostError> {
    let name = declarative::concurrent_index_name(prefix, table, columns)
        .map_err(|e| HostError::new("invalid_package", e))?;
    if let Some((valid, _)) = index_state(ddl, &name).await? {
        if !valid {
            ddl.conn()
                .execute_unprepared(&declarative::drop_concurrent_index_sql(&name))
                .await
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
        }
    }
    let sql = declarative::concurrent_index_sql(prefix, table, columns, unique)
        .map_err(|e| HostError::new("invalid_package", e))?;
    ddl.conn()
        .execute_unprepared(&sql)
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let Some((valid, unique_live)) = index_state(ddl, &name).await? else {
        return Err(HostError::new(
            "invalid_package",
            "plugin index was not created",
        ));
    };
    if !valid || unique_live != unique || !index_matches(ddl, &name, columns).await? {
        return Err(HostError::new(
            "invalid_package",
            "plugin index does not match the migration",
        ));
    }
    Ok(())
}

async fn index_state(ddl: &Pool, name: &str) -> Result<Option<(bool, bool)>, HostError> {
    let row = ddl
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT i.indisvalid AS valid, i.indisunique AS uniq \
             FROM pg_class c JOIN pg_index i ON i.indexrelid = c.oid \
             WHERE c.relname = $1",
            [name.into()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some((
        row.try_get("", "valid")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
        row.try_get("", "uniq")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
    )))
}

async fn index_matches(ddl: &Pool, name: &str, columns: &[String]) -> Result<bool, HostError> {
    let row = ddl
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT pg_get_indexdef(c.oid) AS def FROM pg_class c WHERE c.relname = $1",
            [name.into()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let Some(row) = row else {
        return Ok(false);
    };
    let def: String = row
        .try_get("", "def")
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    let mut expected = vec!["store_id".to_string()];
    expected.extend(columns.iter().cloned());
    let needle = format!("({})", expected.join(", "));
    Ok(def.contains(&needle))
}

async fn record_migration(
    tx: &sea_orm::DatabaseTransaction,
    ddl: &Pool,
    backend: DatabaseBackend,
    plugin_id: Uuid,
    version_id: Uuid,
    sequence: i32,
    name: &str,
    digest: &str,
    operations_json: &str,
    destructive: bool,
) -> Result<(), HostError> {
    let insert = match ddl.dialect() {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO plugin_migrations \
             (id, plugin_id, plugin_version_id, sequence, name, checksum, operations, destructive, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, $4, $5, $6, $7::jsonb, $8, now(), now())"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO plugin_migrations \
             (id, plugin_id, plugin_version_id, sequence, name, checksum, operations, destructive, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, datetime('now'), datetime('now'))"
        }
    };
    tx.execute_raw(Statement::from_sql_and_values(
        backend,
        insert,
        [
            uuid_val(ddl.dialect(), Uuid::now_v7()),
            uuid_val(ddl.dialect(), plugin_id),
            uuid_val(ddl.dialect(), version_id),
            sequence.into(),
            name.to_string().into(),
            digest.to_string().into(),
            serde_json::to_string(operations_json)
                .unwrap_or_else(|_| "\"\"".into())
                .into(),
            destructive_val(ddl.dialect(), destructive),
        ],
    ))
    .await
    .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    Ok(())
}

pub async fn plugin_schema(pool: &Pool, plugin_key: &str) -> Result<Vec<TableSchema>, HostError> {
    let installation = installation_row(pool, plugin_key).await?;
    let rows = applied_sources(pool, installation.0).await?;
    let mut tables: BTreeMap<String, TableSchema> = BTreeMap::new();
    for source in rows {
        for operation in parse_migration("applied", &source)? {
            apply_schema(&mut tables, &installation.1, operation)?;
        }
    }
    Ok(tables.into_values().collect())
}

fn apply_schema(
    tables: &mut BTreeMap<String, TableSchema>,
    prefix: &str,
    operation: Operation,
) -> Result<(), HostError> {
    match operation {
        Operation::CreateTable { table, columns, .. } => {
            let physical = declarative::physical_table(prefix, &table)
                .map_err(|e| HostError::new("invalid_package", e))?;
            let mut cols = BTreeMap::new();
            cols.insert("id".into(), "uuid".into());
            for column in columns {
                cols.insert(column.name, column.ty);
            }
            tables.insert(
                table.clone(),
                TableSchema {
                    logical: table,
                    physical,
                    columns: cols,
                },
            );
        }
        Operation::AddColumn { table, column } => {
            if let Some(schema) = tables.get_mut(&table) {
                schema.columns.insert(column.name, column.ty);
            }
        }
        Operation::DropColumn { table, column } => {
            if let Some(schema) = tables.get_mut(&table) {
                schema.columns.remove(&column);
            }
        }
        Operation::DropTable { table } => {
            tables.remove(&table);
        }
        Operation::RenameColumn { table, from, to } => {
            if let Some(schema) = tables.get_mut(&table)
                && let Some(ty) = schema.columns.remove(&from)
            {
                schema.columns.insert(to, ty);
            }
        }
        _ => {}
    }
    Ok(())
}

pub async fn drop_plugin_tables(pool: &Pool, plugin_key: &str) -> Result<(), HostError> {
    let schema = plugin_schema(pool, plugin_key).await?;
    if schema.is_empty() {
        return Ok(());
    }
    let ddl = ddl_pool(pool).await?;
    for table in schema {
        ddl.conn()
            .execute_unprepared(&format!("DROP TABLE IF EXISTS {}", table.physical))
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    }
    let installation = installation_row(pool, plugin_key).await?;
    let sql = match pool.dialect() {
        ecom_db::Dialect::Postgres => "DELETE FROM plugin_migrations WHERE plugin_id = $1::uuid",
        ecom_db::Dialect::Sqlite => "DELETE FROM plugin_migrations WHERE plugin_id = ?",
    };
    ddl.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(ddl.dialect()),
            sql,
            [uuid_val(ddl.dialect(), installation.0)],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    Ok(())
}

pub async fn ddl_pool(pool: &Pool) -> Result<Pool, HostError> {
    if pool.dialect() == ecom_db::Dialect::Sqlite {
        return Ok(pool.clone());
    }
    if let Ok(url) = std::env::var("ECOM_DATABASE__MIGRATION_URL")
        && !url.is_empty()
    {
        return ecom_db::connect(&url)
            .await
            .map_err(|e| HostError::new("invalid_package", e.to_string()));
    }
    let rewritten = pool
        .url()
        .replacen("://ecom_app:", "://ecom_owner:", 1);
    if rewritten == pool.url() {
        return Ok(pool.clone());
    }
    ecom_db::connect(&rewritten)
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))
}

async fn installation_row(pool: &Pool, plugin_key: &str) -> Result<(Uuid, String), HostError> {
    let sql = match pool.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT id::text AS id, table_prefix FROM plugin_installations WHERE key = $1"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT id, table_prefix FROM plugin_installations WHERE key = ?"
        }
    };
    let row = pool
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(pool.dialect()),
            sql,
            [plugin_key.into()],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?
        .ok_or_else(|| HostError::new("invalid_package", "plugin is not installed"))?;
    Ok((
        read_uuid(pool.dialect(), &row, "id")?,
        row.try_get("", "table_prefix")
            .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
    ))
}

async fn previous_installed(
    pool: &Pool,
    plugin_id: Uuid,
    version_id: Uuid,
) -> Result<bool, HostError> {
    let sql = match pool.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT 1 FROM plugin_versions WHERE plugin_id = $1::uuid AND id <> $2::uuid \
             AND status IN ('active', 'standby') LIMIT 1"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT 1 FROM plugin_versions WHERE plugin_id = ? AND id <> ? \
             AND status IN ('active', 'standby') LIMIT 1"
        }
    };
    let row = pool
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(pool.dialect()),
            sql,
            [
                uuid_val(pool.dialect(), plugin_id),
                uuid_val(pool.dialect(), version_id),
            ],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    Ok(row.is_some())
}

async fn applied_migrations(
    pool: &Pool,
    plugin_id: Uuid,
) -> Result<Vec<(i32, String, String)>, HostError> {
    let sql = match pool.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT sequence, name, checksum FROM plugin_migrations WHERE plugin_id = $1::uuid ORDER BY sequence"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT sequence, name, checksum FROM plugin_migrations WHERE plugin_id = ? ORDER BY sequence"
        }
    };
    let rows = pool
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend(pool.dialect()),
            sql,
            [uuid_val(pool.dialect(), plugin_id)],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    rows.iter()
        .map(|row| {
            Ok((
                row.try_get("", "sequence")
                    .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
                row.try_get("", "name")
                    .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
                row.try_get("", "checksum")
                    .map_err(|e| HostError::new("invalid_package", e.to_string()))?,
            ))
        })
        .collect()
}

async fn applied_sources(pool: &Pool, plugin_id: Uuid) -> Result<Vec<String>, HostError> {
    let sql = match pool.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT operations FROM plugin_migrations WHERE plugin_id = $1::uuid ORDER BY sequence"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT operations FROM plugin_migrations WHERE plugin_id = ? ORDER BY sequence"
        }
    };
    let rows = pool
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend(pool.dialect()),
            sql,
            [uuid_val(pool.dialect(), plugin_id)],
        ))
        .await
        .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
    rows.iter()
        .map(|row| {
            let raw: String = row
                .try_get("", "operations")
                .or_else(|_| {
                    row.try_get::<serde_json::Value>("", "operations")
                        .map(|value| value.to_string())
                })
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            if let Ok(serde_json::Value::String(toml)) = serde_json::from_str::<serde_json::Value>(&raw)
            {
                Ok(toml)
            } else {
                Ok(raw)
            }
        })
        .collect()
}

pub fn resolve_table<'a>(
    schema: &'a [TableSchema],
    logical: &str,
) -> Result<&'a TableSchema, storage_error::Error> {
    schema
        .iter()
        .find(|table| table.logical == logical)
        .ok_or(storage_error::Error::Denied)
}

pub mod storage_error {
    #[derive(Debug)]
    pub enum Error {
        Denied,
        Invalid(&'static str),
    }
}

pub fn bind_column(
    dialect: ecom_db::Dialect,
    ty: &str,
    value: &storage::Value,
) -> Result<sea_orm::Value, storage_error::Error> {
    if matches!(value, storage::Value::Null) {
        return Ok(sea_orm::Value::String(None));
    }
    if ty == "decimal" {
        let text = match value {
            storage::Value::Decimal(text) | storage::Value::Text(text) => text.as_str(),
            _ => return Err(storage_error::Error::Invalid("decimal")),
        };
        return if dialect == ecom_db::Dialect::Sqlite {
            Ok(scale_decimal(text)?.into())
        } else {
            Ok(text.to_string().into())
        };
    }
    if ty == "json" {
        let text = match value {
            storage::Value::Json(text) | storage::Value::Text(text) => text.clone(),
            _ => return Err(storage_error::Error::Invalid("json")),
        };
        return Ok(text.into());
    }
    bind_value(dialect, value)
}

pub fn cast_placeholder(dialect: ecom_db::Dialect, index: usize, ty: &str) -> String {
    let mark = placeholder(dialect, index);
    if dialect != ecom_db::Dialect::Postgres {
        return mark;
    }
    match ty {
        "uuid" | "ref" | "foreign" => format!("{mark}::uuid"),
        "decimal" => format!("{mark}::numeric"),
        "json" => format!("{mark}::jsonb"),
        _ => mark,
    }
}

pub fn select_expr(dialect: ecom_db::Dialect, column: &str, ty: &str) -> String {
    if dialect == ecom_db::Dialect::Postgres
        && matches!(ty, "uuid" | "ref" | "foreign" | "decimal" | "json")
    {
        format!("{column}::text AS {column}")
    } else {
        column.to_string()
    }
}

fn scale_decimal(text: &str) -> Result<i64, storage_error::Error> {
    let negative = text.starts_with('-');
    let text = text.trim_start_matches('-');
    let (whole, frac) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty() || !whole.chars().all(|c| c.is_ascii_digit()) || frac.len() > 4
        || !frac.chars().all(|c| c.is_ascii_digit())
    {
        return Err(storage_error::Error::Invalid("decimal"));
    }
    let whole: i64 = whole
        .parse()
        .map_err(|_| storage_error::Error::Invalid("decimal"))?;
    let mut frac_text = frac.to_string();
    while frac_text.len() < 4 {
        frac_text.push('0');
    }
    let frac: i64 = if frac_text.is_empty() {
        0
    } else {
        frac_text
            .parse()
            .map_err(|_| storage_error::Error::Invalid("decimal"))?
    };
    let scaled = whole
        .checked_mul(10_000)
        .and_then(|n| n.checked_add(frac))
        .ok_or(storage_error::Error::Invalid("decimal"))?;
    Ok(if negative { -scaled } else { scaled })
}

pub fn unscale_decimal(scaled: i64) -> String {
    let negative = scaled < 0;
    let scaled = scaled.abs();
    let whole = scaled / 10_000;
    let frac = scaled % 10_000;
    let mut text = if frac == 0 {
        whole.to_string()
    } else {
        let mut frac = format!("{frac:04}");
        while frac.ends_with('0') {
            frac.pop();
        }
        format!("{whole}.{frac}")
    };
    if negative {
        text.insert(0, '-');
    }
    text
}

pub fn bind_value(
    dialect: ecom_db::Dialect,
    value: &storage::Value,
) -> Result<sea_orm::Value, storage_error::Error> {
    Ok(match value {
        storage::Value::Null => sea_orm::Value::String(None),
        storage::Value::Text(text) | storage::Value::Decimal(text) | storage::Value::Date(text) => {
            text.clone().into()
        }
        storage::Value::Integer(n) | storage::Value::Timestamp(n) => (*n).into(),
        storage::Value::Boolean(flag) => match dialect {
            ecom_db::Dialect::Postgres => (*flag).into(),
            ecom_db::Dialect::Sqlite => i32::from(*flag).into(),
        },
        storage::Value::Id(id) => {
            let uuid = Uuid::parse_str(id).map_err(|_| storage_error::Error::Invalid("id"))?;
            uuid_val(dialect, uuid)
        }
        storage::Value::Json(json) => json.clone().into(),
        storage::Value::Bytes(bytes) => bytes.clone().into(),
    })
}

pub fn uuid_val(dialect: ecom_db::Dialect, id: Uuid) -> sea_orm::Value {
    match dialect {
        ecom_db::Dialect::Postgres => id.to_string().into(),
        ecom_db::Dialect::Sqlite => id.as_bytes().to_vec().into(),
    }
}

pub fn backend(dialect: ecom_db::Dialect) -> DatabaseBackend {
    match dialect {
        ecom_db::Dialect::Postgres => DatabaseBackend::Postgres,
        ecom_db::Dialect::Sqlite => DatabaseBackend::Sqlite,
    }
}

fn destructive_val(dialect: ecom_db::Dialect, value: bool) -> sea_orm::Value {
    match dialect {
        ecom_db::Dialect::Postgres => value.into(),
        ecom_db::Dialect::Sqlite => i32::from(value).into(),
    }
}

pub(crate) fn read_uuid(
    dialect: ecom_db::Dialect,
    row: &sea_orm::QueryResult,
    col: &str,
) -> Result<Uuid, HostError> {
    match dialect {
        ecom_db::Dialect::Postgres => {
            let text: String = row
                .try_get("", col)
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            text.parse()
                .map_err(|e: uuid::Error| HostError::new("invalid_package", e.to_string()))
        }
        ecom_db::Dialect::Sqlite => {
            let bytes: Vec<u8> = row
                .try_get("", col)
                .map_err(|e| HostError::new("invalid_package", e.to_string()))?;
            Uuid::from_slice(&bytes)
                .map_err(|e| HostError::new("invalid_package", e.to_string()))
        }
    }
}

fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

pub fn placeholder(dialect: ecom_db::Dialect, index: usize) -> String {
    match dialect {
        ecom_db::Dialect::Postgres => format!("${index}"),
        ecom_db::Dialect::Sqlite => "?".into(),
    }
}

pub fn predicate_sql(
    dialect: ecom_db::Dialect,
    table: &TableSchema,
    filter: &storage::Predicate,
    binds: &mut Vec<sea_orm::Value>,
) -> Result<String, storage_error::Error> {
    if filter.is_empty() {
        return Ok(String::new());
    }
    let mut groups = Vec::new();
    for group in filter {
        let mut parts = Vec::new();
        for condition in group {
            if !table.columns.contains_key(&condition.column) {
                return Err(storage_error::Error::Invalid("column"));
            }
            let column = &condition.column;
            let sql = match condition.op {
                storage::Op::IsNull => format!("{column} IS NULL"),
                storage::Op::In | storage::Op::Nin => {
                    if condition.values.is_empty() {
                        return Err(storage_error::Error::Invalid("values"));
                    }
                    let mut marks = Vec::new();
                    let ty = table.columns.get(column).map(String::as_str).unwrap_or("text");
                    for value in &condition.values {
                        binds.push(bind_column(dialect, ty, value)?);
                        marks.push(cast_placeholder(dialect, binds.len(), ty));
                    }
                    let op = if condition.op == storage::Op::In {
                        "IN"
                    } else {
                        "NOT IN"
                    };
                    format!("{column} {op} ({})", marks.join(", "))
                }
                other => {
                    let mark = {
                        if matches!(other, storage::Op::StartsWith | storage::Op::Contains) {
                            let storage::Value::Text(text) = &condition.value else {
                                return Err(storage_error::Error::Invalid("value"));
                            };
                            let escaped = escape_like(text);
                            let pattern = if other == storage::Op::StartsWith {
                                format!("{escaped}%")
                            } else {
                                format!("%{escaped}%")
                            };
                            binds.push(pattern.into());
                        } else {
                            let ty = table.columns.get(column).map(String::as_str).unwrap_or("text");
                            binds.push(bind_column(dialect, ty, &condition.value)?);
                        }
                        let ty = table.columns.get(column).map(String::as_str).unwrap_or("text");
                        if matches!(other, storage::Op::StartsWith | storage::Op::Contains) {
                            placeholder(dialect, binds.len())
                        } else {
                            cast_placeholder(dialect, binds.len(), ty)
                        }
                    };
                    let op = match other {
                        storage::Op::Eq => "=",
                        storage::Op::Ne => "<>",
                        storage::Op::Lt => "<",
                        storage::Op::Lte => "<=",
                        storage::Op::Gt => ">",
                        storage::Op::Gte => ">=",
                        _ => "=",
                    };
                    if matches!(other, storage::Op::StartsWith | storage::Op::Contains) {
                        format!("{column} LIKE {mark} ESCAPE '\\'")
                    } else {
                        format!("{column} {op} {mark}")
                    }
                }
            };
            parts.push(sql);
        }
        groups.push(format!("({})", parts.join(" AND ")));
    }
    Ok(groups.join(" OR "))
}
