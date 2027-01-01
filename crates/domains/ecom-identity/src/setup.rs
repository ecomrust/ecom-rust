use crate::credentials::hash_password;
use crate::sql::{backend, parse_uuid, uuid_val};
use crate::tokens::AuthKeys;
use ecom_db::system::user_count;
use ecom_db::Dialect;
use ecom_kernel::{Db, TenantContext};
use ecom_stores::{create_store, NewStore};
use sea_orm::{ConnectionTrait, Statement};
use uuid::Uuid;

const SETUP_LOCK: i64 = 8811006;

#[derive(Debug)]
pub struct IdentityError {
    pub code: &'static str,
    pub message: String,
}

impl IdentityError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for IdentityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for IdentityError {}

#[derive(Clone)]
pub struct SetupInput {
    pub setup_token: String,
    pub email: String,
    pub password: String,
    pub first_name: String,
    pub last_name: String,
    pub store_name: String,
    pub country_code: String,
}

#[derive(Debug)]
pub struct SetupResult {
    pub user_id: Uuid,
    pub store_id: Uuid,
    pub channel_id: Uuid,
    pub market_id: Uuid,
    pub publishable_key: String,
    pub access_token: String,
    pub refresh_token: String,
    pub session_id: Uuid,
}

/// True until the first user exists.
pub async fn setup_required(db: &Db) -> Result<bool, IdentityError> {
    let users = user_count(db.pool().conn(), db.pool().dialect())
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    Ok(users == 0)
}

async fn lock_setup(tx: &ecom_kernel::GlobalTx) -> Result<(), IdentityError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => format!("SELECT pg_advisory_xact_lock({SETUP_LOCK})"),
        // A write first, because SQLite cannot upgrade a transaction that has already read.
        Dialect::Sqlite => "UPDATE setup_tokens SET status = status WHERE 0".into(),
    };
    tx.conn()
        .execute_unprepared(&sql)
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    Ok(())
}

pub async fn issue_setup_token(db: &Db, keys: &AuthKeys) -> Result<String, IdentityError> {
    let tx = db
        .begin_global()
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    lock_setup(&tx).await?;
    if user_count(tx.conn(), tx.dialect())
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?
        > 0
    {
        return Err(IdentityError::new(
            "setup_unavailable",
            "setup is no longer available",
        ));
    }
    let token = AuthKeys::random_token("st_");
    let digest = keys.digest(&token);
    let id = Uuid::now_v7();
    match tx.dialect() {
        Dialect::Postgres => {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend(tx.dialect()),
                    "UPDATE setup_tokens SET status = 'revoked', updated_at = now() WHERE status = 'pending'",
                    [],
                ))
                .await
                .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend(tx.dialect()),
                    "INSERT INTO setup_tokens (id, token_digest, status, expires_at, created_at, updated_at) \
                     VALUES ($1::uuid, $2, 'pending', now() + interval '24 hours', now(), now())",
                    [uuid_val(tx.dialect(), id), digest.into()],
                ))
                .await
                .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
        }
        Dialect::Sqlite => {
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend(tx.dialect()),
                    "UPDATE setup_tokens SET status = 'revoked', updated_at = datetime('now') WHERE status = 'pending'",
                    [],
                ))
                .await
                .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
            tx.conn()
                .execute_raw(Statement::from_sql_and_values(
                    backend(tx.dialect()),
                    "INSERT INTO setup_tokens (id, token_digest, status, expires_at, created_at, updated_at) \
                     VALUES (?, ?, 'pending', datetime('now', '+1 day'), datetime('now'), datetime('now'))",
                    [uuid_val(tx.dialect(), id), digest.into()],
                ))
                .await
                .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
        }
    }
    tx.commit()
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    Ok(token)
}

pub async fn consume_setup(
    db: &Db,
    keys: &AuthKeys,
    input: SetupInput,
) -> Result<SetupResult, IdentityError> {
    let email = input.email.trim().to_ascii_lowercase();
    if email.is_empty() || !email.contains('@') {
        return Err(IdentityError::new("validation_error", "email is required"));
    }
    for (field, value) in [
        ("first_name", &input.first_name),
        ("last_name", &input.last_name),
        ("store_name", &input.store_name),
    ] {
        if value.trim().is_empty() {
            return Err(IdentityError::new(
                "validation_error",
                format!("{field} is required"),
            ));
        }
    }
    let country = ecom_types::geo::find_country(&input.country_code)
        .ok_or_else(|| IdentityError::new("validation_error", "unknown country_code"))?;
    let password_hash = hash_password(&input.password)
        .map_err(|e| IdentityError::new("validation_error", e))?;
    let digest = keys.digest(&input.setup_token);

    let global = db
        .begin_global()
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    lock_setup(&global).await?;

    if user_count(global.conn(), global.dialect())
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?
        > 0
    {
        return Err(IdentityError::new(
            "setup_unavailable",
            "setup is no longer available",
        ));
    }

    let token_id = lock_setup_token(&global, &digest).await?;
    let user_id = Uuid::now_v7();
    insert_user(
        &global,
        user_id,
        &email,
        &password_hash,
        input.first_name.trim(),
        input.last_name.trim(),
    )
    .await?;

    let store_id = Uuid::now_v7();
    let ctx = TenantContext::new(store_id, format!("user:{user_id}"));
    let mut tx = global
        .into_tenant(&ctx)
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    let created = create_store(
        &mut tx,
        NewStore {
            id: store_id,
            name: input.store_name,
            country_code: country.code.into(),
            currency: None,
            locale: None,
        },
    )
    .await
    .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    ecom_inventory::ensure_default_location(&mut tx)
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    seed_checkout_defaults(&tx).await?;

    let role_id = Uuid::now_v7();
    seed_admin_role(&tx, role_id).await?;
    assign_role(&tx, role_id, user_id).await?;
    let publishable_key = AuthKeys::random_token("pk_");
    insert_publishable_key(&tx, keys, created.channel_id, &publishable_key).await?;

    consume_token(&tx, token_id, user_id, store_id).await?;
    tx.emit(
        "setup.completed",
        &format!("{{\"user_id\":\"{user_id}\",\"store_id\":\"{store_id}\"}}"),
    )
    .await
    .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;

    let session_id = Uuid::now_v7();
    insert_session_on_tenant(&tx, session_id, user_id).await?;
    let refresh = AuthKeys::random_token("rt_");
    insert_refresh_on_tenant(&tx, keys, session_id, &refresh).await?;
    let access_token = keys
        .issue_access("admin_api", user_id, session_id, 1, 300)
        .map_err(|e| IdentityError::new("internal_error", e))?;

    tx.commit()
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;

    Ok(SetupResult {
        user_id,
        store_id,
        channel_id: created.channel_id,
        market_id: created.market_id,
        publishable_key,
        access_token,
        refresh_token: refresh,
        session_id,
    })
}

async fn lock_setup_token(
    tx: &ecom_kernel::GlobalTx,
    digest: &[u8],
) -> Result<Uuid, IdentityError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id::text AS id FROM setup_tokens \
             WHERE token_digest = $1 AND status = 'pending' AND expires_at > now() FOR UPDATE"
        }
        Dialect::Sqlite => {
            "SELECT id FROM setup_tokens \
             WHERE token_digest = ? AND status = 'pending' AND expires_at > datetime('now')"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [digest.to_vec().into()],
        ))
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    let Some(row) = row else {
        return Err(IdentityError::new(
            "setup_unavailable",
            "setup is no longer available",
        ));
    };
    parse_uuid(tx.dialect(), &row, "id").map_err(|e| IdentityError::new("internal_error", e))
}

async fn insert_user(
    tx: &ecom_kernel::GlobalTx,
    user_id: Uuid,
    email: &str,
    password_hash: &str,
    first_name: &str,
    last_name: &str,
) -> Result<(), IdentityError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO users (id, email, password_hash, first_name, last_name, status, failed_attempts, credential_version, created_at, updated_at) \
             VALUES ($1::uuid, $2, $3, $4, $5, 'active', 0, 1, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO users (id, email, password_hash, first_name, last_name, status, failed_attempts, credential_version, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, 'active', 0, 1, datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), user_id),
                email.to_string().into(),
                password_hash.to_string().into(),
                first_name.to_string().into(),
                last_name.to_string().into(),
            ],
        ))
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    Ok(())
}

async fn seed_checkout_defaults(tx: &ecom_kernel::Tx) -> Result<(), IdentityError> {
    let delivery_id = Uuid::now_v7();
    let delivery = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO delivery_methods (id, store_id, name, code, active, storefront_visible, is_default, metadata, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, 'Standard', 'standard', TRUE, TRUE, TRUE, '{}'::jsonb, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO delivery_methods (id, store_id, name, code, active, storefront_visible, is_default, metadata, created_at, updated_at) \
             VALUES (?, ?, 'Standard', 'standard', 1, 1, 1, '{}', datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            delivery,
            [
                uuid_val(tx.dialect(), delivery_id),
                uuid_val(tx.dialect(), tx.store_id()),
            ],
        ))
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    let payment_id = Uuid::now_v7();
    let payment = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO payment_methods (id, store_id, name, description, provider, provider_config, active, storefront_visible, position, metadata, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, 'Pay later', 'You will not be charged now. The store records this order as awaiting payment.', 'ecom.payments', '{}'::jsonb, TRUE, TRUE, 0, '{}'::jsonb, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO payment_methods (id, store_id, name, description, provider, provider_config, active, storefront_visible, position, metadata, created_at, updated_at) \
             VALUES (?, ?, 'Pay later', 'You will not be charged now. The store records this order as awaiting payment.', 'ecom.payments', '{}', 1, 1, 0, '{}', datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            payment,
            [
                uuid_val(tx.dialect(), payment_id),
                uuid_val(tx.dialect(), tx.store_id()),
            ],
        ))
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    Ok(())
}

async fn seed_admin_role(tx: &ecom_kernel::Tx, role_id: Uuid) -> Result<(), IdentityError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO roles (id, store_id, audience, name, permissions, is_owner, mutable, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, 'store', 'admin', $3::jsonb, true, false, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO roles (id, store_id, audience, name, permissions, is_owner, mutable, created_at, updated_at) \
             VALUES (?, ?, 'store', 'admin', ?, 1, 0, datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), role_id),
                uuid_val(tx.dialect(), tx.store_id()),
                serde_json::to_string(ecom_kernel::permissions::FOUNDATION_ADMIN_KEYS)
                    .unwrap_or_else(|_| "[]".into())
                    .into(),
            ],
        ))
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    Ok(())
}

async fn assign_role(
    tx: &ecom_kernel::Tx,
    role_id: Uuid,
    user_id: Uuid,
) -> Result<(), IdentityError> {
    let id = Uuid::now_v7();
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO role_assignments (id, store_id, role_id, user_id, granted_by_type, granted_by_id, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, $4::uuid, 'system', NULL, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO role_assignments (id, store_id, role_id, user_id, granted_by_type, granted_by_id, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 'system', NULL, datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), role_id),
                uuid_val(tx.dialect(), user_id),
            ],
        ))
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    Ok(())
}

async fn insert_publishable_key(
    tx: &ecom_kernel::Tx,
    keys: &AuthKeys,
    channel_id: Uuid,
    plaintext: &str,
) -> Result<(), IdentityError> {
    let id = Uuid::now_v7();
    let digest = keys.digest(plaintext);
    let prefix: String = plaintext.chars().take(12).collect();
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO api_keys (id, store_id, name, kind, token_digest, token_prefix, public_token, scopes, channel_id, server_side, status, created_by_type, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, 'Default', 'publishable', $3, $4, $5, '[]'::jsonb, $6::uuid, false, 'active', 'system', now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO api_keys (id, store_id, name, kind, token_digest, token_prefix, public_token, scopes, channel_id, server_side, status, created_by_type, created_at, updated_at) \
             VALUES (?, ?, 'Default', 'publishable', ?, ?, ?, '[]', ?, 0, 'active', 'system', datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), tx.store_id()),
                digest.into(),
                prefix.into(),
                plaintext.to_string().into(),
                uuid_val(tx.dialect(), channel_id),
            ],
        ))
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    Ok(())
}

async fn consume_token(
    tx: &ecom_kernel::Tx,
    token_id: Uuid,
    user_id: Uuid,
    store_id: Uuid,
) -> Result<(), IdentityError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "UPDATE setup_tokens SET status = 'consumed', consumed_at = now(), consumed_by_user_id = $1::uuid, created_store_id = $2::uuid, updated_at = now() WHERE id = $3::uuid"
        }
        Dialect::Sqlite => {
            "UPDATE setup_tokens SET status = 'consumed', consumed_at = datetime('now'), consumed_by_user_id = ?, created_store_id = ?, updated_at = datetime('now') WHERE id = ?"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), user_id),
                uuid_val(tx.dialect(), store_id),
                uuid_val(tx.dialect(), token_id),
            ],
        ))
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    Ok(())
}

async fn insert_session_on_tenant(
    tx: &ecom_kernel::Tx,
    session_id: Uuid,
    user_id: Uuid,
) -> Result<(), IdentityError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO sessions (id, user_id, audience, provider, credential_version, transport, last_used_at, expires_at, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, 'admin', 'password', 1, 'cookie', now(), now() + interval '30 days', now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO sessions (id, user_id, audience, provider, credential_version, transport, last_used_at, expires_at, created_at, updated_at) \
             VALUES (?, ?, 'admin', 'password', 1, 'cookie', datetime('now'), datetime('now', '+30 days'), datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), session_id),
                uuid_val(tx.dialect(), user_id),
            ],
        ))
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    Ok(())
}

async fn insert_refresh_on_tenant(
    tx: &ecom_kernel::Tx,
    keys: &AuthKeys,
    session_id: Uuid,
    refresh: &str,
) -> Result<(), IdentityError> {
    let id = Uuid::now_v7();
    let digest = keys.digest(refresh);
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO refresh_tokens (id, session_id, token_digest, expires_at, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3, now() + interval '14 days', now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO refresh_tokens (id, session_id, token_digest, expires_at, created_at, updated_at) \
             VALUES (?, ?, ?, datetime('now', '+14 days'), datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), session_id),
                digest.into(),
            ],
        ))
        .await
        .map_err(|e| IdentityError::new("internal_error", e.to_string()))?;
    Ok(())
}
