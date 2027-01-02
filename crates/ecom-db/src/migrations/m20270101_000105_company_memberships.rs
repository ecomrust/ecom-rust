use crate::dialect::Dialect;
use crate::schema::{
    TenantOpts, bool_ty, dialect_of, exec, tenant_fk, tenant_table, tenant_unique,
};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const TABLES: &[&str] = &[
    "tax_exemption_certificates",
    "tax_exemption_reasons",
    "tax_identifiers",
    "invitations",
    "company_paths",
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        expand_identity(manager).await?;
        create_company_paths(manager).await?;
        create_invitations(manager).await?;
        create_tax_identifiers(manager).await?;
        create_exemption_reasons(manager).await?;
        create_exemption_certificates(manager).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in TABLES {
            exec(manager, &format!("DROP TABLE IF EXISTS {table}")).await?;
        }
        Ok(())
    }
}

fn uuid_ty(d: Dialect) -> &'static str {
    match d {
        Dialect::Postgres => "uuid",
        Dialect::Sqlite => "BLOB",
    }
}

fn ts_ty(d: Dialect) -> &'static str {
    match d {
        Dialect::Postgres => "timestamptz",
        Dialect::Sqlite => "TEXT",
    }
}

fn digest_ty(d: Dialect) -> &'static str {
    match d {
        Dialect::Postgres => "bytea",
        Dialect::Sqlite => "BLOB",
    }
}

fn bools(d: Dialect) -> (&'static str, &'static str) {
    match d {
        Dialect::Postgres => ("TRUE", "FALSE"),
        Dialect::Sqlite => ("1", "0"),
    }
}

async fn expand_identity(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let uuid = uuid_ty(dialect_of(manager));
    exec(
        manager,
        &format!("ALTER TABLE roles ADD COLUMN company_id {uuid}"),
    )
    .await?;
    exec(
        manager,
        &format!("ALTER TABLE role_assignments ADD COLUMN customer_id {uuid}"),
    )
    .await?;
    exec(
        manager,
        &format!("ALTER TABLE role_assignments ADD COLUMN company_id {uuid}"),
    )
    .await?;
    tenant_unique(
        manager,
        "roles",
        "roles_store_company_name",
        "store_id, company_id, lower(name)",
        Some("audience = 'company' AND company_id IS NOT NULL"),
    )
    .await?;
    tenant_unique(
        manager,
        "role_assignments",
        "role_assignments_store_company_customer",
        "store_id, company_id, customer_id",
        Some("customer_id IS NOT NULL"),
    )
    .await?;
    tenant_fk(manager, "roles", "company_id", "companies").await?;
    tenant_fk(manager, "role_assignments", "customer_id", "customers").await?;
    tenant_fk(manager, "role_assignments", "company_id", "companies").await
}

async fn create_company_paths(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let uuid = uuid_ty(dialect_of(manager));
    tenant_table(
        manager,
        "company_paths",
        TenantOpts {
            deleted_at: false,
            metadata: false,
        },
        &format!(
            "ancestor_id {uuid} NOT NULL, \
             descendant_id {uuid} NOT NULL, \
             distance INTEGER NOT NULL CHECK (distance >= 0 AND distance <= 4), \
             FOREIGN KEY (store_id, ancestor_id) REFERENCES companies(store_id, id) ON DELETE CASCADE, \
             FOREIGN KEY (store_id, descendant_id) REFERENCES companies(store_id, id) ON DELETE CASCADE"
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "company_paths",
        "company_paths_store_pair",
        "store_id, ancestor_id, descendant_id",
        None,
    )
    .await?;
    tenant_fk(manager, "company_paths", "descendant_id", "companies").await?;
    exec(
        manager,
        "INSERT INTO company_paths (id, store_id, ancestor_id, descendant_id, distance, created_at, updated_at) \
         SELECT id, store_id, id, id, 0, created_at, updated_at FROM companies",
    )
    .await
}

async fn create_invitations(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let d = dialect_of(manager);
    let uuid = uuid_ty(d);
    let ts = ts_ty(d);
    let digest = digest_ty(d);
    tenant_table(
        manager,
        "invitations",
        TenantOpts {
            deleted_at: false,
            metadata: false,
        },
        &format!(
            "audience TEXT NOT NULL CHECK (audience IN ('store', 'seller', 'company')), \
             seller_id {uuid}, \
             company_id {uuid}, \
             role_id {uuid} NOT NULL, \
             email TEXT NOT NULL, \
             token_digest {digest} NOT NULL, \
             status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'accepted', 'revoked', 'expired')), \
             expires_at {ts} NOT NULL, \
             accepted_at {ts}, \
             inviter_type TEXT NOT NULL, \
             inviter_id {uuid}, \
             invitee_customer_id {uuid}, \
             send_count INTEGER NOT NULL DEFAULT 1, \
             FOREIGN KEY (store_id, company_id) REFERENCES companies(store_id, id) ON DELETE CASCADE, \
             FOREIGN KEY (store_id, role_id) REFERENCES roles(store_id, id), \
             FOREIGN KEY (store_id, invitee_customer_id) REFERENCES customers(store_id, id)"
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "invitations",
        "invitations_store_digest",
        "store_id, token_digest",
        None,
    )
    .await?;
    tenant_unique(
        manager,
        "invitations",
        "invitations_pending_company_email",
        "store_id, company_id, lower(email)",
        Some("audience = 'company' AND status = 'pending' AND company_id IS NOT NULL"),
    )
    .await?;
    tenant_fk(manager, "invitations", "company_id", "companies").await?;
    tenant_fk(manager, "invitations", "role_id", "roles").await
}

async fn create_tax_identifiers(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let uuid = uuid_ty(dialect_of(manager));
    tenant_table(
        manager,
        "tax_identifiers",
        TenantOpts {
            deleted_at: false,
            metadata: false,
        },
        &format!(
            "owner_type TEXT NOT NULL CHECK (owner_type IN ('customer', 'company', 'seller', 'business_entity', 'cart', 'order')), \
             customer_id {uuid}, \
             company_id {uuid}, \
             seller_id {uuid}, \
             business_entity_id {uuid}, \
             cart_id {uuid}, \
             order_id {uuid}, \
             kind TEXT NOT NULL, \
             value TEXT NOT NULL, \
             country_code TEXT, \
             validation_status TEXT, \
             FOREIGN KEY (store_id, customer_id) REFERENCES customers(store_id, id) ON DELETE CASCADE, \
             FOREIGN KEY (store_id, company_id) REFERENCES companies(store_id, id) ON DELETE CASCADE, \
             CHECK (\
               (owner_type = 'company' AND company_id IS NOT NULL AND customer_id IS NULL) \
               OR (owner_type = 'customer' AND customer_id IS NOT NULL AND company_id IS NULL) \
               OR (owner_type NOT IN ('company', 'customer'))\
             )"
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "tax_identifiers",
        "tax_identifiers_store_company_kind",
        "store_id, company_id, kind",
        Some("company_id IS NOT NULL"),
    )
    .await?;
    tenant_fk(manager, "tax_identifiers", "company_id", "companies").await
}

async fn create_exemption_reasons(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let d = dialect_of(manager);
    let flag = bool_ty(d);
    let (yes, _) = bools(d);
    tenant_table(
        manager,
        "tax_exemption_reasons",
        TenantOpts {
            deleted_at: false,
            metadata: true,
        },
        &format!(
            "name TEXT NOT NULL, \
             code TEXT NOT NULL, \
             active {flag} NOT NULL DEFAULT {yes}"
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "tax_exemption_reasons",
        "tax_exemption_reasons_store_code",
        "store_id, code",
        None,
    )
    .await?;
    tenant_unique(
        manager,
        "tax_exemption_reasons",
        "tax_exemption_reasons_store_name",
        "store_id, lower(name)",
        None,
    )
    .await
}

async fn create_exemption_certificates(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let d = dialect_of(manager);
    let uuid = uuid_ty(d);
    let ts = ts_ty(d);
    tenant_table(
        manager,
        "tax_exemption_certificates",
        TenantOpts {
            deleted_at: false,
            metadata: true,
        },
        &format!(
            "company_id {uuid} NOT NULL, \
             tax_exemption_reason_id {uuid} NOT NULL, \
             certificate_number TEXT NOT NULL, \
             country_code TEXT, \
             state_code TEXT, \
             issuing_authority TEXT, \
             issued_at {ts}, \
             expires_at {ts}, \
             status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'verified', 'expired', 'revoked')), \
             verified_at {ts}, \
             document_file_id {uuid}, \
             stage TEXT, \
             FOREIGN KEY (store_id, company_id) REFERENCES companies(store_id, id) ON DELETE CASCADE, \
             FOREIGN KEY (store_id, tax_exemption_reason_id) REFERENCES tax_exemption_reasons(store_id, id)"
        ),
    )
    .await?;
    tenant_fk(
        manager,
        "tax_exemption_certificates",
        "company_id",
        "companies",
    )
    .await?;
    tenant_fk(
        manager,
        "tax_exemption_certificates",
        "tax_exemption_reason_id",
        "tax_exemption_reasons",
    )
    .await
}
