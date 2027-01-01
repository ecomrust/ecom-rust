use crate::dialect::Dialect;
use crate::schema::{dialect_of, exec};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if dialect_of(manager) != Dialect::Postgres {
            return Ok(());
        }
        exec(
            manager,
            "CREATE OR REPLACE FUNCTION claim_outbox(p_worker text, p_limit integer) \
             RETURNS integer \
             LANGUAGE plpgsql \
             SECURITY DEFINER \
             SET search_path = public, pg_temp \
             AS $$ \
             DECLARE n integer; \
             BEGIN \
               WITH picked AS ( \
                 SELECT store_id, id FROM outbox_events \
                 WHERE (status = 'pending' AND available_at <= now()) \
                    OR (status = 'claimed' AND claimed_until < now()) \
                 ORDER BY id \
                 FOR UPDATE SKIP LOCKED \
                 LIMIT p_limit \
               ) \
               UPDATE outbox_events o \
               SET status = 'dispatched', claimed_by = p_worker, \
                   claimed_until = now() + interval '60 seconds', \
                   dispatched_at = now() \
               FROM picked \
               WHERE o.store_id = picked.store_id AND o.id = picked.id; \
               GET DIAGNOSTICS n = ROW_COUNT; \
               RETURN n; \
             END; \
             $$",
        )
        .await?;
        exec(manager, "GRANT CREATE ON SCHEMA public TO ecom_system").await?;
        exec(
            manager,
            "GRANT SELECT, UPDATE ON TABLE outbox_events, system_outbox_events TO ecom_system",
        )
        .await?;
        exec(manager, "ALTER FUNCTION claim_outbox(text, integer) OWNER TO ecom_system").await?;
        exec(
            manager,
            "REVOKE ALL ON FUNCTION claim_outbox(text, integer) FROM PUBLIC",
        )
        .await?;
        exec(
            manager,
            "GRANT EXECUTE ON FUNCTION claim_outbox(text, integer) TO ecom_app",
        )
        .await?;
        Ok(())
    }
}
