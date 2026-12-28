use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Postgres,
    Sqlite,
}

static PROCESS_DIALECT: OnceLock<Dialect> = OnceLock::new();

impl Dialect {
    pub fn from_url(url: &str) -> Result<Self, String> {
        let url = url.trim();
        if url.starts_with("sqlite:") {
            Ok(Self::Sqlite)
        } else if url.starts_with("postgres:") || url.starts_with("postgresql:") {
            Ok(Self::Postgres)
        } else {
            Err(format!("unsupported database URL dialect: {url}"))
        }
    }

    pub fn is_sqlite_url(url: &str) -> bool {
        matches!(Self::from_url(url), Ok(Self::Sqlite))
    }
}

pub fn lock_process_dialect(dialect: Dialect) -> Result<(), String> {
    match PROCESS_DIALECT.get() {
        Some(existing) if *existing != dialect => Err("one process uses one dialect".into()),
        Some(_) => Ok(()),
        None => {
            let _ = PROCESS_DIALECT.set(dialect);
            Ok(())
        }
    }
}

pub fn process_dialect() -> Option<Dialect> {
    PROCESS_DIALECT.get().copied()
}

pub const SQLITE_PRAGMAS: &[&str] = &[
    "PRAGMA journal_mode=WAL;",
    "PRAGMA foreign_keys=ON;",
    "PRAGMA busy_timeout=5000;",
    "PRAGMA synchronous=NORMAL;",
];
