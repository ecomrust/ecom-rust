use crate::dialect::Dialect;
use crate::rls::enable_force_rls_sql;
use crate::schema::{dialect_of, exec};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let d = dialect_of(manager);
        match d {
            Dialect::Postgres => create_postgres(manager).await,
            Dialect::Sqlite => create_sqlite(manager).await,
        }
    }
}

async fn create_postgres(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    exec(
        manager,
        "CREATE TABLE outbox_events (\
            store_id uuid NOT NULL REFERENCES stores(id), \
            id uuid NOT NULL, \
            kind text NOT NULL DEFAULT 'event', \
            name text NOT NULL, \
            version smallint NOT NULL DEFAULT 1, \
            subject_type text, \
            subject_id uuid, \
            payload jsonb NOT NULL, \
            secret_payload bytea, \
            actor jsonb NOT NULL, \
            context jsonb NOT NULL DEFAULT '{}', \
            status text NOT NULL DEFAULT 'pending', \
            attempts integer NOT NULL DEFAULT 0, \
            available_at timestamptz NOT NULL DEFAULT now(), \
            claimed_by text, \
            claimed_until timestamptz, \
            dispatched_at timestamptz, \
            last_error text, \
            PRIMARY KEY (store_id, id), \
            CHECK (kind IN ('event', 'job')), \
            CHECK (status IN ('pending', 'claimed', 'dispatched', 'failed'))\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX outbox_events_relay_idx ON outbox_events (available_at, id) \
         WHERE status IN ('pending', 'claimed')",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX outbox_events_subject_idx ON outbox_events \
         (store_id, subject_type, subject_id, id)",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX outbox_events_dispatched_idx ON outbox_events (dispatched_at) \
         WHERE status = 'dispatched'",
    )
    .await?;
    for stmt in enable_force_rls_sql(
        "outbox_events",
        "store_id = ecom_current_store()",
    ) {
        exec(manager, &stmt).await?;
    }

    exec(
        manager,
        "CREATE TABLE system_outbox_events (\
            id uuid PRIMARY KEY, \
            kind text NOT NULL DEFAULT 'event', \
            name text NOT NULL, \
            version smallint NOT NULL DEFAULT 1, \
            subject_type text, \
            subject_id uuid, \
            payload jsonb NOT NULL, \
            secret_payload bytea, \
            actor jsonb NOT NULL, \
            context jsonb NOT NULL DEFAULT '{}', \
            status text NOT NULL DEFAULT 'pending', \
            attempts integer NOT NULL DEFAULT 0, \
            available_at timestamptz NOT NULL DEFAULT now(), \
            claimed_by text, \
            claimed_until timestamptz, \
            dispatched_at timestamptz, \
            last_error text, \
            CHECK (kind IN ('event', 'job')), \
            CHECK (status IN ('pending', 'claimed', 'dispatched', 'failed'))\
        )",
    )
    .await?;
    Ok(())
}

async fn create_sqlite(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    exec(
        manager,
        "CREATE TABLE outbox_events (\
            store_id BLOB NOT NULL CHECK (length(store_id) = 16) REFERENCES stores(id), \
            id BLOB NOT NULL CHECK (length(id) = 16), \
            kind TEXT NOT NULL DEFAULT 'event', \
            name TEXT NOT NULL, \
            version INTEGER NOT NULL DEFAULT 1, \
            subject_type TEXT, \
            subject_id BLOB, \
            payload TEXT NOT NULL, \
            secret_payload BLOB, \
            actor TEXT NOT NULL, \
            context TEXT NOT NULL DEFAULT '{}', \
            status TEXT NOT NULL DEFAULT 'pending', \
            attempts INTEGER NOT NULL DEFAULT 0, \
            available_at TEXT NOT NULL, \
            claimed_by TEXT, \
            claimed_until TEXT, \
            dispatched_at TEXT, \
            last_error TEXT, \
            PRIMARY KEY (store_id, id)\
        )",
    )
    .await?;
    exec(
        manager,
        "CREATE INDEX outbox_events_relay_idx ON outbox_events (available_at, id) \
         WHERE status IN ('pending', 'claimed')",
    )
    .await?;
    exec(
        manager,
        "CREATE TABLE system_outbox_events (\
            id BLOB PRIMARY KEY CHECK (length(id) = 16), \
            kind TEXT NOT NULL DEFAULT 'event', \
            name TEXT NOT NULL, \
            version INTEGER NOT NULL DEFAULT 1, \
            subject_type TEXT, \
            subject_id BLOB, \
            payload TEXT NOT NULL, \
            secret_payload BLOB, \
            actor TEXT NOT NULL, \
            context TEXT NOT NULL DEFAULT '{}', \
            status TEXT NOT NULL DEFAULT 'pending', \
            attempts INTEGER NOT NULL DEFAULT 0, \
            available_at TEXT NOT NULL, \
            claimed_by TEXT, \
            claimed_until TEXT, \
            dispatched_at TEXT, \
            last_error TEXT\
        )",
    )
    .await?;
    Ok(())
}
