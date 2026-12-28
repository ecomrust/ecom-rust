use crate::dialect::{money_amount_column, money_currency_column};
use crate::schema::{dialect_of, tenant_table, TenantOpts};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let d = dialect_of(manager);
        tenant_table(
            manager,
            "foundation_money_probes",
            TenantOpts {
                deleted_at: false,
                metadata: false,
            },
            &format!(
                "amount {} NOT NULL, currency {} NOT NULL",
                money_amount_column(d),
                money_currency_column(d)
            ),
        )
        .await
    }
}
