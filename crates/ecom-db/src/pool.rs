use crate::dialect::{Dialect, SQLITE_PRAGMAS, lock_process_dialect};
use sea_orm::{ConnectionTrait, Database, DatabaseBackend, DatabaseConnection, DbErr, Statement};
use sea_orm_migration::MigratorTrait;

#[derive(Debug)]
pub struct DbError(pub String);

impl std::fmt::Display for DbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DbError {}

impl From<DbErr> for DbError {
    fn from(err: DbErr) -> Self {
        Self(err.to_string())
    }
}

impl From<String> for DbError {
    fn from(err: String) -> Self {
        Self(err)
    }
}

#[derive(Clone)]
pub struct Pool {
    conn: DatabaseConnection,
    dialect: Dialect,
    url: String,
}

impl Pool {
    pub fn dialect(&self) -> Dialect {
        self.dialect
    }

    pub fn conn(&self) -> &DatabaseConnection {
        &self.conn
    }

    pub fn url(&self) -> &str {
        &self.url
    }
}

pub async fn connect(url: &str) -> Result<Pool, DbError> {
    let dialect = Dialect::from_url(url)?;
    lock_process_dialect(dialect)?;
    let conn = if dialect == Dialect::Sqlite {
        // Pool connections after the first otherwise keep SQLite's default busy timeout of 0,
        // so a concurrent writer fails immediately with "database is locked".
        let mut opt = sea_orm::ConnectOptions::new(url.to_owned());
        opt.map_sqlx_sqlite_opts(|opts| {
            opts.busy_timeout(std::time::Duration::from_secs(5))
                .journal_mode(sea_orm::sqlx::sqlite::SqliteJournalMode::Wal)
                .synchronous(sea_orm::sqlx::sqlite::SqliteSynchronous::Normal)
                .pragma("foreign_keys", "ON")
        });
        Database::connect(opt).await?
    } else {
        Database::connect(url).await?
    };
    if dialect == Dialect::Sqlite {
        for pragma in SQLITE_PRAGMAS {
            conn.execute_unprepared(pragma).await?;
        }
    }
    Ok(Pool {
        conn,
        dialect,
        url: url.to_owned(),
    })
}

pub async fn migrate(url: &str) -> Result<(), DbError> {
    let pool = connect(url).await?;
    if pool.dialect == Dialect::Postgres {
        require_owner(&pool.conn).await?;
        require_system_membership(&pool.conn).await?;
        advisory_lock(&pool.conn).await?;
    }
    crate::migrations::Migrator::up(&pool.conn, None).await?;
    if pool.dialect == Dialect::Postgres {
        grant_app(&pool.conn).await?;
        advisory_unlock(&pool.conn).await?;
    }
    Ok(())
}

pub async fn require_migrated(pool: &Pool) -> Result<(), DbError> {
    let pending = crate::migrations::Migrator::get_pending_migrations_read_only(&pool.conn).await?;
    if pending.is_empty() {
        Ok(())
    } else {
        Err(DbError("database is not migrated".into()))
    }
}

pub async fn assert_app_role(pool: &Pool) -> Result<(), DbError> {
    if pool.dialect != Dialect::Postgres {
        return Ok(());
    }
    let row = pool
        .conn
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT current_user AS role_name, r.rolsuper, r.rolbypassrls \
             FROM pg_roles r WHERE r.rolname = current_user",
        ))
        .await?
        .ok_or_else(|| DbError("could not read current database role".into()))?;
    let role: String = row.try_get("", "role_name")?;
    let superuser: bool = row.try_get("", "rolsuper")?;
    let bypassrls: bool = row.try_get("", "rolbypassrls")?;
    if role == "ecom_owner" || superuser || bypassrls || role != "ecom_app" {
        return Err(DbError(format!(
            "application must connect as ecom_app without BYPASSRLS; refused role {role}"
        )));
    }
    Ok(())
}

async fn require_system_membership(conn: &DatabaseConnection) -> Result<(), DbError> {
    let row = conn
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT pg_catalog.pg_has_role(current_user, oid, 'MEMBER') AS is_member \
             FROM pg_catalog.pg_roles WHERE rolname = 'ecom_system'",
        ))
        .await?
        .ok_or_else(|| {
            DbError(
                "ecom migrate needs role ecom_system; create it and GRANT ecom_system TO ecom_owner as a superuser"
                    .into(),
            )
        })?;
    let is_member: bool = row.try_get("", "is_member")?;
    if !is_member {
        return Err(DbError(
            "ecom migrate needs GRANT ecom_system TO ecom_owner as a superuser".into(),
        ));
    }
    Ok(())
}

async fn require_owner(conn: &DatabaseConnection) -> Result<(), DbError> {
    let row = conn
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT current_user AS role_name",
        ))
        .await?
        .ok_or_else(|| DbError("could not read current database role".into()))?;
    let role: String = row.try_get("", "role_name")?;
    if role != "ecom_owner" {
        return Err(DbError(format!(
            "ecom migrate must connect as ecom_owner; current role is {role}"
        )));
    }
    Ok(())
}

async fn advisory_lock(conn: &DatabaseConnection) -> Result<(), DbError> {
    conn.execute_unprepared("SELECT pg_advisory_lock(8811002)")
        .await?;
    Ok(())
}

async fn advisory_unlock(conn: &DatabaseConnection) -> Result<(), DbError> {
    conn.execute_unprepared("SELECT pg_advisory_unlock(8811002)")
        .await?;
    Ok(())
}

async fn grant_app(conn: &DatabaseConnection) -> Result<(), DbError> {
    for sql in [
        "GRANT USAGE ON SCHEMA public TO ecom_app",
        "GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO ecom_app",
        "GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO ecom_app",
        "ALTER DEFAULT PRIVILEGES FOR ROLE ecom_owner IN SCHEMA public GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO ecom_app",
        "ALTER DEFAULT PRIVILEGES FOR ROLE ecom_owner IN SCHEMA public GRANT USAGE, SELECT ON SEQUENCES TO ecom_app",
    ] {
        conn.execute_unprepared(sql).await?;
    }
    Ok(())
}
