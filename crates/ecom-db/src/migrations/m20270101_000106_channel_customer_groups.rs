use crate::dialect::Dialect;
use crate::schema::{TenantOpts, dialect_of, exec, tenant_fk, tenant_table, tenant_unique};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let uuid = uuid_ty(dialect_of(manager));
        tenant_table(
            manager,
            "channel_customer_groups",
            TenantOpts {
                deleted_at: false,
                metadata: false,
            },
            &format!(
                "channel_id {uuid} NOT NULL, \
                 customer_group_id {uuid} NOT NULL, \
                 FOREIGN KEY (store_id, channel_id) REFERENCES channels(store_id, id) ON DELETE CASCADE, \
                 FOREIGN KEY (store_id, customer_group_id) REFERENCES customer_groups(store_id, id) ON DELETE CASCADE"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "channel_customer_groups",
            "channel_customer_groups_store_channel_group",
            "store_id, channel_id, customer_group_id",
            None,
        )
        .await?;
        tenant_fk(
            manager,
            "channel_customer_groups",
            "customer_group_id",
            "customer_groups",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(manager, "DROP TABLE IF EXISTS channel_customer_groups").await
    }
}

fn uuid_ty(d: Dialect) -> &'static str {
    match d {
        Dialect::Postgres => "uuid",
        Dialect::Sqlite => "BLOB",
    }
}
