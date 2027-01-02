//! Seller roles, invitations, and seller-audience sign-in.
//!
//! Later marketplace workflows call these functions directly. There is no identity port.

use ecom_db::Dialect;
use ecom_kernel::ports::SellerPort;
use ecom_kernel::{Db, TenantContext, Tx};
use sea_orm::{ConnectionTrait, QueryResult};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::credentials::{LoginResult, dummy_verify, hash_password, verify_password};
use crate::setup::IdentityError;
use crate::sql::{backend, parse_uuid, uuid_val};
use crate::tenant_sql::{self, args};
use crate::tokens::AuthKeys;

const MEMBER_KEYS: &[&str] = &[
    "read_dashboard",
    "read_seller_profile",
    "write_products",
    "write_orders",
    "write_fulfillments",
    "write_stock",
    "write_media",
];

const INVITE_TTL_SECS: i64 = 14 * 24 * 60 * 60;

#[derive(Clone, Debug)]
pub struct SellerMembership {
    pub store_id: Uuid,
    pub seller_id: Uuid,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct SellerInvitation {
    pub id: Uuid,
    pub store_id: Uuid,
    pub seller_id: Uuid,
    pub role_id: Uuid,
    pub email: String,
    pub token: String,
}

fn internal(err: impl std::fmt::Display) -> IdentityError {
    IdentityError::new("internal_error", err.to_string())
}

fn digest_token(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

fn flag(_dialect: Dialect, row: &QueryResult, col: &str) -> Result<bool, IdentityError> {
    if let Ok(value) = row.try_get::<bool>("", col) {
        return Ok(value);
    }
    let n: i32 = row.try_get("", col).map_err(internal)?;
    Ok(n != 0)
}

/// Idempotent `admin` and `member` roles for one seller.
pub async fn seed_seller_roles(tx: &mut Tx, seller: Uuid) -> Result<(), IdentityError> {
    tenant_sql::begin_write(tx, "roles").await?;
    ensure_role(tx, seller, "admin", true, &[]).await?;
    ensure_role(tx, seller, "member", false, MEMBER_KEYS).await?;
    Ok(())
}

async fn ensure_role(
    tx: &Tx,
    seller: Uuid,
    name: &str,
    owner: bool,
    keys: &[&str],
) -> Result<Uuid, IdentityError> {
    if let Some(id) = role_id(tx, seller, name).await? {
        return Ok(id);
    }
    let id = Uuid::now_v7();
    let permissions = serde_json::json!(keys);
    let (owner_sql, mutable_sql) = match tx.dialect() {
        Dialect::Postgres => (if owner { "true" } else { "false" }, "false"),
        Dialect::Sqlite => (if owner { "1" } else { "0" }, "0"),
    };
    tenant_sql::exec(
        tx,
        &format!(
            "INSERT INTO roles (id, store_id, audience, seller_id, name, permissions, is_owner, mutable, created_at, updated_at) \
             VALUES ($2, $1, 'seller', $3, $4, $5, {owner_sql}, {mutable_sql}, now(), now())"
        ),
        args![id, seller, name, &permissions],
    )
    .await?;
    Ok(id)
}

async fn role_id(tx: &Tx, seller: Uuid, name: &str) -> Result<Option<Uuid>, IdentityError> {
    let row = tenant_sql::one(
        tx,
        "SELECT id FROM roles WHERE store_id = $1 AND seller_id = $2 AND audience = 'seller' AND lower(name) = lower($3)",
        args![seller, name],
    )
    .await?;
    row.map(|row| tenant_sql::id(tx, &row, "id")).transpose()
}

/// Owner role for a seller, seeding the pair when missing.
pub async fn seller_owner_role(tx: &mut Tx, seller: Uuid) -> Result<Uuid, IdentityError> {
    seed_seller_roles(tx, seller).await?;
    role_id(tx, seller, "admin")
        .await?
        .ok_or_else(|| IdentityError::new("invalid_role", "seller owner role is missing"))
}

pub async fn invite_seller_member(
    tx: &mut Tx,
    seller: Uuid,
    email: &str,
    role: Uuid,
) -> Result<SellerInvitation, IdentityError> {
    tenant_sql::begin_write(tx, "invitations").await?;
    let email = email.trim().to_ascii_lowercase();
    if email.is_empty() || !email.contains('@') {
        return Err(IdentityError::new("validation_error", "email is required"));
    }
    let seller_row = tenant_sql::one(
        tx,
        "SELECT id FROM sellers WHERE store_id = $1 AND id = $2 AND deleted_at IS NULL",
        args![seller],
    )
    .await?;
    if seller_row.is_none() {
        return Err(IdentityError::new("not_found", "seller was not found"));
    }
    let role_row = tenant_sql::one(
        tx,
        "SELECT id FROM roles WHERE store_id = $1 AND id = $2 AND audience = 'seller' AND seller_id = $3",
        args![role, seller],
    )
    .await?;
    if role_row.is_none() {
        return Err(IdentityError::new(
            "invalid_role",
            "role does not belong to this seller",
        ));
    }
    if already_member_email(tx, seller, &email).await? {
        return Err(IdentityError::new(
            "already_member",
            "email is already a member",
        ));
    }
    let pending = tenant_sql::one(
        tx,
        "SELECT id FROM invitations WHERE store_id = $1 AND audience = 'seller' AND seller_id = $2 \
         AND lower(email) = $3 AND status = 'pending'",
        args![seller, email.as_str()],
    )
    .await?;
    if pending.is_some() {
        return Err(IdentityError::new(
            "already_member",
            "email already has a pending invitation",
        ));
    }
    let id = Uuid::now_v7();
    let token = AuthKeys::random_token("si_");
    let expires = tenant_sql::unix_now() + INVITE_TTL_SECS;
    tenant_sql::exec(
        tx,
        "INSERT INTO invitations (id, store_id, audience, seller_id, role_id, email, token_digest, status, expires_at, inviter_type, send_count, created_at, updated_at) \
         VALUES ($2, $1, 'seller', $3, $4, $5, $6, 'pending', $7, 'system', 1, now(), now())",
        args![id, seller, role, email.as_str(), digest_token(&token), expires],
    )
    .await?;
    Ok(SellerInvitation {
        id,
        store_id: tx.store_id(),
        seller_id: seller,
        role_id: role,
        email,
        token,
    })
}

async fn already_member_email(tx: &Tx, seller: Uuid, email: &str) -> Result<bool, IdentityError> {
    let row = tenant_sql::one(
        tx,
        "SELECT 1 AS hit FROM role_assignments a \
         JOIN roles r ON r.store_id = a.store_id AND r.id = a.role_id \
         JOIN users u ON u.id = a.user_id \
         WHERE a.store_id = $1 AND r.audience = 'seller' AND r.seller_id = $2 AND u.email = $3 AND u.deleted_at IS NULL \
         LIMIT 1",
        args![seller, email],
    )
    .await?;
    Ok(row.is_some())
}

/// Deletes assignments, revokes pending invitations, and deletes the seller's roles.
pub async fn remove_seller_access(tx: &mut Tx, seller: Uuid) -> Result<(), IdentityError> {
    tenant_sql::begin_write(tx, "roles").await?;
    tenant_sql::exec(
        tx,
        "DELETE FROM role_assignments WHERE store_id = $1 AND role_id IN (\
           SELECT id FROM roles WHERE store_id = $1 AND audience = 'seller' AND seller_id = $2)",
        args![seller],
    )
    .await?;
    tenant_sql::exec(
        tx,
        "UPDATE invitations SET status = 'revoked', updated_at = now() \
         WHERE store_id = $1 AND audience = 'seller' AND seller_id = $2 AND status = 'pending'",
        args![seller],
    )
    .await?;
    tenant_sql::exec(
        tx,
        "DELETE FROM roles WHERE store_id = $1 AND audience = 'seller' AND seller_id = $2",
        args![seller],
    )
    .await?;
    Ok(())
}

pub async fn lookup_seller_invitation(
    db: &Db,
    token: &str,
) -> Result<SellerInvitation, IdentityError> {
    let found = find_invitation(db, token).await?;
    Ok(SellerInvitation {
        id: found.id,
        store_id: found.store_id,
        seller_id: found.seller_id,
        role_id: found.role_id,
        email: found.email,
        token: token.to_string(),
    })
}

struct FoundInvitation {
    id: Uuid,
    store_id: Uuid,
    seller_id: Uuid,
    role_id: Uuid,
    email: String,
    pending: bool,
    expired: bool,
}

async fn find_invitation(db: &Db, token: &str) -> Result<FoundInvitation, IdentityError> {
    let digest = digest_token(token);
    let mut after = None;
    loop {
        let stores =
            ecom_db::system::list_store_ids(db.pool().conn(), db.pool().dialect(), after, 100)
                .await
                .map_err(internal)?;
        if stores.is_empty() {
            return Err(IdentityError::new("not_found", "invitation was not found"));
        }
        after = stores.last().copied();
        for store_id in stores {
            let ctx = TenantContext::new(store_id, "seller-invitation");
            let tx = db.begin_read(&ctx).await.map_err(internal)?;
            let row = tenant_sql::one(
                &tx,
                "SELECT id::text AS id, seller_id::text AS seller_id, role_id::text AS role_id, email, status, \
                 CASE WHEN expires_at <= now() THEN 1 ELSE 0 END AS expired \
                 FROM invitations WHERE store_id = $1 AND audience = 'seller' AND token_digest = $2",
                args![digest.clone()],
            )
            .await?;
            tx.rollback().await.map_err(internal)?;
            let Some(row) = row else {
                continue;
            };
            let status: String = tenant_sql::get(&row, "status")?;
            let dialect = db.pool().dialect();
            return Ok(FoundInvitation {
                id: tenant_sql::id_for(dialect, &row, "id")?,
                store_id,
                seller_id: tenant_sql::id_for(dialect, &row, "seller_id")?,
                role_id: tenant_sql::id_for(dialect, &row, "role_id")?,
                email: tenant_sql::get(&row, "email")?,
                pending: status == "pending",
                expired: flag(dialect, &row, "expired")?,
            });
        }
    }
}

/// Accepts a seller invitation, starts onboarding when the seller port is present, and opens a seller session.
pub async fn accept_seller_invitation(
    db: &Db,
    keys: &AuthKeys,
    token: &str,
    password: &str,
    first_name: Option<&str>,
    last_name: Option<&str>,
    seller_port: Option<&dyn SellerPort>,
) -> Result<LoginResult, IdentityError> {
    let found = find_invitation(db, token).await?;
    if !found.pending || found.expired {
        return Err(IdentityError::new(
            "invitation_invalid",
            "invitation is not pending",
        ));
    }
    // Resolve the account before the tenant write lock so SQLite is not waiting on itself.
    let user_id = match user_by_email(db, &found.email).await? {
        Some((id, hash)) => {
            let ok = hash
                .as_deref()
                .is_some_and(|hash| verify_password(password, hash));
            if !ok {
                dummy_verify(password);
                return Err(invalid_credentials());
            }
            id
        }
        None => {
            let hash =
                hash_password(password).map_err(|e| IdentityError::new("validation_error", e))?;
            create_user(db, &found.email, &hash, first_name, last_name).await?
        }
    };

    let ctx = TenantContext::new(found.store_id, "seller-invitation");
    let mut tx = tenant_sql::write(db, &ctx, "invitations").await?;
    let locked = tenant_sql::one(
        &tx,
        "SELECT id, status, CASE WHEN expires_at <= now() THEN 1 ELSE 0 END AS expired \
         FROM invitations WHERE store_id = $1 AND id = $2",
        args![found.id],
    )
    .await?
    .ok_or_else(|| IdentityError::new("not_found", "invitation was not found"))?;
    let status: String = tenant_sql::get(&locked, "status")?;
    if status != "pending" || flag(tx.dialect(), &locked, "expired")? {
        return Err(IdentityError::new(
            "invitation_invalid",
            "invitation is not pending",
        ));
    }

    if member_of(&tx, found.seller_id, user_id).await? {
        return Err(IdentityError::new(
            "already_member",
            "user is already a member",
        ));
    }
    let assignment = Uuid::now_v7();
    tenant_sql::exec(
        &tx,
        "INSERT INTO role_assignments (id, store_id, role_id, user_id, granted_by_type, created_at, updated_at) \
         VALUES ($2, $1, $3, $4, 'system', now(), now())",
        args![assignment, found.role_id, user_id],
    )
    .await?;
    tenant_sql::exec(
        &tx,
        "UPDATE invitations SET status = 'accepted', accepted_at = now(), token_ciphertext = NULL, updated_at = now() \
         WHERE store_id = $1 AND id = $2",
        args![found.id],
    )
    .await?;
    if let Some(port) = seller_port {
        port.start_onboarding(&mut tx, found.seller_id)
            .await
            .map_err(|e| IdentityError::new(e.code, e.message))?;
    }
    tenant_sql::commit(tx).await?;
    login_seller_user(db, keys, user_id).await
}

async fn member_of(tx: &Tx, seller: Uuid, user_id: Uuid) -> Result<bool, IdentityError> {
    let row = tenant_sql::one(
        tx,
        "SELECT 1 AS hit FROM role_assignments a \
         JOIN roles r ON r.store_id = a.store_id AND r.id = a.role_id \
         WHERE a.store_id = $1 AND a.user_id = $2 AND r.audience = 'seller' AND r.seller_id = $3 LIMIT 1",
        args![user_id, seller],
    )
    .await?;
    Ok(row.is_some())
}

async fn user_by_email(
    db: &Db,
    email: &str,
) -> Result<Option<(Uuid, Option<String>)>, IdentityError> {
    let tx = db.begin_global().await.map_err(internal)?;
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id::text AS id, password_hash FROM users WHERE email = $1 AND deleted_at IS NULL"
        }
        Dialect::Sqlite => {
            "SELECT id, password_hash FROM users WHERE email = ? AND deleted_at IS NULL"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [email.to_string().into()],
        ))
        .await
        .map_err(internal)?;
    let dialect = tx.dialect();
    tx.rollback().await.map_err(internal)?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some((
        parse_uuid(dialect, &row, "id").map_err(internal)?,
        row.try_get("", "password_hash").ok(),
    )))
}

async fn create_user(
    db: &Db,
    email: &str,
    hash: &str,
    first_name: Option<&str>,
    last_name: Option<&str>,
) -> Result<Uuid, IdentityError> {
    let id = Uuid::now_v7();
    let tx = db.begin_global().await.map_err(internal)?;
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
        .execute_raw(sea_orm::Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [
                uuid_val(tx.dialect(), id),
                email.to_string().into(),
                hash.to_string().into(),
                first_name.unwrap_or("").to_string().into(),
                last_name.unwrap_or("").to_string().into(),
            ],
        ))
        .await
        .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    Ok(id)
}

/// Seller memberships for a user. Store ids come from the assignment lookup, then each tenant is read.
pub async fn seller_memberships(
    db: &Db,
    user_id: Uuid,
) -> Result<Vec<SellerMembership>, IdentityError> {
    let stores = ecom_db::system::list_user_stores(db.pool().conn(), db.pool().dialect(), user_id)
        .await
        .map_err(internal)?;
    let mut out = Vec::new();
    for store_id in stores {
        let ctx = TenantContext::new(store_id, format!("user:{user_id}"));
        let tx = db.begin_read(&ctx).await.map_err(internal)?;
        let rows = tenant_sql::all(
            &tx,
            "SELECT r.seller_id::text AS seller_id, s.name AS name \
             FROM role_assignments a \
             JOIN roles r ON r.store_id = a.store_id AND r.id = a.role_id \
             JOIN sellers s ON s.store_id = r.store_id AND s.id = r.seller_id \
             WHERE a.store_id = $1 AND a.user_id = $2 AND r.audience = 'seller' AND r.seller_id IS NOT NULL \
             AND s.deleted_at IS NULL",
            args![user_id],
        )
        .await?;
        let dialect = tx.dialect();
        tx.rollback().await.map_err(internal)?;
        for row in rows {
            out.push(SellerMembership {
                store_id,
                seller_id: tenant_sql::id_for(dialect, &row, "seller_id")?,
                name: tenant_sql::get(&row, "name")?,
            });
        }
    }
    out.sort_by_key(|m| (m.store_id, m.seller_id));
    out.dedup_by_key(|m| (m.store_id, m.seller_id));
    Ok(out)
}

/// Stores where the user holds a store-audience role. Seller roles do not count.
pub async fn staff_stores(db: &Db, user_id: Uuid) -> Result<Vec<Uuid>, IdentityError> {
    let stores = ecom_db::system::list_user_stores(db.pool().conn(), db.pool().dialect(), user_id)
        .await
        .map_err(internal)?;
    let mut staff = Vec::new();
    for store_id in stores {
        let ctx = TenantContext::new(store_id, format!("user:{user_id}"));
        let tx = db.begin_read(&ctx).await.map_err(internal)?;
        let row = tenant_sql::one(
            &tx,
            "SELECT 1 AS hit FROM role_assignments a \
             JOIN roles r ON r.store_id = a.store_id AND r.id = a.role_id \
             WHERE a.store_id = $1 AND a.user_id = $2 AND r.audience = 'store' LIMIT 1",
            args![user_id],
        )
        .await?;
        tx.rollback().await.map_err(internal)?;
        if row.is_some() {
            staff.push(store_id);
        }
    }
    staff.sort();
    Ok(staff)
}

pub async fn has_store_role(db: &Db, user_id: Uuid) -> Result<bool, IdentityError> {
    Ok(!staff_stores(db, user_id).await?.is_empty())
}

pub async fn login_seller(
    db: &Db,
    keys: &AuthKeys,
    email: &str,
    password: &str,
) -> Result<(LoginResult, Vec<SellerMembership>), IdentityError> {
    let email = email.trim().to_ascii_lowercase();
    let Some((user_id, hash, status, version, locked)) = load_login_user(db, &email).await? else {
        dummy_verify(password);
        return Err(invalid_credentials());
    };
    let password_ok = match hash.as_deref() {
        Some(hash) => verify_password(password, hash),
        None => {
            dummy_verify(password);
            false
        }
    };
    if locked || status != "active" || !password_ok {
        if !password_ok && !locked {
            crate::credentials::record_failure_for(db, user_id).await?;
        }
        return Err(invalid_credentials());
    }
    let memberships = seller_memberships(db, user_id).await?;
    if memberships.is_empty() {
        return Err(invalid_credentials());
    }
    let login = open_seller_session(db, keys, user_id, version).await?;
    Ok((login, memberships))
}

async fn login_seller_user(
    db: &Db,
    keys: &AuthKeys,
    user_id: Uuid,
) -> Result<LoginResult, IdentityError> {
    let tx = db.begin_global().await.map_err(internal)?;
    let sql = match tx.dialect() {
        Dialect::Postgres => "SELECT credential_version FROM users WHERE id = $1::uuid",
        Dialect::Sqlite => "SELECT credential_version FROM users WHERE id = ?",
    };
    let row = tx
        .conn()
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [uuid_val(tx.dialect(), user_id)],
        ))
        .await
        .map_err(internal)?
        .ok_or_else(invalid_credentials)?;
    let version: i32 = row.try_get("", "credential_version").map_err(internal)?;
    tx.rollback().await.map_err(internal)?;
    open_seller_session(db, keys, user_id, version).await
}

async fn open_seller_session(
    db: &Db,
    keys: &AuthKeys,
    user_id: Uuid,
    credential_version: i32,
) -> Result<LoginResult, IdentityError> {
    let mut tx = db.begin_global().await.map_err(internal)?;
    crate::credentials::lock_and_reset_user_for(&tx, user_id, credential_version).await?;
    let session_id = Uuid::now_v7();
    crate::credentials::insert_session_for(&tx, session_id, user_id, credential_version, "seller")
        .await?;
    let refresh_token = AuthKeys::random_token("rt_");
    crate::credentials::insert_refresh_for(&tx, keys, session_id, &refresh_token).await?;
    tx.emit(
        "session.created",
        &format!("{{\"user_id\":\"{user_id}\",\"session_id\":\"{session_id}\"}}"),
    )
    .await
    .map_err(internal)?;
    let access_token = keys
        .issue_access("seller_api", user_id, session_id, credential_version, 300)
        .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    Ok(LoginResult {
        access_token,
        refresh_token,
        user_id,
        session_id,
    })
}

async fn load_login_user(
    db: &Db,
    email: &str,
) -> Result<Option<(Uuid, Option<String>, String, i32, bool)>, IdentityError> {
    let tx = db.begin_global().await.map_err(internal)?;
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT id::text AS id, password_hash, status, credential_version, \
             (locked_until IS NOT NULL AND locked_until > now()) AS locked \
             FROM users WHERE email = $1 AND deleted_at IS NULL"
        }
        Dialect::Sqlite => {
            "SELECT id, password_hash, status, credential_version, \
             CASE WHEN locked_until IS NOT NULL AND locked_until > datetime('now') THEN 1 ELSE 0 END AS locked \
             FROM users WHERE email = ? AND deleted_at IS NULL"
        }
    };
    let row = tx
        .conn()
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            [email.to_string().into()],
        ))
        .await
        .map_err(internal)?;
    let dialect = tx.dialect();
    tx.rollback().await.map_err(internal)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let locked = match row.try_get::<bool>("", "locked") {
        Ok(v) => v,
        Err(_) => row.try_get::<i32>("", "locked").map_err(internal)? != 0,
    };
    Ok(Some((
        parse_uuid(dialect, &row, "id").map_err(internal)?,
        row.try_get("", "password_hash").ok(),
        row.try_get("", "status").map_err(internal)?,
        row.try_get("", "credential_version").map_err(internal)?,
        locked,
    )))
}

fn invalid_credentials() -> IdentityError {
    IdentityError::new("invalid_credentials", "Invalid credentials")
}

#[derive(Clone, Debug)]
pub struct SellerTeamMember {
    pub user_id: Uuid,
    pub email: String,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub role_id: Uuid,
    pub role_name: String,
}

#[derive(Clone, Debug)]
pub struct SellerRole {
    pub id: Uuid,
    pub name: String,
    pub is_owner: bool,
}

#[derive(Clone, Debug)]
pub struct SellerInvitationRow {
    pub id: Uuid,
    pub email: String,
    pub role_id: Uuid,
    pub status: String,
    pub send_count: i32,
}

pub async fn list_seller_members(
    tx: &Tx,
    seller: Uuid,
) -> Result<Vec<SellerTeamMember>, IdentityError> {
    let rows = tenant_sql::all(
        tx,
        "SELECT u.id AS user_id, u.email, u.first_name, u.last_name, r.id AS role_id, r.name AS role_name \
         FROM role_assignments a \
         JOIN roles r ON r.store_id = a.store_id AND r.id = a.role_id \
         JOIN users u ON u.id = a.user_id \
         WHERE a.store_id = $1 AND r.audience = 'seller' AND r.seller_id = $2 AND u.deleted_at IS NULL \
         ORDER BY u.email",
        args![seller],
    )
    .await?;
    let mut out = Vec::new();
    for row in rows {
        out.push(SellerTeamMember {
            user_id: tenant_sql::id(tx, &row, "user_id")?,
            email: tenant_sql::get(&row, "email")?,
            first_name: tenant_sql::get(&row, "first_name")?,
            last_name: tenant_sql::get(&row, "last_name")?,
            role_id: tenant_sql::id(tx, &row, "role_id")?,
            role_name: tenant_sql::get(&row, "role_name")?,
        });
    }
    Ok(out)
}

pub async fn list_seller_roles(tx: &Tx, seller: Uuid) -> Result<Vec<SellerRole>, IdentityError> {
    let rows = tenant_sql::all(
        tx,
        "SELECT id, name, is_owner FROM roles WHERE store_id = $1 AND audience = 'seller' AND seller_id = $2 ORDER BY name",
        args![seller],
    )
    .await?;
    let mut out = Vec::new();
    for row in rows {
        out.push(SellerRole {
            id: tenant_sql::id(tx, &row, "id")?,
            name: tenant_sql::get(&row, "name")?,
            is_owner: flag(tx.dialect(), &row, "is_owner")?,
        });
    }
    Ok(out)
}

pub async fn list_seller_invitations(
    tx: &Tx,
    seller: Uuid,
) -> Result<Vec<SellerInvitationRow>, IdentityError> {
    let rows = tenant_sql::all(
        tx,
        "SELECT id, email, role_id, status, send_count FROM invitations \
         WHERE store_id = $1 AND audience = 'seller' AND seller_id = $2 ORDER BY created_at DESC",
        args![seller],
    )
    .await?;
    let mut out = Vec::new();
    for row in rows {
        out.push(SellerInvitationRow {
            id: tenant_sql::id(tx, &row, "id")?,
            email: tenant_sql::get(&row, "email")?,
            role_id: tenant_sql::id(tx, &row, "role_id")?,
            status: tenant_sql::get(&row, "status")?,
            send_count: tenant_sql::get(&row, "send_count")?,
        });
    }
    Ok(out)
}

pub async fn remove_seller_member(
    tx: &mut Tx,
    seller: Uuid,
    user: Uuid,
) -> Result<(), IdentityError> {
    tenant_sql::begin_write(tx, "role_assignments").await?;
    tenant_sql::exec(
        tx,
        "DELETE FROM role_assignments WHERE store_id = $1 AND user_id = $2 AND role_id IN (\
           SELECT id FROM roles WHERE store_id = $1 AND audience = 'seller' AND seller_id = $3)",
        args![user, seller],
    )
    .await?;
    Ok(())
}

async fn seller_invitation(tx: &Tx, seller: Uuid, invitation: Uuid) -> Result<(), IdentityError> {
    let row = tenant_sql::one(
        tx,
        "SELECT id FROM invitations WHERE store_id = $1 AND id = $2 AND audience = 'seller' AND seller_id = $3",
        args![invitation, seller],
    )
    .await?;
    if row.is_none() {
        return Err(IdentityError::new("not_found", "invitation was not found"));
    }
    Ok(())
}

pub async fn resend_seller_invitation(
    tx: &mut Tx,
    seller: Uuid,
    invitation: Uuid,
) -> Result<SellerInvitation, IdentityError> {
    tenant_sql::begin_write(tx, "invitations").await?;
    seller_invitation(tx, seller, invitation).await?;
    let token = AuthKeys::random_token("si_");
    let expires = tenant_sql::unix_now() + INVITE_TTL_SECS;
    tenant_sql::exec(
        tx,
        "UPDATE invitations SET token_digest = $3, status = 'pending', expires_at = $4, send_count = send_count + 1, updated_at = now() \
         WHERE store_id = $1 AND id = $2",
        args![invitation, digest_token(&token), expires],
    )
    .await?;
    let row = tenant_sql::one(
        tx,
        "SELECT email, role_id FROM invitations WHERE store_id = $1 AND id = $2",
        args![invitation],
    )
    .await?
    .ok_or_else(|| IdentityError::new("not_found", "invitation was not found"))?;
    Ok(SellerInvitation {
        id: invitation,
        store_id: tx.store_id(),
        seller_id: seller,
        role_id: tenant_sql::id(tx, &row, "role_id")?,
        email: tenant_sql::get(&row, "email")?,
        token,
    })
}

pub async fn save_invitation_ciphertext(
    tx: &mut Tx,
    invitation: Uuid,
    ciphertext: Vec<u8>,
) -> Result<(), IdentityError> {
    tenant_sql::begin_write(tx, "invitations").await?;
    tenant_sql::exec(
        tx,
        "UPDATE invitations SET token_ciphertext = $3, updated_at = now() WHERE store_id = $1 AND id = $2",
        args![invitation, ciphertext],
    )
    .await?;
    Ok(())
}

pub async fn invitation_ciphertext(
    tx: &Tx,
    seller: Uuid,
    invitation: Uuid,
) -> Result<Vec<u8>, IdentityError> {
    let row = tenant_sql::one(
        tx,
        "SELECT token_ciphertext, status FROM invitations WHERE store_id = $1 AND id = $2 AND audience = 'seller' AND seller_id = $3",
        args![invitation, seller],
    )
    .await?
    .ok_or_else(|| IdentityError::new("not_found", "invitation was not found"))?;
    let status: String = tenant_sql::get(&row, "status")?;
    if status != "pending" {
        return Err(IdentityError::new("not_found", "invitation was not found"));
    }
    tenant_sql::get::<Option<Vec<u8>>>(&row, "token_ciphertext")?
        .ok_or_else(|| IdentityError::new("not_found", "invitation token is unavailable"))
}

pub async fn revoke_seller_invitation(
    tx: &mut Tx,
    seller: Uuid,
    invitation: Uuid,
) -> Result<(), IdentityError> {
    tenant_sql::begin_write(tx, "invitations").await?;
    seller_invitation(tx, seller, invitation).await?;
    tenant_sql::exec(
        tx,
        "UPDATE invitations SET status = 'revoked', token_ciphertext = NULL, updated_at = now() WHERE store_id = $1 AND id = $2 AND status = 'pending'",
        args![invitation],
    )
    .await?;
    Ok(())
}
