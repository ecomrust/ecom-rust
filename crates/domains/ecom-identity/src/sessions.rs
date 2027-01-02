use ecom_db::Dialect;
use ecom_kernel::{Db, GlobalTx};
use sea_orm::{ConnectionTrait, QueryResult, Statement, Value};
use uuid::Uuid;

use crate::credentials::LoginResult;
use crate::setup::IdentityError;
use crate::sql::{backend, parse_uuid, uuid_val};
use crate::tokens::AuthKeys;

fn internal(err: impl std::fmt::Display) -> IdentityError {
    IdentityError::new("internal_error", err.to_string())
}

fn statement(tx: &GlobalTx, postgres: &str, sqlite: &str, values: Vec<Value>) -> Statement {
    let sql = match tx.dialect() {
        Dialect::Postgres => postgres,
        Dialect::Sqlite => sqlite,
    };
    Statement::from_sql_and_values(backend(tx.dialect()), sql, values)
}

async fn one(
    tx: &GlobalTx,
    postgres: &str,
    sqlite: &str,
    values: Vec<Value>,
) -> Result<Option<QueryResult>, IdentityError> {
    tx.conn()
        .query_one_raw(statement(tx, postgres, sqlite, values))
        .await
        .map_err(internal)
}

fn get<T: sea_orm::TryGetable>(row: &QueryResult, col: &str) -> Result<T, IdentityError> {
    row.try_get("", col).map_err(internal)
}

#[derive(Debug, Clone)]
pub struct Account {
    pub id: Uuid,
    pub email: String,
    pub first_name: String,
    pub last_name: String,
    pub stores: Vec<Uuid>,
}

/// The staff profile and the stores where the user holds a role.
pub async fn account(db: &Db, user_id: Uuid) -> Result<Account, IdentityError> {
    let tx = db.begin_global().await.map_err(internal)?;
    let row = one(
        &tx,
        "SELECT email, first_name, last_name FROM users WHERE id = $1::uuid AND deleted_at IS NULL",
        "SELECT email, first_name, last_name FROM users WHERE id = ? AND deleted_at IS NULL",
        vec![uuid_val(tx.dialect(), user_id)],
    )
    .await?
    .ok_or_else(|| IdentityError::new("invalid_token", "account was not found"))?;
    let mut stores = ecom_db::system::list_user_stores(tx.conn(), tx.dialect(), user_id)
        .await
        .map_err(internal)?;
    stores.sort();
    tx.rollback().await.map_err(internal)?;
    Ok(Account {
        id: user_id,
        email: get(&row, "email")?,
        first_name: get::<Option<String>>(&row, "first_name")?.unwrap_or_default(),
        last_name: get::<Option<String>>(&row, "last_name")?.unwrap_or_default(),
        stores,
    })
}

async fn exec(
    tx: &GlobalTx,
    postgres: &str,
    sqlite: &str,
    values: Vec<Value>,
) -> Result<u64, IdentityError> {
    let done = tx
        .conn()
        .execute_raw(statement(tx, postgres, sqlite, values))
        .await
        .map_err(internal)?;
    Ok(done.rows_affected())
}

fn uuid(tx: &GlobalTx, row: &QueryResult, col: &str) -> Result<Uuid, IdentityError> {
    parse_uuid(tx.dialect(), row, col).map_err(internal)
}

fn invalid_refresh() -> IdentityError {
    IdentityError::new("invalid_refresh_token", "refresh token is invalid")
}

/// Opens a transaction that will serialize session changes on SQLite.
async fn begin_write(db: &Db) -> Result<GlobalTx, IdentityError> {
    let tx = db.begin_global().await.map_err(internal)?;
    if tx.dialect() == Dialect::Sqlite {
        // SQLite cannot upgrade a transaction that has already read.
        let lock = "UPDATE sessions SET id = id WHERE 0";
        exec(&tx, lock, lock, vec![]).await?;
    }
    Ok(tx)
}

async fn lock_session(tx: &GlobalTx, session_id: Uuid) -> Result<(), IdentityError> {
    exec(
        tx,
        "SELECT id FROM sessions WHERE id = $1::uuid FOR UPDATE",
        "UPDATE sessions SET updated_at = updated_at WHERE id = ?",
        vec![uuid_val(tx.dialect(), session_id)],
    )
    .await?;
    Ok(())
}

async fn peek_refresh_user(
    db: &Db,
    keys: &AuthKeys,
    token: &str,
    audience: &str,
) -> Result<Uuid, IdentityError> {
    let tx = db.begin_global().await.map_err(internal)?;
    let row = one(
        &tx,
        "SELECT s.user_id::text AS user_id FROM refresh_tokens r \
         JOIN sessions s ON s.id = r.session_id \
         WHERE r.token_digest = $1 AND s.audience = $2",
        "SELECT s.user_id FROM refresh_tokens r \
         JOIN sessions s ON s.id = r.session_id \
         WHERE r.token_digest = ? AND s.audience = ?",
        vec![keys.digest(token).into(), audience.to_string().into()],
    )
    .await?
    .ok_or_else(invalid_refresh)?;
    let user_id = uuid(&tx, &row, "user_id")?;
    tx.rollback().await.map_err(internal)?;
    Ok(user_id)
}

async fn token_session(
    tx: &GlobalTx,
    digest: &[u8],
) -> Result<Option<(Uuid, Uuid)>, IdentityError> {
    let row = one(
        tx,
        "SELECT id::text AS id, session_id::text AS session_id FROM refresh_tokens WHERE token_digest = $1",
        "SELECT id, session_id FROM refresh_tokens WHERE token_digest = ?",
        vec![digest.to_vec().into()],
    )
    .await?;
    row.map(|row| Ok((uuid(tx, &row, "id")?, uuid(tx, &row, "session_id")?)))
        .transpose()
}

async fn revoke(
    tx: &mut GlobalTx,
    session_id: Uuid,
    reason: &str,
    audience: &str,
) -> Result<(), IdentityError> {
    let revoked = exec(
        tx,
        "UPDATE sessions SET revoked_at = clock_timestamp(), updated_at = clock_timestamp() \
         WHERE id = $1::uuid AND revoked_at IS NULL AND audience = $2",
        "UPDATE sessions SET revoked_at = datetime('now'), updated_at = datetime('now') \
         WHERE id = ? AND revoked_at IS NULL AND audience = ?",
        vec![
            uuid_val(tx.dialect(), session_id),
            audience.to_string().into(),
        ],
    )
    .await?;
    if revoked > 0 {
        let payload = serde_json::json!({ "session_id": session_id, "reason": reason });
        tx.emit("session.revoked", &payload.to_string())
            .await
            .map_err(internal)?;
    }
    Ok(())
}

async fn revoke_and_fail<T>(
    mut tx: GlobalTx,
    session_id: Uuid,
    reason: &str,
    audience: &str,
) -> Result<T, IdentityError> {
    revoke(&mut tx, session_id, reason, audience).await?;
    tx.commit().await.map_err(internal)?;
    Err(invalid_refresh())
}

/// Rotates a cookie refresh token. Reuse of a consumed token revokes the session.
pub async fn refresh(db: &Db, keys: &AuthKeys, token: &str) -> Result<LoginResult, IdentityError> {
    refresh_for(db, keys, token, "admin").await
}

pub async fn refresh_seller(
    db: &Db,
    keys: &AuthKeys,
    token: &str,
) -> Result<LoginResult, IdentityError> {
    refresh_for(db, keys, token, "seller").await
}

async fn refresh_for(
    db: &Db,
    keys: &AuthKeys,
    token: &str,
    audience: &str,
) -> Result<LoginResult, IdentityError> {
    // Membership reads open tenant transactions. Do that before the SQLite write lock.
    let peeked = peek_refresh_user(db, keys, token, audience).await?;
    let eligible = if audience == "seller" {
        !crate::sellers::seller_memberships(db, peeked)
            .await?
            .is_empty()
    } else {
        crate::sellers::has_store_role(db, peeked).await?
    };

    let tx = begin_write(db).await?;
    let d = tx.dialect();
    let (token_id, session_id) = token_session(&tx, &keys.digest(token))
        .await?
        .ok_or_else(invalid_refresh)?;
    lock_session(&tx, session_id).await?;

    // Read after the lock so a concurrent rotation or logout is visible.
    let row = one(
        &tx,
        "SELECT s.user_id::text AS user_id, s.credential_version AS session_cv, \
         u.credential_version AS user_cv, \
         CASE WHEN u.status = 'active' AND u.deleted_at IS NULL THEN 1 ELSE 0 END AS active, \
         CASE WHEN r.consumed_at IS NULL THEN 0 \
              WHEN r.consumed_at > clock_timestamp() - interval '10 seconds' THEN 1 \
              ELSE 2 END AS consumed \
         FROM refresh_tokens r JOIN sessions s ON s.id = r.session_id \
         JOIN users u ON u.id = s.user_id \
         WHERE r.id = $1::uuid AND s.audience = $2 AND s.transport = 'cookie' \
         AND s.revoked_at IS NULL AND s.expires_at > clock_timestamp() \
         AND r.expires_at > clock_timestamp()",
        "SELECT s.user_id, s.credential_version AS session_cv, \
         u.credential_version AS user_cv, \
         CASE WHEN u.status = 'active' AND u.deleted_at IS NULL THEN 1 ELSE 0 END AS active, \
         CASE WHEN r.consumed_at IS NULL THEN 0 \
              WHEN r.consumed_at > datetime('now', '-10 seconds') THEN 1 \
              ELSE 2 END AS consumed \
         FROM refresh_tokens r JOIN sessions s ON s.id = r.session_id \
         JOIN users u ON u.id = s.user_id \
         WHERE r.id = ? AND s.audience = ? AND s.transport = 'cookie' \
         AND s.revoked_at IS NULL AND s.expires_at > datetime('now') \
         AND r.expires_at > datetime('now')",
        vec![uuid_val(d, token_id), audience.to_string().into()],
    )
    .await?
    .ok_or_else(invalid_refresh)?;

    match get::<i32>(&row, "consumed")? {
        0 => {}
        1 => {
            return Err(IdentityError::new(
                "refresh_in_progress",
                "refresh is already in progress",
            ));
        }
        _ => return revoke_and_fail(tx, session_id, "reuse_detected", audience).await,
    }

    let user_id = uuid(&tx, &row, "user_id")?;
    let credential_version: i32 = get(&row, "session_cv")?;
    if get::<i32>(&row, "active")? == 0 {
        return revoke_and_fail(tx, session_id, "deactivated", audience).await;
    }
    if get::<i32>(&row, "user_cv")? != credential_version {
        return revoke_and_fail(tx, session_id, "password_changed", audience).await;
    }
    if user_id != peeked || !eligible {
        return revoke_and_fail(tx, session_id, "membership_lost", audience).await;
    }

    let next_id = Uuid::now_v7();
    let consumed = exec(
        &tx,
        "UPDATE refresh_tokens SET consumed_at = clock_timestamp(), replaced_by_id = $1::uuid, \
         updated_at = clock_timestamp() WHERE id = $2::uuid AND consumed_at IS NULL",
        "UPDATE refresh_tokens SET consumed_at = datetime('now'), replaced_by_id = ?, \
         updated_at = datetime('now') WHERE id = ? AND consumed_at IS NULL",
        vec![uuid_val(d, next_id), uuid_val(d, token_id)],
    )
    .await?;
    if consumed != 1 {
        return Err(IdentityError::new(
            "refresh_in_progress",
            "refresh is already in progress",
        ));
    }
    let refresh_token = AuthKeys::random_token("rt_");
    exec(
        &tx,
        "INSERT INTO refresh_tokens (id, session_id, token_digest, expires_at, created_at, updated_at) \
         SELECT $1::uuid, s.id, $2::bytea, \
         LEAST(clock_timestamp() + interval '14 days', s.expires_at), now(), now() \
         FROM sessions s WHERE s.id = $3::uuid",
        "INSERT INTO refresh_tokens (id, session_id, token_digest, expires_at, created_at, updated_at) \
         SELECT ?, s.id, ?, min(datetime('now', '+14 days'), s.expires_at), \
         datetime('now'), datetime('now') FROM sessions s WHERE s.id = ?",
        vec![
            uuid_val(d, next_id),
            keys.digest(&refresh_token).into(),
            uuid_val(d, session_id),
        ],
    )
    .await?;
    exec(
        &tx,
        "UPDATE sessions SET last_used_at = clock_timestamp(), updated_at = clock_timestamp() \
         WHERE id = $1::uuid",
        "UPDATE sessions SET last_used_at = datetime('now'), updated_at = datetime('now') \
         WHERE id = ?",
        vec![uuid_val(d, session_id)],
    )
    .await?;
    let token_audience = if audience == "seller" {
        "seller_api"
    } else {
        "admin_api"
    };
    let access_token = keys
        .issue_access(token_audience, user_id, session_id, credential_version, 300)
        .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    Ok(LoginResult {
        access_token,
        refresh_token,
        user_id,
        session_id,
    })
}

/// Revokes the session behind a refresh token, or a bearer token without one.
/// Unknown tokens are ignored.
pub async fn logout(
    db: &Db,
    keys: &AuthKeys,
    refresh_token: Option<&str>,
    bearer_token: Option<&str>,
) -> Result<(), IdentityError> {
    logout_for(db, keys, refresh_token, bearer_token, "admin").await
}

pub async fn logout_seller(
    db: &Db,
    keys: &AuthKeys,
    refresh_token: Option<&str>,
    bearer_token: Option<&str>,
) -> Result<(), IdentityError> {
    logout_for(db, keys, refresh_token, bearer_token, "seller").await
}

async fn logout_for(
    db: &Db,
    keys: &AuthKeys,
    refresh_token: Option<&str>,
    bearer_token: Option<&str>,
    audience: &str,
) -> Result<(), IdentityError> {
    let mut tx = begin_write(db).await?;
    let token_audience = if audience == "seller" {
        "seller_api"
    } else {
        "admin_api"
    };
    let session_id = match (refresh_token, bearer_token) {
        (Some(token), _) => token_session(&tx, &keys.digest(token))
            .await?
            .map(|(_, session_id)| session_id),
        (None, Some(token)) => keys
            .verify_access(token, token_audience)
            .ok()
            .map(|claims| claims.sid),
        (None, None) => None,
    };
    let Some(session_id) = session_id else {
        return Ok(());
    };
    lock_session(&tx, session_id).await?;
    revoke(&mut tx, session_id, "logout", audience).await?;
    tx.commit().await.map_err(internal)
}
