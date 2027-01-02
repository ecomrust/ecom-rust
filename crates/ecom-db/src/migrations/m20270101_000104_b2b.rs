use crate::dialect::Dialect;
use crate::schema::{
    TenantOpts, bool_ty, dialect_of, exec, tenant_fk, tenant_table, tenant_unique,
};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const TABLES: &[&str] = &[
    "price_lists",
    "catalog_quantity_rules",
    "catalog_assignments",
    "catalog_products",
    "catalogs",
    "customer_group_members",
    "companies",
    "customer_groups",
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        create_customer_groups(manager).await?;
        create_companies(manager).await?;
        create_catalogs(manager).await?;
        create_price_lists(manager).await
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

fn pct_ty(d: Dialect) -> &'static str {
    match d {
        Dialect::Postgres => "numeric(7,3)",
        Dialect::Sqlite => "INTEGER",
    }
}

fn bools(d: Dialect) -> (&'static str, &'static str) {
    match d {
        Dialect::Postgres => ("TRUE", "FALSE"),
        Dialect::Sqlite => ("1", "0"),
    }
}

async fn create_customer_groups(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    tenant_table(
        manager,
        "customer_groups",
        TenantOpts {
            deleted_at: true,
            metadata: false,
        },
        "name TEXT NOT NULL, \
         description TEXT, \
         customers_count INTEGER NOT NULL DEFAULT 0",
    )
    .await?;
    tenant_unique(
        manager,
        "customer_groups",
        "customer_groups_store_name_live",
        "store_id, lower(name)",
        Some("deleted_at IS NULL"),
    )
    .await?;

    let uuid = uuid_ty(dialect_of(manager));
    tenant_table(
        manager,
        "customer_group_members",
        TenantOpts {
            deleted_at: false,
            metadata: false,
        },
        &format!(
            "customer_group_id {uuid} NOT NULL, \
             customer_id {uuid} NOT NULL, \
             FOREIGN KEY (store_id, customer_group_id) REFERENCES customer_groups(store_id, id) ON DELETE CASCADE, \
             FOREIGN KEY (store_id, customer_id) REFERENCES customers(store_id, id) ON DELETE CASCADE"
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "customer_group_members",
        "customer_group_members_store_group_customer",
        "store_id, customer_group_id, customer_id",
        None,
    )
    .await?;
    tenant_fk(
        manager,
        "customer_group_members",
        "customer_id",
        "customers",
    )
    .await
}

async fn create_companies(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let d = dialect_of(manager);
    let uuid = uuid_ty(d);
    let flag = bool_ty(d);
    let (_, no) = bools(d);
    tenant_table(
        manager,
        "companies",
        TenantOpts {
            deleted_at: false,
            metadata: true,
        },
        &format!(
            "parent_id {uuid}, \
             root_id {uuid} NOT NULL, \
             depth INTEGER NOT NULL DEFAULT 1 CHECK (depth >= 1 AND depth <= 5), \
             name TEXT NOT NULL, \
             kind TEXT NOT NULL DEFAULT 'company' CHECK (kind IN ('company', 'division')), \
             default_billing_address_id {uuid}, \
             default_shipping_address_id {uuid}, \
             po_number_required {flag} NOT NULL DEFAULT {no}, \
             children_count INTEGER NOT NULL DEFAULT 0, \
             FOREIGN KEY (store_id, parent_id) REFERENCES companies(store_id, id), \
             FOREIGN KEY (store_id, root_id) REFERENCES companies(store_id, id), \
             CHECK (parent_id IS NOT NULL OR (kind = 'company' AND depth = 1 AND root_id = id))"
        ),
    )
    .await?;
    tenant_fk(manager, "companies", "parent_id", "companies").await?;
    tenant_fk(manager, "companies", "root_id", "companies").await?;
    exec(
        manager,
        "CREATE INDEX companies_store_name_idx ON companies (store_id, lower(name))",
    )
    .await
}

async fn create_catalogs(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let uuid = uuid_ty(dialect_of(manager));
    tenant_table(
        manager,
        "catalogs",
        TenantOpts {
            deleted_at: true,
            metadata: true,
        },
        "name TEXT NOT NULL, \
         description TEXT, \
         status TEXT NOT NULL DEFAULT 'inactive' CHECK (status IN ('inactive', 'active')), \
         position INTEGER NOT NULL DEFAULT 0, \
         minimum_order_quantity INTEGER CHECK (minimum_order_quantity IS NULL OR minimum_order_quantity > 0), \
         order_multiple INTEGER CHECK (order_multiple IS NULL OR order_multiple > 0), \
         products_count INTEGER NOT NULL DEFAULT 0, \
         lock_version INTEGER NOT NULL DEFAULT 0",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX catalogs_store_status_live_idx ON catalogs (store_id, status, position, id) WHERE deleted_at IS NULL",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX catalogs_store_name_live_idx ON catalogs (store_id, lower(name)) WHERE deleted_at IS NULL",
    )
    .await?;

    tenant_table(
        manager,
        "catalog_products",
        TenantOpts {
            deleted_at: false,
            metadata: false,
        },
        &format!(
            "catalog_id {uuid} NOT NULL, \
             product_id {uuid} NOT NULL, \
             FOREIGN KEY (store_id, catalog_id) REFERENCES catalogs(store_id, id) ON DELETE CASCADE, \
             FOREIGN KEY (store_id, product_id) REFERENCES products(store_id, id) ON DELETE CASCADE"
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "catalog_products",
        "catalog_products_store_catalog_product",
        "store_id, catalog_id, product_id",
        None,
    )
    .await?;
    tenant_fk(manager, "catalog_products", "product_id", "products").await?;

    tenant_table(
        manager,
        "catalog_assignments",
        TenantOpts {
            deleted_at: false,
            metadata: false,
        },
        &format!(
            "catalog_id {uuid} NOT NULL, \
             audience_type TEXT NOT NULL CHECK (audience_type IN ('customer_group', 'company')), \
             customer_group_id {uuid}, \
             company_id {uuid}, \
             FOREIGN KEY (store_id, catalog_id) REFERENCES catalogs(store_id, id) ON DELETE CASCADE, \
             FOREIGN KEY (store_id, customer_group_id) REFERENCES customer_groups(store_id, id) ON DELETE CASCADE, \
             FOREIGN KEY (store_id, company_id) REFERENCES companies(store_id, id) ON DELETE CASCADE, \
             CHECK (\
               (audience_type = 'customer_group' AND customer_group_id IS NOT NULL AND company_id IS NULL) \
               OR (audience_type = 'company' AND company_id IS NOT NULL AND customer_group_id IS NULL)\
             )"
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "catalog_assignments",
        "catalog_assignments_store_catalog_group",
        "store_id, catalog_id, customer_group_id",
        Some("customer_group_id IS NOT NULL"),
    )
    .await?;
    tenant_unique(
        manager,
        "catalog_assignments",
        "catalog_assignments_store_catalog_company",
        "store_id, catalog_id, company_id",
        Some("company_id IS NOT NULL"),
    )
    .await?;
    tenant_fk(
        manager,
        "catalog_assignments",
        "customer_group_id",
        "customer_groups",
    )
    .await?;
    tenant_fk(manager, "catalog_assignments", "company_id", "companies").await?;

    tenant_table(
        manager,
        "catalog_quantity_rules",
        TenantOpts {
            deleted_at: false,
            metadata: false,
        },
        &format!(
            "catalog_id {uuid} NOT NULL, \
             variant_id {uuid} NOT NULL, \
             minimum_order_quantity INTEGER CHECK (minimum_order_quantity IS NULL OR minimum_order_quantity > 0), \
             order_multiple INTEGER CHECK (order_multiple IS NULL OR order_multiple > 0), \
             FOREIGN KEY (store_id, catalog_id) REFERENCES catalogs(store_id, id) ON DELETE CASCADE, \
             FOREIGN KEY (store_id, variant_id) REFERENCES variants(store_id, id) ON DELETE CASCADE, \
             CHECK (minimum_order_quantity IS NOT NULL OR order_multiple IS NOT NULL)"
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "catalog_quantity_rules",
        "catalog_quantity_rules_store_catalog_variant",
        "store_id, catalog_id, variant_id",
        None,
    )
    .await?;
    tenant_fk(manager, "catalog_quantity_rules", "variant_id", "variants").await
}

async fn create_price_lists(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let d = dialect_of(manager);
    let uuid = uuid_ty(d);
    let ts = ts_ty(d);
    let flag = bool_ty(d);
    let pct = pct_ty(d);
    let (_, no) = bools(d);
    tenant_table(
        manager,
        "price_lists",
        TenantOpts {
            deleted_at: true,
            metadata: false,
        },
        &format!(
            "name TEXT NOT NULL CHECK (name <> ''), \
             description TEXT, \
             position INTEGER NOT NULL DEFAULT 0, \
             status TEXT NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'active', 'scheduled', 'inactive')), \
             starts_at {ts}, \
             ends_at {ts}, \
             match_policy TEXT NOT NULL DEFAULT 'all' CHECK (match_policy IN ('all', 'any')), \
             catalog_id {uuid}, \
             price_adjustment_percentage {pct} \
               CHECK (price_adjustment_percentage IS NULL \
                 OR (price_adjustment_percentage > -100 AND price_adjustment_percentage < 1000)), \
             adjust_compare_at {flag} NOT NULL DEFAULT {no}, \
             FOREIGN KEY (store_id, catalog_id) REFERENCES catalogs(store_id, id), \
             CHECK (price_adjustment_percentage IS NULL OR catalog_id IS NOT NULL), \
             CHECK (ends_at IS NULL OR starts_at IS NULL OR ends_at > starts_at)"
        ),
    )
    .await?;
    tenant_unique(
        manager,
        "price_lists",
        "price_lists_store_name_live",
        "store_id, lower(name)",
        Some("deleted_at IS NULL"),
    )
    .await?;
    tenant_unique(
        manager,
        "price_lists",
        "price_lists_store_catalog_live",
        "store_id, catalog_id",
        Some("catalog_id IS NOT NULL AND deleted_at IS NULL"),
    )
    .await?;
    tenant_fk(manager, "price_lists", "catalog_id", "catalogs").await?;
    exec(
        manager,
        "CREATE INDEX price_lists_store_status_idx ON price_lists (store_id, status, position) WHERE catalog_id IS NULL AND deleted_at IS NULL",
    )
    .await
}
