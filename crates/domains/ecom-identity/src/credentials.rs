use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::{Algorithm, Argon2, Params, Version};
use sea_orm::ConnectionTrait;
use std::sync::OnceLock;

const MEMORY_KIB: u32 = 19 * 1024;
const ITERATIONS: u32 = 2;
const PARALLELISM: u32 = 1;
const MIN_PASSWORD: usize = 10;
const MAX_PASSWORD: usize = 128;

fn hasher() -> Argon2<'static> {
    let params = Params::new(MEMORY_KIB, ITERATIONS, PARALLELISM, None).expect("argon2 params");
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

pub fn validate_password(password: &str) -> Result<(), String> {
    let len = password.chars().count();
    if len < MIN_PASSWORD || len > MAX_PASSWORD {
        return Err("password must be 10 to 128 characters".into());
    }
    Ok(())
}

pub fn hash_password(password: &str) -> Result<String, String> {
    validate_password(password)?;
    hasher()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| e.to_string())
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    hasher()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

const MAX_FAILED_LOGINS: i32 = 5;

fn invalid_credentials() -> crate::setup::IdentityError {
    crate::setup::IdentityError::new("invalid_credentials", "invalid credentials")
}

pub async fn login(
    db: &ecom_kernel::Db,
    keys: &crate::tokens::AuthKeys,
    email: &str,
    password: &str,
) -> Result<LoginResult, crate::setup::IdentityError> {
    let email = email.trim().to_ascii_lowercase();
    let loaded = load_user(db, &email).await?;
    let Some(user) = loaded else {
        dummy_verify(password);
        return Err(invalid_credentials());
    };
    let password_ok = match user.password_hash.as_deref() {
        Some(hash) => verify_password(password, hash),
        None => {
            dummy_verify(password);
            false
        }
    };
    if user.locked || user.status != "active" || !password_ok {
        if !password_ok && !user.locked {
            record_failure(db, user.id).await?;
        }
        return Err(invalid_credentials());
    }

    if !crate::sellers::has_store_role(db, user.id).await? {
        return Err(invalid_credentials());
    }

    let mut tx = db
        .begin_global()
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    lock_and_reset_user(&tx, user.id, user.credential_version).await?;
    let session_id = uuid::Uuid::now_v7();
    insert_session_for(&tx, session_id, user.id, user.credential_version, "admin").await?;
    let refresh_token = crate::tokens::AuthKeys::random_token("rt_");
    insert_refresh_for(&tx, keys, session_id, &refresh_token).await?;
    tx.emit(
        "session.created",
        &format!(
            "{{\"user_id\":\"{}\",\"session_id\":\"{session_id}\"}}",
            user.id
        ),
    )
    .await
    .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    let access_token = keys
        .issue_access(
            "admin_api",
            user.id,
            session_id,
            user.credential_version,
            300,
        )
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e))?;
    tx.commit()
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    Ok(LoginResult {
        access_token,
        refresh_token,
        user_id: user.id,
        session_id,
    })
}

struct LoadedUser {
    id: uuid::Uuid,
    password_hash: Option<String>,
    status: String,
    credential_version: i32,
    locked: bool,
}

async fn load_user(
    db: &ecom_kernel::Db,
    email: &str,
) -> Result<Option<LoadedUser>, crate::setup::IdentityError> {
    let tx = db
        .begin_global()
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT id::text AS id, password_hash, status, credential_version, \
             (locked_until IS NOT NULL AND locked_until > now()) AS locked \
             FROM users WHERE email = $1 AND deleted_at IS NULL"
        }
        ecom_db::Dialect::Sqlite => {
            "SELECT id, password_hash, status, credential_version, \
             CASE WHEN locked_until IS NOT NULL AND locked_until > datetime('now') THEN 1 ELSE 0 END AS locked \
             FROM users WHERE email = ? AND deleted_at IS NULL"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            crate::sql::backend(tx.dialect()),
            sql,
            [email.to_string().into()],
        ))
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    tx.rollback()
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    let Some(row) = row else {
        return Ok(None);
    };
    let locked = match tx_locked(&row) {
        Ok(v) => v,
        Err(e) => return Err(crate::setup::IdentityError::new("internal_error", e)),
    };
    Ok(Some(LoadedUser {
        id: crate::sql::parse_uuid(db.pool().dialect(), &row, "id")
            .map_err(|e| crate::setup::IdentityError::new("internal_error", e))?,
        password_hash: row.try_get("", "password_hash").ok(),
        status: row
            .try_get("", "status")
            .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?,
        credential_version: row
            .try_get("", "credential_version")
            .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?,
        locked,
    }))
}

fn tx_locked(row: &sea_orm::QueryResult) -> Result<bool, String> {
    if let Ok(v) = row.try_get::<bool>("", "locked") {
        return Ok(v);
    }
    let n: i32 = row.try_get("", "locked").map_err(|e| e.to_string())?;
    Ok(n != 0)
}

pub(crate) async fn record_failure_for(
    db: &ecom_kernel::Db,
    user_id: uuid::Uuid,
) -> Result<(), crate::setup::IdentityError> {
    record_failure(db, user_id).await
}

async fn record_failure(
    db: &ecom_kernel::Db,
    user_id: uuid::Uuid,
) -> Result<(), crate::setup::IdentityError> {
    let tx = db
        .begin_global()
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "UPDATE users SET failed_attempts = failed_attempts + 1, \
             locked_until = CASE WHEN failed_attempts + 1 >= $2 THEN now() + interval '30 minutes' ELSE locked_until END, \
             updated_at = now() WHERE id = $1::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "UPDATE users SET failed_attempts = failed_attempts + 1, \
             locked_until = CASE WHEN failed_attempts + 1 >= ? THEN datetime('now', '+30 minutes') ELSE locked_until END, \
             updated_at = datetime('now') WHERE id = ?"
        }
    };
    let values = match tx.dialect() {
        ecom_db::Dialect::Postgres => vec![
            crate::sql::uuid_val(tx.dialect(), user_id),
            MAX_FAILED_LOGINS.into(),
        ],
        ecom_db::Dialect::Sqlite => vec![
            MAX_FAILED_LOGINS.into(),
            crate::sql::uuid_val(tx.dialect(), user_id),
        ],
    };
    tx.conn()
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            crate::sql::backend(tx.dialect()),
            sql,
            values,
        ))
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    tx.commit()
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    Ok(())
}

pub(crate) async fn lock_and_reset_user_for(
    tx: &ecom_kernel::GlobalTx,
    user_id: uuid::Uuid,
    credential_version: i32,
) -> Result<(), crate::setup::IdentityError> {
    lock_and_reset_user(tx, user_id, credential_version).await
}

async fn lock_and_reset_user(
    tx: &ecom_kernel::GlobalTx,
    user_id: uuid::Uuid,
    credential_version: i32,
) -> Result<(), crate::setup::IdentityError> {
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "SELECT credential_version FROM users WHERE id = $1::uuid FOR UPDATE"
        }
        ecom_db::Dialect::Sqlite => "SELECT credential_version FROM users WHERE id = ?",
    };
    let row = tx
        .conn()
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            crate::sql::backend(tx.dialect()),
            sql,
            [crate::sql::uuid_val(tx.dialect(), user_id)],
        ))
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?
        .ok_or_else(invalid_credentials)?;
    let current: i32 = row
        .try_get("", "credential_version")
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    if current != credential_version {
        return Err(invalid_credentials());
    }
    let reset = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "UPDATE users SET failed_attempts = 0, locked_until = NULL, updated_at = now() WHERE id = $1::uuid"
        }
        ecom_db::Dialect::Sqlite => {
            "UPDATE users SET failed_attempts = 0, locked_until = NULL, updated_at = datetime('now') WHERE id = ?"
        }
    };
    tx.conn()
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            crate::sql::backend(tx.dialect()),
            reset,
            [crate::sql::uuid_val(tx.dialect(), user_id)],
        ))
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    Ok(())
}

pub(crate) async fn insert_session_for(
    tx: &ecom_kernel::GlobalTx,
    session_id: uuid::Uuid,
    user_id: uuid::Uuid,
    credential_version: i32,
    audience: &str,
) -> Result<(), crate::setup::IdentityError> {
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO sessions (id, user_id, audience, provider, credential_version, transport, last_used_at, expires_at, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $4, 'password', $3, 'cookie', now(), now() + interval '30 days', now(), now())"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO sessions (id, user_id, audience, provider, credential_version, transport, last_used_at, expires_at, created_at, updated_at) \
             VALUES (?, ?, ?, 'password', ?, 'cookie', datetime('now'), datetime('now', '+30 days'), datetime('now'), datetime('now'))"
        }
    };
    let values = match tx.dialect() {
        ecom_db::Dialect::Postgres => vec![
            crate::sql::uuid_val(tx.dialect(), session_id),
            crate::sql::uuid_val(tx.dialect(), user_id),
            credential_version.into(),
            audience.to_string().into(),
        ],
        ecom_db::Dialect::Sqlite => vec![
            crate::sql::uuid_val(tx.dialect(), session_id),
            crate::sql::uuid_val(tx.dialect(), user_id),
            audience.to_string().into(),
            credential_version.into(),
        ],
    };
    tx.conn()
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            crate::sql::backend(tx.dialect()),
            sql,
            values,
        ))
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    Ok(())
}

pub(crate) async fn insert_refresh_for(
    tx: &ecom_kernel::GlobalTx,
    keys: &crate::tokens::AuthKeys,
    session_id: uuid::Uuid,
    refresh: &str,
) -> Result<(), crate::setup::IdentityError> {
    insert_login_refresh(tx, keys, session_id, refresh).await
}

async fn insert_login_refresh(
    tx: &ecom_kernel::GlobalTx,
    keys: &crate::tokens::AuthKeys,
    session_id: uuid::Uuid,
    refresh: &str,
) -> Result<(), crate::setup::IdentityError> {
    let id = uuid::Uuid::now_v7();
    let digest = keys.digest(refresh);
    let sql = match tx.dialect() {
        ecom_db::Dialect::Postgres => {
            "INSERT INTO refresh_tokens (id, session_id, token_digest, expires_at, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3, now() + interval '14 days', now(), now())"
        }
        ecom_db::Dialect::Sqlite => {
            "INSERT INTO refresh_tokens (id, session_id, token_digest, expires_at, created_at, updated_at) \
             VALUES (?, ?, ?, datetime('now', '+14 days'), datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            crate::sql::backend(tx.dialect()),
            sql,
            [
                crate::sql::uuid_val(tx.dialect(), id),
                crate::sql::uuid_val(tx.dialect(), session_id),
                digest.into(),
            ],
        ))
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    Ok(())
}

#[derive(Debug)]
pub struct LoginResult {
    pub access_token: String,
    pub refresh_token: String,
    pub user_id: uuid::Uuid,
    pub session_id: uuid::Uuid,
}

/// Keep unknown-email timing close to a real verify.
pub fn dummy_verify(password: &str) {
    static DUMMY: OnceLock<String> = OnceLock::new();
    let hash = DUMMY.get_or_init(|| {
        hash_password("dummy-password-value").unwrap_or_else(|_| {
            "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHQ$aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                .into()
        })
    });
    let _ = verify_password(password, hash);
}
