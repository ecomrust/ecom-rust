use ecom_kernel::ports::dto::{EmailRequest, NewCustomer, WorkflowError};
use ecom_kernel::ports::{CustomerPort, Ports};
use ecom_kernel::{Db, TenantContext, Tx};
use serde_json::json;
use uuid::Uuid;

use crate::credentials::{dummy_verify, hash_password, verify_password};
use crate::setup::IdentityError;
use crate::tenant_sql::{self as sql, Res, args, exec, get, one};
use crate::tokens::{AuthKeys, digest_with};

pub const SEND_PASSWORD_RESET: &str = "identity.send_password_reset";
const ACCESS_TTL: i64 = 900;
const SESSION_TTL: i64 = 30 * 86_400;
const REFRESH_TTL: i64 = 14 * 86_400;
const RESET_TTL: i64 = 15 * 60;
const MAX_FAILED_LOGINS: i32 = 5;
const LOCKOUT: i64 = 30 * 60;
const TABLE: &str = "customer_credentials";

pub struct CustomerLogin {
    pub access_token: String,
    pub customer_id: Uuid,
    pub expires_in: i64,
    pub refresh_token: String,
}

fn invalid_credentials() -> IdentityError {
    IdentityError::new("invalid_credentials", "invalid credentials")
}

fn invalid_refresh() -> IdentityError {
    IdentityError::new("invalid_refresh_token", "refresh token is invalid")
}

fn invalid_reset() -> IdentityError {
    IdentityError::new("invalid_reset_token", "reset token is invalid")
}

fn workflow(err: WorkflowError) -> IdentityError {
    match err.field {
        Some(field) => IdentityError::new(err.code, format!("{field} {}", err.message)),
        None => IdentityError::new(err.code, err.message),
    }
}

fn hashed(password: &str) -> Res<String> {
    hash_password(password).map_err(|e| IdentityError::new("validation_error", e))
}

async fn write(db: &Db, store_id: Uuid, actor: &str) -> Res<Tx> {
    sql::write(db, &TenantContext::new(store_id, actor), TABLE).await
}

/// Lock an active customer, or `None` when it is gone.
async fn lock_customer(tx: &mut Tx, customers: &dyn CustomerPort, id: Uuid) -> Res<bool> {
    match customers.lock(tx, id).await {
        Ok(_) => Ok(true),
        Err(err) if err.code == "not_found" => Ok(false),
        Err(err) => Err(workflow(err)),
    }
}

pub async fn register(
    db: &Db,
    keys: &AuthKeys,
    customers: &dyn CustomerPort,
    store_id: Uuid,
    input: NewCustomer,
    password: &str,
) -> Res<CustomerLogin> {
    let hash = hashed(password)?;
    let mut tx = write(db, store_id, "customer-register").await?;
    let customer_id = customers.register(&mut tx, input).await.map_err(workflow)?;
    exec(
        &tx,
        "INSERT INTO customer_credentials (id, store_id, customer_id, password_hash, credential_version, last_login_at, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, 1, now(), now(), now())",
        args![Uuid::now_v7(), customer_id, hash],
    )
    .await?;
    let login = open_session(&tx, keys, customer_id, 1).await?;
    sql::commit(tx).await?;
    Ok(login)
}

struct Credentials {
    hash: Option<String>,
    version: i32,
    locked: bool,
}

async fn credentials(tx: &Tx, customer: Uuid) -> Res<Option<Credentials>> {
    let row = one(
        tx,
        "SELECT password_hash, credential_version, \
         CASE WHEN locked_until IS NOT NULL AND locked_until > now() THEN 1 ELSE 0 END AS locked \
         FROM customer_credentials WHERE store_id = $1 AND customer_id = $2",
        args![customer],
    )
    .await?;
    row.map(|r| {
        Ok(Credentials {
            hash: get(&r, "password_hash")?,
            version: get(&r, "credential_version")?,
            locked: get::<i32>(&r, "locked")? == 1,
        })
    })
    .transpose()
}

pub async fn login(
    db: &Db,
    keys: &AuthKeys,
    customers: &dyn CustomerPort,
    store_id: Uuid,
    email: &str,
    password: &str,
) -> Res<CustomerLogin> {
    let ctx = TenantContext::new(store_id, "customer-login");
    let tx = db.begin_read(&ctx).await.map_err(sql::internal)?;
    let found = match customers.find_by_email(&tx, email).await.map_err(workflow)? {
        Some(c) => credentials(&tx, c.id).await?.map(|cred| (c.id, c.email, cred)),
        None => None,
    };
    sql::commit(tx).await?;
    let Some((customer_id, email, cred)) = found else {
        dummy_verify(password);
        return Err(invalid_credentials());
    };
    let Some(hash) = cred.hash.as_deref() else {
        dummy_verify(password);
        return Err(invalid_credentials());
    };
    let ok = verify_password(password, hash);
    if cred.locked {
        return Err(invalid_credentials());
    }
    if !ok {
        let tx = write(db, store_id, "customer-login").await?;
        exec(
            &tx,
            "UPDATE customer_credentials SET failed_attempts = failed_attempts + 1, \
             locked_until = CASE WHEN failed_attempts + 1 >= $3 THEN $4 ELSE locked_until END, updated_at = now() \
             WHERE store_id = $1 AND customer_id = $2 AND credential_version = $5",
            args![customer_id, MAX_FAILED_LOGINS, sql::unix_now() + LOCKOUT, cred.version],
        )
        .await?;
        sql::commit(tx).await?;
        return Err(invalid_credentials());
    }
    let mut tx = write(db, store_id, "customer-login").await?;
    match customers.lock(&mut tx, customer_id).await {
        // An email change while the password was checked ends this sign-in too.
        Ok(current) if current.email == email => {}
        Ok(_) => return Err(invalid_credentials()),
        Err(err) if err.code == "not_found" => return Err(invalid_credentials()),
        Err(err) => return Err(workflow(err)),
    }
    let reset = exec(
        &tx,
        "UPDATE customer_credentials SET failed_attempts = 0, locked_until = NULL, last_login_at = now(), updated_at = now() \
         WHERE store_id = $1 AND customer_id = $2 AND credential_version = $3 \
         AND (locked_until IS NULL OR locked_until <= now())",
        args![customer_id, cred.version],
    )
    .await?;
    if reset == 0 {
        return Err(invalid_credentials());
    }
    let login = open_session(&tx, keys, customer_id, cred.version).await?;
    sql::commit(tx).await?;
    Ok(login)
}

pub async fn session_live(
    db: &Db,
    store_id: Uuid,
    customer_id: Uuid,
    session_id: Uuid,
    credential_version: i32,
) -> Res<()> {
    let ctx = TenantContext::new(store_id, format!("customer:{customer_id}"));
    let tx = db.begin_read(&ctx).await.map_err(sql::internal)?;
    let row = one(
        &tx,
        "SELECT credential_version FROM customer_sessions WHERE store_id = $1 AND id = $2 AND customer_id = $3 \
         AND revoked_at IS NULL AND expires_at > now()",
        args![session_id, customer_id],
    )
    .await?;
    sql::commit(tx).await?;
    match row {
        Some(r) if get::<i32>(&r, "credential_version")? == credential_version => Ok(()),
        _ => Err(IdentityError::new("invalid_token", "invalid token")),
    }
}

async fn open_session(tx: &Tx, keys: &AuthKeys, customer_id: Uuid, version: i32) -> Res<CustomerLogin> {
    let id = Uuid::now_v7();
    exec(
        tx,
        "INSERT INTO customer_sessions (id, store_id, customer_id, provider, credential_version, transport, last_used_at, expires_at, created_at, updated_at) \
         VALUES ($2, $1, $3, 'password', $4, 'body', now(), $5, now(), now())",
        args![id, customer_id, version, sql::unix_now() + SESSION_TTL],
    )
    .await?;
    issue(tx, keys, customer_id, id, version, Uuid::now_v7()).await
}

/// Insert refresh token `token_id` for the session and sign an access token.
async fn issue(tx: &Tx, keys: &AuthKeys, customer_id: Uuid, session: Uuid, version: i32, token_id: Uuid) -> Res<CustomerLogin> {
    let refresh_token = AuthKeys::random_token("rt_");
    exec(
        tx,
        "INSERT INTO customer_refresh_tokens (id, store_id, session_id, token_digest, expires_at, created_at, updated_at) \
         SELECT $2, store_id, id, $3, CASE WHEN expires_at < $4 THEN expires_at ELSE $4 END, now(), now() \
         FROM customer_sessions WHERE store_id = $1 AND id = $5",
        args![token_id, keys.digest(&refresh_token), sql::unix_now() + REFRESH_TTL, session],
    )
    .await?;
    let access_token = keys
        .issue_access("store_api", customer_id, session, version, ACCESS_TTL)
        .map_err(sql::internal)?;
    Ok(CustomerLogin { access_token, customer_id, expires_in: ACCESS_TTL, refresh_token })
}

/// The refresh token's id, session, and customer.
async fn token_session(tx: &Tx, keys: &AuthKeys, token: &str) -> Res<Option<(Uuid, Uuid, Uuid)>> {
    let row = one(
        tx,
        "SELECT r.id, r.session_id, s.customer_id FROM customer_refresh_tokens r \
         JOIN customer_sessions s ON s.store_id = r.store_id AND s.id = r.session_id \
         WHERE r.store_id = $1 AND r.token_digest = $2",
        args![keys.digest(token)],
    )
    .await?;
    row.map(|r| Ok((sql::id(tx, &r, "id")?, sql::id(tx, &r, "session_id")?, sql::id(tx, &r, "customer_id")?)))
        .transpose()
}

async fn revoke(tx: &Tx, session: Uuid, reason: &str) -> Res<()> {
    exec(
        tx,
        "UPDATE customer_sessions SET revoked_at = now(), revoke_reason = $3, updated_at = now() \
         WHERE store_id = $1 AND id = $2 AND revoked_at IS NULL",
        args![session, reason],
    )
    .await?;
    Ok(())
}

/// End every session and pending reset of a customer the caller has locked.
pub async fn revoke_all(tx: &Tx, customer: Uuid, reason: &str) -> Res<()> {
    exec(
        tx,
        "UPDATE customer_sessions SET revoked_at = now(), revoke_reason = $3, updated_at = now() \
         WHERE store_id = $1 AND customer_id = $2 AND revoked_at IS NULL",
        args![customer, reason],
    )
    .await?;
    exec(
        tx,
        "UPDATE customer_password_reset_tokens SET consumed_at = now(), updated_at = now() \
         WHERE store_id = $1 AND customer_id = $2 AND consumed_at IS NULL",
        args![customer],
    )
    .await?;
    Ok(())
}

/// Rotates a refresh token. Reuse of a consumed token revokes its session.
pub async fn refresh(db: &Db, keys: &AuthKeys, customers: &dyn CustomerPort, store_id: Uuid, token: &str) -> Res<CustomerLogin> {
    let mut tx = write(db, store_id, "customer-refresh").await?;
    let (token_id, session, customer_id) = token_session(&tx, keys, token).await?.ok_or_else(invalid_refresh)?;
    if !lock_customer(&mut tx, customers, customer_id).await? {
        return Err(invalid_refresh());
    }
    // Read after the lock so a concurrent rotation or logout is visible.
    let row = one(
        &tx,
        "SELECT s.credential_version AS session_cv, c.credential_version AS customer_cv, \
         CASE WHEN r.consumed_at IS NULL THEN 0 ELSE 1 END AS consumed, \
         CASE WHEN r.expires_at > now() THEN 1 ELSE 0 END AS fresh \
         FROM customer_refresh_tokens r \
         JOIN customer_sessions s ON s.store_id = r.store_id AND s.id = r.session_id \
         JOIN customer_credentials c ON c.store_id = s.store_id AND c.customer_id = s.customer_id \
         WHERE r.store_id = $1 AND r.id = $2 AND s.revoked_at IS NULL AND s.expires_at > now()",
        args![token_id],
    )
    .await?
    .ok_or_else(invalid_refresh)?;
    let version: i32 = get(&row, "session_cv")?;
    let refused = if get::<i32>(&row, "consumed")? == 1 {
        Some("reuse_detected")
    } else if get::<i32>(&row, "customer_cv")? != version {
        Some("password_changed")
    } else {
        None
    };
    if let Some(reason) = refused {
        revoke(&tx, session, reason).await?;
        sql::commit(tx).await?;
        return Err(invalid_refresh());
    }
    if get::<i32>(&row, "fresh")? == 0 {
        return Err(invalid_refresh());
    }
    let next = Uuid::now_v7();
    let consumed = exec(
        &tx,
        "UPDATE customer_refresh_tokens SET consumed_at = now(), replaced_by_id = $3, updated_at = now() \
         WHERE store_id = $1 AND id = $2 AND consumed_at IS NULL",
        args![token_id, next],
    )
    .await?;
    if consumed != 1 {
        return Err(invalid_refresh());
    }
    exec(&tx, "UPDATE customer_sessions SET last_used_at = now(), updated_at = now() WHERE store_id = $1 AND id = $2", args![session]).await?;
    let login = issue(&tx, keys, customer_id, session, version, next).await?;
    sql::commit(tx).await?;
    Ok(login)
}

/// Revokes the session behind a refresh token, or a bearer token without one.
/// Unknown tokens are ignored.
pub async fn logout(db: &Db, keys: &AuthKeys, customers: &dyn CustomerPort, store_id: Uuid, refresh_token: Option<&str>, bearer: Option<&str>) -> Res<()> {
    let mut tx = write(db, store_id, "customer-logout").await?;
    let found = match (refresh_token, bearer) {
        (Some(token), _) => token_session(&tx, keys, token).await?.map(|(_, s, c)| (s, c)),
        (None, Some(token)) => keys.verify_access(token, "store_api").ok().map(|c| (c.sid, c.sub)),
        (None, None) => None,
    };
    let Some((session, customer_id)) = found else { return Ok(()) };
    if !lock_customer(&mut tx, customers, customer_id).await? {
        return Ok(());
    }
    revoke(&tx, session, "logout").await?;
    sql::commit(tx).await
}

/// Queue a reset email for `email`. The job decides whether the account exists.
pub async fn request_reset(db: &Db, store_id: Uuid, email: &str) -> Res<()> {
    let email = email.trim().to_ascii_lowercase();
    if email.is_empty() || email.len() > 254 || email.chars().any(char::is_control) {
        return Ok(());
    }
    let mut tx = write(db, store_id, "customer-reset").await?;
    tx.enqueue(SEND_PASSWORD_RESET, &json!({"email": email}).to_string()).await.map_err(sql::internal)?;
    sql::commit(tx).await
}

/// Mint a fresh reset token and email it. Each retry of `request` replaces the previous token.
pub async fn send_reset(db: &Db, ports: &Ports, tenant: &TenantContext, request: Uuid, email: &str) -> Res<()> {
    let pepper = ports
        .token_pepper
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or_else(|| sql::internal("token pepper is not configured"))?;
    let dedupe = format!("customer.password_reset:{request}");
    let mut tx = sql::write(db, tenant, TABLE).await?;
    let Some(customer) = ports.customer.find_by_email(&tx, email).await.map_err(workflow)? else {
        return Ok(());
    };
    if !lock_customer(&mut tx, &*ports.customer, customer.id).await? {
        return Ok(());
    }
    // The address may have changed while waiting for the lock.
    if ports.customer.customer(&tx, customer.id).await.map_err(workflow)?.email != customer.email {
        return Ok(());
    }
    if ports.email.settled(&tx, &dedupe).await.map_err(workflow)? {
        return Ok(());
    }
    // A newer request, or a reset already used, supersedes this one.
    let superseded = one(
        &tx,
        "SELECT id FROM customer_password_reset_tokens WHERE store_id = $1 AND customer_id = $2 \
         AND (request_id > $3 OR (request_id = $3 AND consumed_at IS NOT NULL)) LIMIT 1",
        args![customer.id, request],
    )
    .await?;
    if superseded.is_some() {
        return Ok(());
    }
    if let Some(at) = request.get_timestamp().map(|t| t.to_unix().0 as i64) {
        let changed = one(
            &tx,
            "SELECT id FROM customer_credentials WHERE store_id = $1 AND customer_id = $2 AND password_changed_at > $3",
            args![customer.id, at + 1],
        )
        .await?;
        if changed.is_some() {
            return Ok(());
        }
    }
    let Some(base) = storefront(&tx).await? else {
        return Err(IdentityError::new("storefront_url_missing", "the store has no storefront_url"));
    };
    let token = AuthKeys::random_token("");
    exec(&tx, "DELETE FROM customer_password_reset_tokens WHERE store_id = $1 AND customer_id = $2", args![customer.id]).await?;
    exec(
        &tx,
        "INSERT INTO customer_password_reset_tokens (id, store_id, customer_id, request_id, token_digest, expires_at, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, $5, $6, now(), now())",
        args![Uuid::now_v7(), customer.id, request, digest_with(&pepper, &token), sql::unix_now() + RESET_TTL],
    )
    .await?;
    sql::commit(tx).await?;

    let mut secrets = serde_json::Map::new();
    secrets.insert("reset_url".into(), format!("{base}/account/reset-password?token={token}").into());
    ports
        .email
        .send(
            tenant,
            EmailRequest {
                key: "customer.password_reset".into(),
                subject_type: "customer",
                subject_id: customer.id,
                to: Some(vec![customer.email]),
                dedupe_key: dedupe,
                secrets,
                force: true,
                ..Default::default()
            },
        )
        .await
        .map_err(workflow)?;
    Ok(())
}

async fn storefront(tx: &Tx) -> Res<Option<String>> {
    let web = |raw: String| {
        let raw = raw.trim().trim_end_matches('/').to_string();
        (raw.starts_with("https://") || raw.starts_with("http://")).then_some(raw)
    };
    let settings = ecom_stores::load_admin_store(tx).await.map_err(workflow)?;
    if let Some(url) = settings.storefront_url.and_then(web) {
        return Ok(Some(url));
    }
    for row in sql::all(tx, "SELECT origin FROM allowed_origins WHERE store_id = $1 ORDER BY id", vec![]).await? {
        if let Some(url) = web(get(&row, "origin")?) {
            return Ok(Some(url));
        }
    }
    Ok(None)
}

/// Set a new password with a reset token, end every other session, and sign in.
pub async fn complete_reset(
    db: &Db,
    keys: &AuthKeys,
    customers: &dyn CustomerPort,
    store_id: Uuid,
    token: &str,
    password: &str,
) -> Res<CustomerLogin> {
    let hash = hashed(password)?;
    let mut tx = write(db, store_id, "customer-reset").await?;
    let row = one(
        &tx,
        "SELECT id, customer_id FROM customer_password_reset_tokens WHERE store_id = $1 AND token_digest = $2",
        args![keys.digest(token)],
    )
    .await?
    .ok_or_else(invalid_reset)?;
    let (token_id, customer_id) = (sql::id(&tx, &row, "id")?, sql::id(&tx, &row, "customer_id")?);
    if !lock_customer(&mut tx, customers, customer_id).await? {
        return Err(invalid_reset());
    }
    let consumed = exec(
        &tx,
        "UPDATE customer_password_reset_tokens SET consumed_at = now(), updated_at = now() \
         WHERE store_id = $1 AND id = $2 AND consumed_at IS NULL AND expires_at > now()",
        args![token_id],
    )
    .await?;
    if consumed != 1 {
        return Err(invalid_reset());
    }
    let version = match credentials(&tx, customer_id).await? {
        Some(cred) => {
            exec(
                &tx,
                "UPDATE customer_credentials SET password_hash = $3, password_changed_at = now(), credential_version = $4, \
                 failed_attempts = 0, locked_until = NULL, last_login_at = now(), updated_at = now() \
                 WHERE store_id = $1 AND customer_id = $2",
                args![customer_id, hash, cred.version + 1],
            )
            .await?;
            cred.version + 1
        }
        // Customers staff created claim their account through a reset.
        None => {
            exec(
                &tx,
                "INSERT INTO customer_credentials (id, store_id, customer_id, password_hash, password_changed_at, credential_version, last_login_at, created_at, updated_at) \
                 VALUES ($2, $1, $3, $4, now(), 1, now(), now(), now())",
                args![Uuid::now_v7(), customer_id, hash],
            )
            .await?;
            1
        }
    };
    revoke_all(&tx, customer_id, "password_changed").await?;
    tx.emit("customer.password_changed", &json!({"customer_id": customer_id}).to_string())
        .await
        .map_err(sql::internal)?;
    let login = open_session(&tx, keys, customer_id, version).await?;
    sql::commit(tx).await?;
    Ok(login)
}

/// Remove the credentials, sessions, and tokens of a customer deleted in `tx`.
pub async fn erase(tx: &Tx, customer: Uuid) -> Res<()> {
    exec(
        tx,
        "DELETE FROM customer_refresh_tokens WHERE store_id = $1 AND session_id IN \
         (SELECT id FROM customer_sessions WHERE store_id = $1 AND customer_id = $2)",
        args![customer],
    )
    .await?;
    for table in ["customer_sessions", "customer_password_reset_tokens", "customer_credentials"] {
        exec(tx, &format!("DELETE FROM {table} WHERE store_id = $1 AND customer_id = $2"), args![customer]).await?;
    }
    Ok(())
}
