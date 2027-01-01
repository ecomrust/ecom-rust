use crate::dialect::Dialect;
use crate::schema::{dialect_of, exec};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const CURRENCY: &str = "UPDATE customers SET total_spent_currency = COALESCE((SELECT m.currency FROM markets m \
     WHERE m.store_id = customers.store_id AND m.deleted_at IS NULL ORDER BY m.is_default DESC, m.position, m.id LIMIT 1), \
     total_spent_currency)";

const TOTALS: &str = "UPDATE customers SET \
     orders_count = (SELECT count(*) FROM orders o WHERE o.store_id = customers.store_id \
         AND o.customer_id = customers.id AND o.status = 'placed'), \
     total_spent = COALESCE((SELECT sum(o.total) FROM orders o WHERE o.store_id = customers.store_id \
         AND o.customer_id = customers.id AND o.status = 'placed' AND o.currency = customers.total_spent_currency), 0), \
     last_order_completed_at = (SELECT max(o.completed_at) FROM orders o WHERE o.store_id = customers.store_id \
         AND o.customer_id = customers.id AND o.status = 'placed')";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        match dialect_of(manager) {
            Dialect::Sqlite => {
                exec(manager, CURRENCY).await?;
                exec(manager, TOTALS).await
            }
            // The owner is bound by forced row security, so lift it for this one statement block.
            Dialect::Postgres => {
                let tables = ["customers", "markets", "orders"];
                let lift: String = tables.iter().map(|t| format!("ALTER TABLE {t} NO FORCE ROW LEVEL SECURITY; ")).collect();
                let restore: String = tables.iter().map(|t| format!("ALTER TABLE {t} FORCE ROW LEVEL SECURITY; ")).collect();
                exec(manager, &format!("DO $$ BEGIN {lift}{CURRENCY}; {TOTALS}; {restore}END $$")).await
            }
        }
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}
