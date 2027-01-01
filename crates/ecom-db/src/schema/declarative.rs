//! Renders declarative plugin migrations into dialect SQL.

use crate::dialect::Dialect;
use crate::rls::{enable_force_rls_sql, tenant_predicate};
use sha2::{Digest, Sha256};

const RESERVED: &[&str] = &["id", "store_id", "created_at", "updated_at", "deleted_at"];

#[derive(Clone, Debug)]
pub struct ColumnDef {
    pub name: String,
    pub ty: String,
    pub nullable: bool,
    pub max_length: Option<u32>,
    pub values: Vec<String>,
    pub default: Option<String>,
    pub check_min: Option<i64>,
    pub check_max: Option<i64>,
    pub resource: Option<String>,
}

#[derive(Clone, Debug)]
pub struct IndexDef {
    pub columns: Vec<String>,
    pub unique: bool,
}

#[derive(Clone, Debug)]
pub enum Operation {
    CreateTable {
        table: String,
        columns: Vec<ColumnDef>,
        indexes: Vec<IndexDef>,
        soft_delete: bool,
    },
    AddColumn {
        table: String,
        column: ColumnDef,
    },
    AddIndex {
        table: String,
        columns: Vec<String>,
        unique: bool,
    },
    DropIndex {
        table: String,
        columns: Vec<String>,
    },
    WidenColumn {
        table: String,
        column: String,
        max_length: Option<u32>,
        values: Vec<String>,
    },
    DropColumn {
        table: String,
        column: String,
    },
    DropTable {
        table: String,
    },
    RenameColumn {
        table: String,
        from: String,
        to: String,
    },
    SetNotNull {
        table: String,
        column: String,
    },
}

impl Operation {
    pub fn destructive(&self) -> bool {
        matches!(
            self,
            Self::DropColumn { .. }
                | Self::DropTable { .. }
                | Self::RenameColumn { .. }
                | Self::SetNotNull { .. }
        )
    }

    pub fn logical_table(&self) -> &str {
        match self {
            Self::CreateTable { table, .. }
            | Self::AddColumn { table, .. }
            | Self::AddIndex { table, .. }
            | Self::DropIndex { table, .. }
            | Self::WidenColumn { table, .. }
            | Self::DropColumn { table, .. }
            | Self::DropTable { table }
            | Self::RenameColumn { table, .. }
            | Self::SetNotNull { table, .. } => table,
        }
    }
}

pub fn logical_name_ok(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase())
        && name.len() <= 36
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

pub fn physical_table(prefix: &str, logical: &str) -> Result<String, String> {
    if !logical_name_ok(logical) {
        return Err(format!("plugin table name {logical} is invalid"));
    }
    if prefix.is_empty()
        || prefix.len() > 20
        || !prefix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err("plugin table prefix is invalid".into());
    }
    let name = format!("plg_{prefix}__{logical}");
    if name.len() > 63 {
        return Err("plugin table name exceeds 63 characters".into());
    }
    Ok(name)
}

/// Plugin id with `.` replaced by `_`, shortened with a hash when longer than 20 characters.
pub fn table_prefix(plugin_id: &str) -> String {
    let raw: String = plugin_id
        .chars()
        .map(|c| if c == '.' { '_' } else { c })
        .collect();
    if raw.len() <= 20 {
        return raw;
    }
    let hash = short_hash(&raw);
    format!("{}_{}", &raw[..11], hash)
}

fn short_hash(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    digest.iter().take(4).map(|b| format!("{b:02x}")).collect()
}

fn fit_ident(name: String) -> String {
    if name.len() <= 63 {
        return name;
    }
    let hash = short_hash(&name);
    format!("{}_{}", &name[..63 - 1 - hash.len()], hash)
}

pub fn render(
    dialect: Dialect,
    prefix: &str,
    operations: &[Operation],
) -> Result<Vec<String>, String> {
    let mut sql = Vec::new();
    for operation in operations {
        sql.extend(render_one(dialect, prefix, operation)?);
    }
    Ok(sql)
}

fn render_one(dialect: Dialect, prefix: &str, operation: &Operation) -> Result<Vec<String>, String> {
    match operation {
        Operation::CreateTable {
            table,
            columns,
            indexes,
            soft_delete,
        } => create_table(dialect, prefix, table, columns, indexes, *soft_delete),
        Operation::AddColumn { table, column } => {
            let physical = physical_table(prefix, table)?;
            Ok(vec![format!(
                "ALTER TABLE {physical} ADD COLUMN {}",
                column_sql(dialect, column)?
            )])
        }
        Operation::AddIndex {
            table,
            columns,
            unique,
        } => {
            let physical = physical_table(prefix, table)?;
            Ok(vec![index_sql(&physical, columns, *unique, false)?])
        }
        Operation::DropIndex { table, columns } => {
            let physical = physical_table(prefix, table)?;
            Ok(vec![format!(
                "DROP INDEX IF EXISTS {}",
                fit_ident(index_name(&physical, columns))
            )])
        }
        Operation::WidenColumn {
            table,
            column,
            max_length,
            values,
        } => widen_column(dialect, prefix, table, column, *max_length, values),
        Operation::DropColumn { table, column } => {
            let physical = physical_table(prefix, table)?;
            ident(column)?;
            Ok(vec![format!(
                "ALTER TABLE {physical} DROP COLUMN {column}"
            )])
        }
        Operation::DropTable { table } => {
            let physical = physical_table(prefix, table)?;
            Ok(vec![format!("DROP TABLE IF EXISTS {physical}")])
        }
        Operation::RenameColumn { table, from, to } => {
            let physical = physical_table(prefix, table)?;
            ident(from)?;
            ident(to)?;
            Ok(vec![format!(
                "ALTER TABLE {physical} RENAME COLUMN {from} TO {to}"
            )])
        }
        Operation::SetNotNull { table, column } => {
            let physical = physical_table(prefix, table)?;
            ident(column)?;
            if dialect == Dialect::Postgres {
                Ok(vec![format!(
                    "ALTER TABLE {physical} ALTER COLUMN {column} SET NOT NULL"
                )])
            } else {
                Err("set_not_null is not available on sqlite".into())
            }
        }
    }
}

fn create_table(
    dialect: Dialect,
    prefix: &str,
    table: &str,
    columns: &[ColumnDef],
    indexes: &[IndexDef],
    soft_delete: bool,
) -> Result<Vec<String>, String> {
    if columns.len() > 50 {
        return Err("plugin table exceeds the column limit".into());
    }
    if indexes.len() > 10 {
        return Err("plugin table exceeds the index limit".into());
    }
    let physical = physical_table(prefix, table)?;
    let (uuid, ts) = match dialect {
        Dialect::Postgres => ("uuid", "timestamptz"),
        Dialect::Sqlite => ("BLOB", "TEXT"),
    };
    let mut cols = vec![
        format!("id {uuid} NOT NULL"),
        format!("store_id {uuid} NOT NULL"),
        format!("created_at {ts} NOT NULL"),
        format!("updated_at {ts} NOT NULL"),
    ];
    if soft_delete {
        cols.push(format!("deleted_at {ts}"));
    }
    for column in columns {
        cols.push(column_sql(dialect, column)?);
    }
    let checks: Vec<ColumnDef> = columns.to_vec();
    cols.push("PRIMARY KEY (store_id, id)".into());
    let mut sql = vec![format!("CREATE TABLE {physical} ({})", cols.join(", "))];
    sql.push(format!(
        "CREATE UNIQUE INDEX {} ON {physical} (store_id, id)",
        fit_ident(format!("{physical}_store_id_id"))
    ));
    for index in indexes {
        sql.push(index_sql(&physical, &index.columns, index.unique, false)?);
    }
    if dialect == Dialect::Postgres {
        for column in &checks {
            sql.extend(check_sql(&physical, column)?);
        }
    }
    if dialect == Dialect::Postgres {
        sql.extend(enable_force_rls_sql(&physical, tenant_predicate()));
        sql.push(format!(
            "GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE {physical} TO ecom_app"
        ));
    }
    Ok(sql)
}

fn column_sql(dialect: Dialect, column: &ColumnDef) -> Result<String, String> {
    ident(&column.name)?;
    if RESERVED.contains(&column.name.as_str()) {
        return Err(format!("column {} is reserved", column.name));
    }
    let ty = sql_type(dialect, &column.ty)?;
    let mut sql = format!("{} {ty}", column.name);
    if !column.nullable {
        sql.push_str(" NOT NULL");
    }
    if let Some(default) = &column.default {
        sql.push_str(" DEFAULT ");
        sql.push_str(&sql_literal(default));
    }
    if let (Some(min), Some(max)) = (column.check_min, column.check_max) {
        sql.push_str(&format!(" CHECK ({} >= {min} AND {} <= {max})", column.name, column.name));
    }
    if dialect == Dialect::Sqlite {
        if let Some(max) = column.max_length {
            sql.push_str(&format!(" CHECK (length({}) <= {max})", column.name));
        }
        if !column.values.is_empty() {
            let list = column
                .values
                .iter()
                .map(|value| sql_literal(value))
                .collect::<Vec<_>>()
                .join(", ");
            sql.push_str(&format!(" CHECK ({} IN ({list}))", column.name));
        }
    }
    Ok(sql)
}

fn check_sql(physical: &str, column: &ColumnDef) -> Result<Vec<String>, String> {
    let mut sql = Vec::new();
    if let Some(max) = column.max_length {
        sql.push(format!(
            "ALTER TABLE {physical} ADD CONSTRAINT {} CHECK (length({}) <= {max})",
            fit_ident(format!("{physical}_{}_len", column.name)),
            column.name
        ));
    }
    if !column.values.is_empty() {
        let list = column
            .values
            .iter()
            .map(|value| sql_literal(value))
            .collect::<Vec<_>>()
            .join(", ");
        sql.push(format!(
            "ALTER TABLE {physical} ADD CONSTRAINT {} CHECK ({} IN ({list}))",
            fit_ident(format!("{physical}_{}_enum", column.name)),
            column.name
        ));
    }
    Ok(sql)
}

fn widen_column(
    dialect: Dialect,
    prefix: &str,
    table: &str,
    column: &str,
    max_length: Option<u32>,
    values: &[String],
) -> Result<Vec<String>, String> {
    ident(column)?;
    if max_length.is_none() && values.is_empty() {
        return Err("widen_column needs a new max length or enum values".into());
    }
    if dialect == Dialect::Sqlite {
        return Err("widen_column is not available on sqlite".into());
    }
    let physical = physical_table(prefix, table)?;
    let mut sql = Vec::new();
    if let Some(max) = max_length {
        if dialect == Dialect::Postgres {
            sql.push(format!(
                "ALTER TABLE {physical} DROP CONSTRAINT IF EXISTS {}",
                fit_ident(format!("{physical}_{column}_len"))
            ));
        }
        sql.push(format!(
            "ALTER TABLE {physical} ADD CONSTRAINT {} CHECK (length({column}) <= {max})",
            fit_ident(format!("{physical}_{column}_len"))
        ));
    }
    if !values.is_empty() {
        if dialect == Dialect::Postgres {
            sql.push(format!(
                "ALTER TABLE {physical} DROP CONSTRAINT IF EXISTS {}",
                fit_ident(format!("{physical}_{column}_enum"))
            ));
        }
        let list = values
            .iter()
            .map(|value| sql_literal(value))
            .collect::<Vec<_>>()
            .join(", ");
        sql.push(format!(
            "ALTER TABLE {physical} ADD CONSTRAINT {} CHECK ({column} IN ({list}))",
            fit_ident(format!("{physical}_{column}_enum"))
        ));
    }
    let _ = dialect;
    Ok(sql)
}

fn sql_type(dialect: Dialect, ty: &str) -> Result<&'static str, String> {
    Ok(match (dialect, ty) {
        (_, "text" | "enum") => match dialect {
            Dialect::Postgres => "text",
            Dialect::Sqlite => "TEXT",
        },
        (Dialect::Postgres, "integer") => "bigint",
        (Dialect::Sqlite, "integer") => "INTEGER",
        (Dialect::Postgres, "decimal") => "numeric(19,4)",
        (Dialect::Sqlite, "decimal") => "INTEGER",
        (Dialect::Postgres, "boolean") => "boolean",
        (Dialect::Sqlite, "boolean") => "INTEGER",
        (Dialect::Postgres, "timestamp") => "timestamptz",
        (Dialect::Sqlite, "timestamp") => "TEXT",
        (Dialect::Postgres, "date") => "date",
        (Dialect::Sqlite, "date") => "TEXT",
        (Dialect::Postgres, "uuid" | "ref" | "foreign") => "uuid",
        (Dialect::Sqlite, "uuid" | "ref" | "foreign") => "BLOB",
        (Dialect::Postgres, "json") => "jsonb",
        (Dialect::Sqlite, "json") => "TEXT",
        (Dialect::Postgres, "bytes") => "bytea",
        (Dialect::Sqlite, "bytes") => "BLOB",
        _ => return Err(format!("unsupported plugin column type {ty}")),
    })
}

fn index_sql(
    physical: &str,
    columns: &[String],
    unique: bool,
    concurrently: bool,
) -> Result<String, String> {
    if columns.is_empty() {
        return Err("plugin index needs a column".into());
    }
    for column in columns {
        ident(column)?;
    }
    let mut cols = vec!["store_id".to_string()];
    cols.extend(columns.iter().cloned());
    let unique = if unique { "UNIQUE " } else { "" };
    let concurrently = if concurrently {
        "CONCURRENTLY IF NOT EXISTS "
    } else {
        ""
    };
    Ok(format!(
        "CREATE {unique}INDEX {concurrently}{} ON {physical} ({})",
        fit_ident(index_name(physical, columns)),
        cols.join(", ")
    ))
}

pub fn concurrent_index_sql(
    prefix: &str,
    table: &str,
    columns: &[String],
    unique: bool,
) -> Result<String, String> {
    let physical = physical_table(prefix, table)?;
    index_sql(&physical, columns, unique, true)
}

pub fn concurrent_index_name(prefix: &str, table: &str, columns: &[String]) -> Result<String, String> {
    let physical = physical_table(prefix, table)?;
    for column in columns {
        ident(column)?;
    }
    Ok(fit_ident(index_name(&physical, columns)))
}

pub fn drop_concurrent_index_sql(name: &str) -> String {
    format!("DROP INDEX CONCURRENTLY IF EXISTS {name}")
}

fn index_name(physical: &str, columns: &[String]) -> String {
    format!("{physical}_{}_idx", columns.join("_"))
}

fn ident(name: &str) -> Result<(), String> {
    if logical_name_ok(name) || name == "id" {
        Ok(())
    } else {
        Err(format!("identifier {name} is invalid"))
    }
}

fn sql_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}
