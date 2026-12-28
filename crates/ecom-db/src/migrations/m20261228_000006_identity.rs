use crate::dialect::Dialect;
use crate::schema::{bool_ty, dialect_of, exec, tenant_table, tenant_unique, TenantOpts};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        match dialect_of(manager) {
            Dialect::Postgres => create_postgres(manager).await?,
            Dialect::Sqlite => create_sqlite(manager).await?,
        }
        tenant_identity_tables(manager).await?;
        if dialect_of(manager) == Dialect::Postgres {
            create_list_user_stores(manager).await?;
        }
        Ok(())
    }
}

async fn create_postgres(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    exec(
        manager,
        "CREATE TABLE users (\
            id uuid PRIMARY KEY, \
            email text NOT NULL, \
            password_hash text, \
            first_name text, \
            last_name text, \
            status text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'deactivated')), \
            failed_attempts integer NOT NULL DEFAULT 0, \
            locked_until timestamptz, \
            credential_version integer NOT NULL DEFAULT 1, \
            created_at timestamptz NOT NULL, \
            updated_at timestamptz NOT NULL, \
            deleted_at timestamptz\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX users_email_live ON users (email) WHERE deleted_at IS NULL",
    )
    .await?;
    exec(
        manager,
        "CREATE TABLE sessions (\
            id uuid PRIMARY KEY, \
            user_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE, \
            audience text NOT NULL CHECK (audience IN ('admin', 'seller')), \
            provider text NOT NULL DEFAULT 'password', \
            credential_version integer NOT NULL, \
            transport text NOT NULL CHECK (transport IN ('cookie', 'body')), \
            last_used_at timestamptz NOT NULL, \
            expires_at timestamptz NOT NULL, \
            revoked_at timestamptz, \
            created_at timestamptz NOT NULL, \
            updated_at timestamptz NOT NULL\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE TABLE refresh_tokens (\
            id uuid PRIMARY KEY, \
            session_id uuid NOT NULL REFERENCES sessions(id) ON DELETE CASCADE, \
            token_digest bytea NOT NULL, \
            expires_at timestamptz NOT NULL, \
            consumed_at timestamptz, \
            replaced_by_id uuid, \
            created_at timestamptz NOT NULL, \
            updated_at timestamptz NOT NULL\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX refresh_tokens_digest ON refresh_tokens (token_digest)",
    )
    .await?;
    exec(
        manager,
        "CREATE TABLE setup_tokens (\
            id uuid PRIMARY KEY, \
            token_digest bytea NOT NULL, \
            status text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'consumed', 'revoked')), \
            expires_at timestamptz NOT NULL, \
            consumed_at timestamptz, \
            consumed_by_user_id uuid REFERENCES users(id), \
            created_store_id uuid, \
            created_at timestamptz NOT NULL, \
            updated_at timestamptz NOT NULL\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX setup_tokens_digest ON setup_tokens (token_digest)",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX setup_tokens_one_pending ON setup_tokens (status) WHERE status = 'pending'",
    )
    .await
}

async fn create_sqlite(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    exec(
        manager,
        "CREATE TABLE users (\
            id BLOB PRIMARY KEY CHECK (length(id) = 16), \
            email TEXT NOT NULL, \
            password_hash TEXT, \
            first_name TEXT, \
            last_name TEXT, \
            status TEXT NOT NULL DEFAULT 'active', \
            failed_attempts INTEGER NOT NULL DEFAULT 0, \
            locked_until TEXT, \
            credential_version INTEGER NOT NULL DEFAULT 1, \
            created_at TEXT NOT NULL, \
            updated_at TEXT NOT NULL, \
            deleted_at TEXT\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX users_email_live ON users (email) WHERE deleted_at IS NULL",
    )
    .await?;
    exec(
        manager,
        "CREATE TABLE sessions (\
            id BLOB PRIMARY KEY CHECK (length(id) = 16), \
            user_id BLOB NOT NULL CHECK (length(user_id) = 16) REFERENCES users(id) ON DELETE CASCADE, \
            audience TEXT NOT NULL, \
            provider TEXT NOT NULL DEFAULT 'password', \
            credential_version INTEGER NOT NULL, \
            transport TEXT NOT NULL, \
            last_used_at TEXT NOT NULL, \
            expires_at TEXT NOT NULL, \
            revoked_at TEXT, \
            created_at TEXT NOT NULL, \
            updated_at TEXT NOT NULL\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE TABLE refresh_tokens (\
            id BLOB PRIMARY KEY CHECK (length(id) = 16), \
            session_id BLOB NOT NULL CHECK (length(session_id) = 16) REFERENCES sessions(id) ON DELETE CASCADE, \
            token_digest BLOB NOT NULL, \
            expires_at TEXT NOT NULL, \
            consumed_at TEXT, \
            replaced_by_id BLOB, \
            created_at TEXT NOT NULL, \
            updated_at TEXT NOT NULL\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX refresh_tokens_digest ON refresh_tokens (token_digest)",
    )
    .await?;
    exec(
        manager,
        "CREATE TABLE setup_tokens (\
            id BLOB PRIMARY KEY CHECK (length(id) = 16), \
            token_digest BLOB NOT NULL, \
            status TEXT NOT NULL DEFAULT 'pending', \
            expires_at TEXT NOT NULL, \
            consumed_at TEXT, \
            consumed_by_user_id BLOB, \
            created_store_id BLOB, \
            created_at TEXT NOT NULL, \
            updated_at TEXT NOT NULL\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX setup_tokens_digest ON setup_tokens (token_digest)",
    )
    .await?;
    exec(
        manager,
        "CREATE UNIQUE INDEX setup_tokens_one_pending ON setup_tokens (status) WHERE status = 'pending'",
    )
    .await
}

async fn tenant_identity_tables(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let d = dialect_of(manager);
    let bool_ty = bool_ty(d);
    let (bool_true, bool_false) = match d {
        Dialect::Postgres => ("TRUE", "FALSE"),
        Dialect::Sqlite => ("1", "0"),
    };
    let json = match d {
        Dialect::Postgres => "jsonb",
        Dialect::Sqlite => "TEXT",
    };
    let uuid = match d {
        Dialect::Postgres => "uuid",
        Dialect::Sqlite => "BLOB",
    };
    let digest = match d {
        Dialect::Postgres => "bytea",
        Dialect::Sqlite => "BLOB",
    };
    tenant_table(
        manager,
        "roles",
        TenantOpts {
            deleted_at: false,
            metadata: false,
        },
        &format!(
            "audience TEXT NOT NULL, \
             name TEXT NOT NULL, \
             permissions {json} NOT NULL DEFAULT '[]', \
             is_owner {bool_ty} NOT NULL DEFAULT {bool_false}, \
             mutable {bool_ty} NOT NULL DEFAULT {bool_true}"
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "roles",
        "roles_store_name",
        "store_id, lower(name)",
        Some("audience = 'store'"),
    )
    .await?;
    tenant_table(
        manager,
        "role_assignments",
        TenantOpts {
            deleted_at: false,
            metadata: false,
        },
        &format!(
            "role_id {uuid} NOT NULL, \
             user_id {uuid}, \
             granted_by_type TEXT NOT NULL, \
             granted_by_id {uuid}"
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "role_assignments",
        "role_assignments_store_role_user",
        "store_id, role_id, user_id",
        Some("user_id IS NOT NULL"),
    )
    .await?;
    tenant_table(
        manager,
        "api_keys",
        TenantOpts {
            deleted_at: false,
            metadata: false,
        },
        &format!(
            "name TEXT NOT NULL, \
             kind TEXT NOT NULL, \
             token_digest {digest} NOT NULL, \
             token_prefix TEXT NOT NULL, \
             public_token TEXT, \
             scopes {json} NOT NULL DEFAULT '[]', \
             channel_id {uuid}, \
             server_side {bool_ty} NOT NULL DEFAULT {bool_false}, \
             status TEXT NOT NULL DEFAULT 'active', \
             created_by_type TEXT NOT NULL, \
             created_by_id {uuid}"
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "api_keys",
        "api_keys_store_digest",
        "store_id, token_digest",
        None,
    )
    .await
}

async fn create_list_user_stores(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    exec(
        manager,
        "CREATE OR REPLACE FUNCTION list_user_stores(p_user_id uuid) \
         RETURNS TABLE(store_id uuid) \
         LANGUAGE sql \
         SECURITY DEFINER \
         SET search_path = public, pg_temp \
         AS $$ SELECT DISTINCT store_id FROM role_assignments WHERE user_id = p_user_id $$",
    )
    .await?;
    exec(
        manager,
        "GRANT SELECT ON TABLE role_assignments TO ecom_system",
    )
    .await?;
    exec(
        manager,
        "ALTER FUNCTION list_user_stores(uuid) OWNER TO ecom_system",
    )
    .await?;
    exec(
        manager,
        "REVOKE ALL ON FUNCTION list_user_stores(uuid) FROM PUBLIC",
    )
    .await?;
    exec(
        manager,
        "GRANT EXECUTE ON FUNCTION list_user_stores(uuid) TO ecom_app",
    )
    .await
}
