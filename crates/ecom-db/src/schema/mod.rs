use crate::dialect::Dialect;
use crate::rls::{enable_force_rls_sql, store_predicate, tenant_predicate};
use sea_orm::{ConnectionTrait, DatabaseBackend, DbErr};
use sea_orm_migration::SchemaManager;

pub mod declarative;

#[derive(Clone, Copy)]
pub struct TenantOpts {
    pub deleted_at: bool,
    pub metadata: bool,
}

pub fn dialect_of(manager: &SchemaManager<'_>) -> Dialect {
    match manager.get_database_backend() {
        DatabaseBackend::Sqlite => Dialect::Sqlite,
        _ => Dialect::Postgres,
    }
}

fn uuid_col(d: Dialect, name: &str) -> String {
    match d {
        Dialect::Postgres => format!("{name} uuid"),
        Dialect::Sqlite => format!("{name} BLOB NOT NULL CHECK (length({name}) = 16)"),
    }
}

fn ts_ty(d: Dialect) -> &'static str {
    match d {
        Dialect::Postgres => "timestamptz",
        Dialect::Sqlite => "TEXT",
    }
}

fn json_ty(d: Dialect) -> &'static str {
    match d {
        Dialect::Postgres => "jsonb",
        Dialect::Sqlite => "TEXT",
    }
}

pub fn bool_ty(d: Dialect) -> &'static str {
    match d {
        Dialect::Postgres => "boolean",
        Dialect::Sqlite => "INTEGER",
    }
}

pub async fn exec(manager: &SchemaManager<'_>, sql: &str) -> Result<(), DbErr> {
    manager.get_connection().execute_unprepared(sql).await?;
    Ok(())
}

pub async fn stores_table(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let d = dialect_of(manager);
    let ts = ts_ty(d);
    let json = json_ty(d);
    let id = uuid_col(d, "id");
    exec(
        manager,
        &format!(
            "CREATE TABLE stores (\
                {id} PRIMARY KEY, \
                name TEXT NOT NULL, \
                code TEXT NOT NULL, \
                url TEXT, \
                content_locale TEXT NOT NULL, \
                settings {json} NOT NULL DEFAULT '{{}}', \
                lock_version INTEGER NOT NULL DEFAULT 0, \
                created_at {ts} NOT NULL, \
                updated_at {ts} NOT NULL, \
                deleted_at {ts}, \
                metadata {json} NOT NULL DEFAULT '{{}}'\
            )"
        ),
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX stores_code_live ON stores (code) WHERE deleted_at IS NULL",
    )
    .await?;
    if d == Dialect::Postgres {
        for stmt in enable_force_rls_sql("stores", store_predicate()) {
            exec(manager, &stmt).await?;
        }
    }
    Ok(())
}

pub async fn tenant_table(
    manager: &SchemaManager<'_>,
    name: &str,
    opts: TenantOpts,
    extra_cols: &str,
) -> Result<(), DbErr> {
    let d = dialect_of(manager);
    let ts = ts_ty(d);
    let mut cols = vec![
        uuid_col(d, "id"),
        format!("{} REFERENCES stores(id)", uuid_col(d, "store_id")),
        format!("created_at {ts} NOT NULL"),
        format!("updated_at {ts} NOT NULL"),
    ];
    if opts.deleted_at {
        cols.push(format!("deleted_at {ts}"));
    }
    if opts.metadata {
        cols.push(format!(
            "metadata {} NOT NULL DEFAULT '{{}}'",
            json_ty(d)
        ));
    }
    if !extra_cols.is_empty() {
        cols.push(extra_cols.to_string());
    }
    exec(
        manager,
        &format!(
            "CREATE TABLE {name} ({}, PRIMARY KEY (store_id, id))",
            cols.join(", ")
        ),
    )
    .await?;
    if d == Dialect::Postgres {
        for stmt in enable_force_rls_sql(name, tenant_predicate()) {
            exec(manager, &stmt).await?;
        }
    }
    Ok(())
}

pub async fn tenant_fk(
    manager: &SchemaManager<'_>,
    table: &str,
    column: &str,
    target: &str,
) -> Result<(), DbErr> {
    exec(
        manager,
        &format!("CREATE INDEX {table}_{column}_idx ON {table} (store_id, {column})"),
    )
    .await?;
    let _ = (manager, target);
    Ok(())
}

pub async fn tenant_unique(
    manager: &SchemaManager<'_>,
    table: &str,
    name: &str,
    cols: &str,
    partial: Option<&str>,
) -> Result<(), DbErr> {
    let first = cols.split(',').next().unwrap_or("").trim();
    if first != "store_id" && !first.starts_with("store_id ") && first != "store_id" {
        return Err(DbErr::Custom(format!(
            "tenant unique index {name} must start with store_id"
        )));
    }
    let mut sql = format!("CREATE UNIQUE INDEX {name} ON {table} ({cols})");
    if let Some(pred) = partial {
        sql.push_str(" WHERE ");
        sql.push_str(pred);
    }
    exec(manager, &sql).await
}

pub async fn status(
    manager: &SchemaManager<'_>,
    table: &str,
    col: &str,
    values: &[&str],
) -> Result<(), DbErr> {
    let list = values
        .iter()
        .map(|v| format!("'{v}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let d = dialect_of(manager);
    if d == Dialect::Sqlite {
        // SQLite cannot add a named CHECK after CREATE TABLE without a rebuild.
        let _ = (table, col, list);
        return Ok(());
    }
    exec(
        manager,
        &format!(
            "ALTER TABLE {table} ADD CONSTRAINT {table}_{col}_status CHECK ({col} IN ({list}))"
        ),
    )
    .await
}
