use crate::dialect::Dialect;
use crate::schema::{TenantOpts, dialect_of, exec, tenant_fk, tenant_table, tenant_unique};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let (uuid, json, ts) = match dialect_of(manager) {
            Dialect::Postgres => ("uuid", "jsonb", "timestamptz"),
            Dialect::Sqlite => ("BLOB", "TEXT", "TEXT"),
        };
        let opts = || TenantOpts { deleted_at: false, metadata: false };
        tenant_table(
            manager,
            "imports",
            opts(),
            &format!(
                "number TEXT NOT NULL, \
                 kind TEXT NOT NULL CHECK (kind IN ('products', 'customers')), \
                 status TEXT NOT NULL DEFAULT 'mapping' \
                    CHECK (status IN ('mapping', 'completed_mapping', 'processing', 'completed', 'failed')), \
                 file_id {uuid} NOT NULL, \
                 headers {json} NOT NULL, \
                 sample_row {json} NOT NULL DEFAULT '{{}}', \
                 mappings {json} NOT NULL DEFAULT '[]', \
                 rows_count INTEGER NOT NULL DEFAULT 0, \
                 completed_rows_count INTEGER NOT NULL DEFAULT 0, \
                 failed_rows_count INTEGER NOT NULL DEFAULT 0, \
                 run INTEGER NOT NULL DEFAULT 0, \
                 rows_loaded INTEGER NOT NULL DEFAULT 0, \
                 recoveries INTEGER NOT NULL DEFAULT 0, \
                 error_message TEXT, \
                 created_by_type TEXT NOT NULL DEFAULT 'staff', \
                 created_by_id {uuid}, \
                 completed_at {ts}"
            ),
        )
        .await?;
        tenant_unique(manager, "imports", "imports_number", "store_id, number", None).await?;
        tenant_unique(manager, "imports", "imports_file", "store_id, file_id", None).await?;
        exec(manager, "CREATE INDEX imports_created_idx ON imports (store_id, created_at DESC)").await?;
        exec(manager, "CREATE INDEX imports_status_idx ON imports (store_id, status)").await?;

        tenant_table(
            manager,
            "import_rows",
            opts(),
            &format!(
                "import_id {uuid} NOT NULL, \
                 row_number INTEGER NOT NULL CHECK (row_number > 0), \
                 data {json} NOT NULL, \
                 status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'completed', 'failed')), \
                 item_type TEXT, \
                 item_id {uuid}, \
                 errors {json}"
            ),
        )
        .await?;
        tenant_unique(manager, "import_rows", "import_rows_number", "store_id, import_id, row_number", None).await?;
        exec(manager, "CREATE INDEX import_rows_status_idx ON import_rows (store_id, import_id, status, row_number)").await?;

        tenant_table(
            manager,
            "exports",
            opts(),
            &format!(
                "number TEXT NOT NULL, \
                 kind TEXT NOT NULL CHECK (kind IN ('products', 'customers')), \
                 format TEXT NOT NULL DEFAULT 'csv' CHECK (format = 'csv'), \
                 status TEXT NOT NULL DEFAULT 'pending' \
                    CHECK (status IN ('pending', 'processing', 'completed', 'failed')), \
                 selection {json} NOT NULL DEFAULT '{{}}', \
                 file_id {uuid}, \
                 rows_count INTEGER NOT NULL DEFAULT 0, \
                 recoveries INTEGER NOT NULL DEFAULT 0, \
                 error_message TEXT, \
                 created_by_type TEXT NOT NULL DEFAULT 'staff', \
                 created_by_id {uuid}, \
                 completed_at {ts}, \
                 CHECK ((status = 'completed') = (file_id IS NOT NULL))"
            ),
        )
        .await?;
        tenant_unique(manager, "exports", "exports_number", "store_id, number", None).await?;
        tenant_fk(manager, "exports", "file_id", "files").await?;
        exec(manager, "CREATE INDEX exports_created_idx ON exports (store_id, created_at DESC)").await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in ["exports", "import_rows", "imports"] {
            exec(manager, &format!("DROP TABLE IF EXISTS {table}")).await?;
        }
        Ok(())
    }
}
