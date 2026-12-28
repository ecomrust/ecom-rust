use crate::credentials::{dummy_verify, hash_password, verify_password};
use crate::sql::{backend, parse_uuid, uuid_val};
use crate::tokens::AuthKeys;
use ecom_db::Dialect;
use ecom_kernel::{Db, TenantContext};
use sea_orm::{ConnectionTrait, Statement};
use uuid::Uuid;

pub struct CustomerLogin {
    pub access_token: String,
    pub customer_id: Uuid,
}

pub async fn register(
    db: &Db,
    keys: &AuthKeys,
    store_id: Uuid,
    email: &str,
    password: &str,
) -> Result<CustomerLogin, crate::setup::IdentityError> {
    let hash = hash_password(password)
        .map_err(|e| crate::setup::IdentityError::new("validation_error", e))?;
    let ctx = TenantContext::new(store_id, "customer-register");
    let mut tx = db
        .begin(&ctx)
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    let customer_id = ecom_customers_register(&mut tx, email).await?;
    let credential_id = Uuid::now_v7();
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO customer_credentials (id, store_id, customer_id, password_hash, credential_version, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, $4, 1, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO customer_credentials (id, store_id, customer_id, password_hash, credential_version, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 1, datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), credential_id),
                uuid_val(tx.dialect(), store_id),
                uuid_val(tx.dialect(), customer_id),
                hash.into(),
            ],
        ))
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    let session_id = open_session(&mut tx, customer_id, 1).await?;
    let access_token = keys
        .issue_access("store_api", customer_id, session_id, 1, 300)
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e))?;
    tx.commit()
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    Ok(CustomerLogin {
        access_token,
        customer_id,
    })
}

pub async fn login(
    db: &Db,
    keys: &AuthKeys,
    store_id: Uuid,
    email: &str,
    password: &str,
) -> Result<CustomerLogin, crate::setup::IdentityError> {
    let email = email.trim().to_ascii_lowercase();
    let ctx = TenantContext::new(store_id, "customer-login");
    let mut tx = db
        .begin(&ctx)
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    let found = load_login(&tx, &email).await?;
    let Some((customer_id, hash, version)) = found else {
        dummy_verify(password);
        tx.rollback()
            .await
            .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
        return Err(crate::setup::IdentityError::new(
            "invalid_credentials",
            "invalid credentials",
        ));
    };
    if !verify_password(password, &hash) {
        tx.rollback()
            .await
            .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
        return Err(crate::setup::IdentityError::new(
            "invalid_credentials",
            "invalid credentials",
        ));
    }
    let session_id = open_session(&mut tx, customer_id, version).await?;
    let access_token = keys
        .issue_access("store_api", customer_id, session_id, version, 300)
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e))?;
    tx.commit()
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    Ok(CustomerLogin {
        access_token,
        customer_id,
    })
}

pub async fn session_live(
    db: &Db,
    store_id: Uuid,
    customer_id: Uuid,
    session_id: Uuid,
    credential_version: i32,
) -> Result<(), crate::setup::IdentityError> {
    let ctx = TenantContext::new(store_id, format!("customer:{customer_id}"));
    let tx = db
        .begin_read(&ctx)
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT credential_version, revoked_at IS NOT NULL AS revoked FROM customer_sessions \
             WHERE store_id = $1::uuid AND id = $2::uuid AND customer_id = $3::uuid AND expires_at > now()"
        }
        Dialect::Sqlite => {
            "SELECT credential_version, CASE WHEN revoked_at IS NOT NULL THEN 1 ELSE 0 END AS revoked \
             FROM customer_sessions WHERE store_id = ? AND id = ? AND customer_id = ? AND expires_at > datetime('now')"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), store_id),
                uuid_val(tx.dialect(), session_id),
                uuid_val(tx.dialect(), customer_id),
            ],
        ))
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    tx.rollback()
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    let Some(row) = row else {
        return Err(crate::setup::IdentityError::new("invalid_token", "invalid token"));
    };
    let version: i32 = row
        .try_get("", "credential_version")
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    let revoked = row.try_get::<bool>("", "revoked").unwrap_or_else(|_| {
        row.try_get::<i32>("", "revoked").unwrap_or(1) != 0
    });
    if revoked || version != credential_version {
        return Err(crate::setup::IdentityError::new("invalid_token", "invalid token"));
    }
    Ok(())
}

async fn ecom_customers_register(
    tx: &mut ecom_kernel::Tx,
    email: &str,
) -> Result<Uuid, crate::setup::IdentityError> {
    // Identity cannot depend on ecom-customers. Insert the profile row here.
    let email = email.trim().to_ascii_lowercase();
    if email.is_empty() || !email.contains('@') {
        return Err(crate::setup::IdentityError::new(
            "validation_error",
            "email is invalid",
        ));
    }
    let find = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id FROM customers WHERE store_id = $1::uuid AND email = $2"
        }
        Dialect::Sqlite => "SELECT id FROM customers WHERE store_id = ? AND email = ?",
    };
    let existing = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            find,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                email.clone().into(),
            ],
        ))
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    if existing.is_some() {
        return Err(crate::setup::IdentityError::new(
            "validation_error",
            "email is already used",
        ));
    }
    let id = Uuid::now_v7();
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO customers (id, store_id, email, status, total_spent_currency, metadata, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3, 'active', 'USD', '{}'::jsonb, now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO customers (id, store_id, email, status, total_spent_currency, metadata, created_at, updated_at) \
             VALUES (?, ?, ?, 'active', 'USD', '{}', datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), tx.store_id()),
                email.into(),
            ],
        ))
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    Ok(id)
}

async fn load_login(
    tx: &ecom_kernel::Tx,
    email: &str,
) -> Result<Option<(Uuid, String, i32)>, crate::setup::IdentityError> {
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT c.id::text AS id, cred.password_hash, cred.credential_version FROM customers c \
             JOIN customer_credentials cred ON cred.store_id = c.store_id AND cred.customer_id = c.id \
             WHERE c.store_id = $1::uuid AND c.email = $2 AND c.status = 'active'"
        }
        Dialect::Sqlite => {
            "SELECT c.id, cred.password_hash, cred.credential_version FROM customers c \
             JOIN customer_credentials cred ON cred.store_id = c.store_id AND cred.customer_id = c.id \
             WHERE c.store_id = ? AND c.email = ? AND c.status = 'active'"
        }
    };
    let Some(row) = tx
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), tx.store_id()),
                email.to_string().into(),
            ],
        ))
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?
    else {
        return Ok(None);
    };
    let id = parse_uuid(tx.dialect(), &row, "id")
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e))?;
    let hash: String = row
        .try_get("", "password_hash")
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    let version: i32 = row
        .try_get("", "credential_version")
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    Ok(Some((id, hash, version)))
}

async fn open_session(
    tx: &mut ecom_kernel::Tx,
    customer_id: Uuid,
    version: i32,
) -> Result<Uuid, crate::setup::IdentityError> {
    let id = Uuid::now_v7();
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "INSERT INTO customer_sessions (id, store_id, customer_id, provider, credential_version, transport, last_used_at, expires_at, created_at, updated_at) \
             VALUES ($1::uuid, $2::uuid, $3::uuid, 'password', $4, 'body', now(), now() + interval '30 days', now(), now())"
        }
        Dialect::Sqlite => {
            "INSERT INTO customer_sessions (id, store_id, customer_id, provider, credential_version, transport, last_used_at, expires_at, created_at, updated_at) \
             VALUES (?, ?, ?, 'password', ?, 'body', datetime('now'), datetime('now', '+30 days'), datetime('now'), datetime('now'))"
        }
    };
    tx.conn()
        .execute_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), id),
                uuid_val(tx.dialect(), tx.store_id()),
                uuid_val(tx.dialect(), customer_id),
                version.into(),
            ],
        ))
        .await
        .map_err(|e| crate::setup::IdentityError::new("internal_error", e.to_string()))?;
    Ok(id)
}
