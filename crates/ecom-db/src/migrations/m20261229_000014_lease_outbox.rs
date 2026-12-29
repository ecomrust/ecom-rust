use crate::dialect::Dialect;
use crate::schema::{TenantOpts, bool_ty, dialect_of, exec, tenant_table, tenant_unique};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let d = dialect_of(manager);
        let (uuid, ts, yes) = match d {
            Dialect::Postgres => ("uuid", "timestamptz", "TRUE"),
            Dialect::Sqlite => ("BLOB", "TEXT", "1"),
        };
        let boolean = bool_ty(d);
        tenant_table(
            manager,
            "event_deliveries",
            TenantOpts {
                deleted_at: false,
                metadata: false,
            },
            &format!(
                "event_id {uuid} NOT NULL, subscriber TEXT NOT NULL, completed_at {ts} NOT NULL"
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "event_deliveries",
            "event_deliveries_store_event_subscriber",
            "store_id, event_id, subscriber",
            None,
        )
        .await?;
        exec(
            manager,
            &format!(
                "CREATE TABLE job_schedules (\
                    name TEXT PRIMARY KEY, \
                    cron TEXT NOT NULL, \
                    next_run_at {ts} NOT NULL, \
                    last_run_at {ts}, \
                    lease_owner TEXT, \
                    lease_until {ts}, \
                    enabled {boolean} NOT NULL DEFAULT {yes}, \
                    created_at {ts} NOT NULL, \
                    updated_at {ts} NOT NULL\
                )"
            ),
        )
        .await?;
        exec(
            manager,
            &format!(
                "CREATE INDEX job_schedules_due_idx ON job_schedules (next_run_at) WHERE enabled = {yes}"
            ),
        )
        .await?;
        exec(
            manager,
            &format!(
                "CREATE TABLE job_dedupes (\
                    key TEXT PRIMARY KEY, \
                    created_at {ts} NOT NULL, \
                    expires_at {ts} NOT NULL\
                )"
            ),
        )
        .await?;
        exec(
            manager,
            "CREATE INDEX job_dedupes_expires_idx ON job_dedupes (expires_at)",
        )
        .await?;
        if d == Dialect::Postgres {
            create_functions(manager).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if dialect_of(manager) == Dialect::Postgres {
            for signature in SIGNATURES {
                exec(manager, &format!("DROP FUNCTION IF EXISTS {signature}")).await?;
            }
        }
        for table in ["job_dedupes", "job_schedules", "event_deliveries"] {
            exec(manager, &format!("DROP TABLE IF EXISTS {table}")).await?;
        }
        Ok(())
    }
}

const SIGNATURES: [&str; 3] = [
    "lease_outbox(text, integer)",
    "finish_outbox(uuid, uuid, text, text, boolean)",
    "prune_outbox(bigint)",
];

async fn create_functions(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    exec(
        manager,
        "CREATE OR REPLACE FUNCTION lease_outbox(p_worker text, p_limit integer) \
         RETURNS TABLE(store_id uuid, id uuid, kind text, name text, payload text, attempts integer) \
         LANGUAGE plpgsql \
         SECURITY DEFINER \
         SET search_path = public, pg_temp \
         AS $$\n#variable_conflict use_column\n\
         BEGIN \
           RETURN QUERY \
           WITH picked AS ( \
             SELECT c.store_id, c.id FROM outbox_events c \
             WHERE (c.status = 'pending' AND c.available_at <= now()) \
                OR (c.status = 'claimed' AND c.claimed_until < now()) \
             ORDER BY c.id \
             FOR UPDATE SKIP LOCKED \
             LIMIT p_limit \
           ) \
           UPDATE outbox_events o \
           SET status = 'claimed', claimed_by = p_worker, \
               claimed_until = now() + interval '60 seconds' \
           FROM picked \
           WHERE o.store_id = picked.store_id AND o.id = picked.id \
           RETURNING o.store_id, o.id, o.kind, o.name, o.payload::text, o.attempts; \
         END; \
         $$",
    )
    .await?;
    exec(
        manager,
        "CREATE OR REPLACE FUNCTION finish_outbox(p_store uuid, p_id uuid, p_worker text, p_error text, p_fatal boolean) \
         RETURNS boolean \
         LANGUAGE plpgsql \
         SECURITY DEFINER \
         SET search_path = public, pg_temp \
         AS $$ \
         BEGIN \
           UPDATE outbox_events o SET \
             status = CASE WHEN p_error IS NULL THEN 'dispatched' \
                           WHEN p_fatal OR o.attempts + 1 >= 20 THEN 'failed' ELSE 'pending' END, \
             dispatched_at = CASE WHEN p_error IS NULL THEN now() ELSE o.dispatched_at END, \
             attempts = CASE WHEN p_error IS NULL THEN o.attempts ELSE o.attempts + 1 END, \
             available_at = CASE WHEN p_error IS NULL THEN o.available_at \
               ELSE now() + make_interval(secs => LEAST(300, power(2, LEAST(o.attempts, 9)))) END, \
             last_error = COALESCE(p_error, o.last_error), \
             claimed_by = NULL, \
             claimed_until = NULL \
           WHERE o.store_id = p_store AND o.id = p_id \
             AND o.status = 'claimed' AND o.claimed_by = p_worker; \
           RETURN FOUND; \
         END; \
         $$",
    )
    .await?;
    exec(
        manager,
        "CREATE OR REPLACE FUNCTION prune_outbox(p_retention bigint) \
         RETURNS bigint \
         LANGUAGE plpgsql \
         SECURITY DEFINER \
         SET search_path = public, pg_temp \
         AS $$ \
         DECLARE cutoff timestamptz; n bigint; \
         BEGIN \
           IF p_retention IS NULL OR p_retention <= 0 THEN \
             RAISE EXCEPTION 'outbox retention must be positive'; \
           END IF; \
           cutoff := now() - make_interval(secs => p_retention); \
           DELETE FROM outbox_events WHERE status = 'dispatched' AND dispatched_at < cutoff; \
           GET DIAGNOSTICS n = ROW_COUNT; \
           DELETE FROM event_deliveries WHERE completed_at < cutoff; \
           RETURN n; \
         END; \
         $$",
    )
    .await?;
    exec(manager, "GRANT CREATE ON SCHEMA public TO ecom_system").await?;
    exec(
        manager,
        "GRANT SELECT, UPDATE, DELETE ON TABLE outbox_events TO ecom_system",
    )
    .await?;
    exec(
        manager,
        "GRANT SELECT, DELETE ON TABLE event_deliveries TO ecom_system",
    )
    .await?;
    for signature in SIGNATURES {
        exec(
            manager,
            &format!("ALTER FUNCTION {signature} OWNER TO ecom_system"),
        )
        .await?;
        exec(
            manager,
            &format!("REVOKE ALL ON FUNCTION {signature} FROM PUBLIC"),
        )
        .await?;
        exec(
            manager,
            &format!("GRANT EXECUTE ON FUNCTION {signature} TO ecom_app"),
        )
        .await?;
    }
    Ok(())
}
