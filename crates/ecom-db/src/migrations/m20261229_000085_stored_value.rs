use crate::dialect::{Dialect, money_amount_column, money_currency_column};
use crate::schema::{TenantOpts, dialect_of, exec, tenant_fk, tenant_table, tenant_unique};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let d = dialect_of(manager);
        let (uuid, ts) = match d {
            Dialect::Postgres => ("uuid", "timestamptz"),
            Dialect::Sqlite => ("BLOB", "TEXT"),
        };
        let money = money_amount_column(d);
        let currency = money_currency_column(d);
        let plain = TenantOpts { deleted_at: false, metadata: false };

        tenant_table(
            manager,
            "gift_cards",
            plain,
            &format!(
                "code TEXT NOT NULL, \
                 status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'partially_redeemed', 'redeemed', 'canceled')), \
                 currency {currency} NOT NULL, \
                 amount {money} NOT NULL CHECK (amount > 0), \
                 amount_used {money} NOT NULL DEFAULT 0 CHECK (amount_used >= 0), \
                 customer_id {uuid}, \
                 expires_at {ts}, \
                 redeemed_at {ts}, \
                 CHECK (amount_used <= amount)"
            ),
        )
        .await?;
        tenant_unique(manager, "gift_cards", "gift_cards_store_code", "store_id, code", None).await?;
        tenant_fk(manager, "gift_cards", "customer_id", "customers").await?;

        tenant_table(
            manager,
            "store_credits",
            TenantOpts { deleted_at: true, metadata: false },
            &format!(
                "customer_id {uuid}, \
                 currency {currency} NOT NULL, \
                 amount {money} NOT NULL CHECK (amount > 0), \
                 amount_used {money} NOT NULL DEFAULT 0 CHECK (amount_used >= 0), \
                 amount_authorized {money} NOT NULL DEFAULT 0 CHECK (amount_authorized >= 0), \
                 memo TEXT, \
                 originator_type TEXT CHECK (originator_type IN ('gift_card', 'return', 'exchange', 'claim', 'order')), \
                 originator_id {uuid}, \
                 refunded_order_id {uuid}, \
                 CHECK (amount_used + amount_authorized <= amount), \
                 CHECK (customer_id IS NOT NULL OR COALESCE(originator_type, '') = 'gift_card')"
            ),
        )
        .await?;
        tenant_fk(manager, "store_credits", "customer_id", "customers").await?;
        exec(manager, "CREATE INDEX store_credits_originator_idx ON store_credits (store_id, originator_type, originator_id)").await?;

        tenant_table(
            manager,
            "gift_card_holds",
            plain,
            &format!(
                "cart_id {uuid}, order_id {uuid}, \
                 gift_card_id {uuid} NOT NULL, \
                 store_credit_id {uuid} NOT NULL, \
                 currency {currency} NOT NULL, \
                 amount {money} NOT NULL CHECK (amount > 0), \
                 status TEXT NOT NULL DEFAULT 'held' CHECK (status IN ('held', 'redeemed')), \
                 CHECK ((cart_id IS NULL) <> (order_id IS NULL))"
            ),
        )
        .await?;
        for col in ["cart_id", "order_id"] {
            tenant_unique(
                manager,
                "gift_card_holds",
                &format!("gift_card_holds_{col}"),
                &format!("store_id, {col}"),
                Some(&format!("{col} IS NOT NULL")),
            )
            .await?;
        }
        tenant_unique(manager, "gift_card_holds", "gift_card_holds_credit", "store_id, store_credit_id", None).await?;
        // One open hold per card, so two carts cannot hold the same balance.
        tenant_unique(manager, "gift_card_holds", "gift_card_holds_open", "store_id, gift_card_id", Some("status = 'held'")).await?;
        tenant_fk(manager, "gift_card_holds", "gift_card_id", "gift_cards").await?;

        tenant_table(
            manager,
            "store_credit_events",
            plain,
            &format!(
                "store_credit_id {uuid} NOT NULL, \
                 action TEXT NOT NULL CHECK (action IN ('allocation', 'authorize', 'capture', 'void', 'credit')), \
                 currency {currency} NOT NULL, \
                 amount {money} NOT NULL CHECK (amount > 0), \
                 authorization_code TEXT NOT NULL, \
                 payment_id {uuid}, \
                 refund_id {uuid}, \
                 customer_total {money} NOT NULL DEFAULT 0"
            ),
        )
        .await?;
        tenant_fk(manager, "store_credit_events", "store_credit_id", "store_credits").await?;
        tenant_fk(manager, "store_credit_events", "payment_id", "payments").await?;
        tenant_unique(
            manager,
            "store_credit_events",
            "store_credit_events_code_action",
            "store_id, authorization_code, action",
            Some("action IN ('authorize', 'capture', 'void')"),
        )
        .await?;
        tenant_unique(manager, "store_credit_events", "store_credit_events_refund", "store_id, refund_id", Some("refund_id IS NOT NULL")).await?;

        tenant_unique(
            manager,
            "payment_methods",
            "payment_methods_store_credit",
            "store_id",
            Some("provider = 'store_credit' AND deleted_at IS NULL"),
        )
        .await?;
        exec(manager, "CREATE INDEX payments_store_credit_idx ON payments (store_id, store_credit_id) WHERE store_credit_id IS NOT NULL").await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(manager, "DROP INDEX IF EXISTS payments_store_credit_idx").await?;
        exec(manager, "DROP INDEX IF EXISTS payment_methods_store_credit").await?;
        for table in ["store_credit_events", "gift_card_holds", "store_credits", "gift_cards"] {
            exec(manager, &format!("DROP TABLE IF EXISTS {table}")).await?;
        }
        Ok(())
    }
}
