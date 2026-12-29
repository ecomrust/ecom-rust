use crate::dialect::Dialect;
use crate::schema::{
    TenantOpts, bool_ty, dialect_of, exec, tenant_fk, tenant_table, tenant_unique,
};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const ADDRESS: [&str; 8] = [
    "company",
    "address1",
    "address2",
    "city",
    "state_code",
    "state_name",
    "postal_code",
    "phone",
];

const CAUSES: [(&str, &str); 4] = [
    ("order_id", "orders"),
    ("fulfillment_id", "fulfillments"),
    ("return_id", "returns"),
    ("stock_transfer_id", "stock_transfers"),
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let d = dialect_of(manager);
        let (uuid, yes, no) = match d {
            Dialect::Postgres => ("uuid", "TRUE", "FALSE"),
            Dialect::Sqlite => ("BLOB", "1", "0"),
        };
        let boolean = bool_ty(d);
        let mut columns: Vec<String> = ADDRESS.iter().map(|c| format!("{c} TEXT")).collect();
        columns.extend([
            "country_code TEXT CHECK (length(country_code) = 2)".to_string(),
            format!("pickup_enabled {boolean} NOT NULL DEFAULT {no}"),
            "pickup_stock_policy TEXT NOT NULL DEFAULT 'local' CHECK (pickup_stock_policy IN ('local', 'any'))"
                .to_string(),
            "pickup_ready_in_minutes INTEGER CHECK (pickup_ready_in_minutes >= 0)".to_string(),
            "pickup_instructions TEXT".to_string(),
            format!("returns_enabled {boolean} NOT NULL DEFAULT {yes}"),
        ]);
        for column in columns {
            exec(
                manager,
                &format!("ALTER TABLE stock_locations ADD COLUMN {column}"),
            )
            .await?;
        }
        tenant_unique(
            manager,
            "stock_locations",
            "stock_locations_store_name_live",
            "store_id, lower(name)",
            Some("seller_id IS NULL AND deleted_at IS NULL"),
        )
        .await?;

        let causes: String = CAUSES
            .iter()
            .map(|(c, _)| format!("{c} {uuid}, "))
            .collect();
        tenant_table(
            manager,
            "stock_movements",
            TenantOpts {
                deleted_at: false,
                metadata: false,
            },
            &format!(
                "stock_level_id {uuid} NOT NULL, \
                 kind TEXT NOT NULL CHECK (kind IN \
                   ('received', 'allocated', 'shipped', 'released', 'adjusted', 'reserved', 'unreserved')), \
                 quantity INTEGER NOT NULL CHECK (quantity <> 0), \
                 reason TEXT CHECK (length(reason) <= 255), \
                 {causes}\
                 actor_type TEXT, \
                 actor_id {uuid}, \
                 CHECK (kind IN ('received', 'adjusted') OR quantity > 0), \
                 CHECK (kind <> 'adjusted' OR reason IS NOT NULL)"
            ),
        )
        .await?;
        exec(
            manager,
            "CREATE INDEX stock_movements_store_level_idx ON stock_movements (store_id, stock_level_id, id DESC)",
        )
        .await?;
        exec(
            manager,
            "CREATE INDEX stock_movements_store_kind_idx ON stock_movements (store_id, kind, id DESC)",
        )
        .await?;
        for (column, target) in CAUSES {
            tenant_fk(manager, "stock_movements", column, target).await?;
        }

        // Triggers, because every migrate grants the app role write access again.
        match d {
            Dialect::Postgres => {
                exec(
                    manager,
                    "CREATE OR REPLACE FUNCTION stock_movements_append_only() RETURNS trigger \
                     LANGUAGE plpgsql AS $$ \
                     BEGIN \
                       RAISE EXCEPTION 'stock_movements is append-only'; \
                     END; \
                     $$",
                )
                .await?;
                exec(
                    manager,
                    "CREATE TRIGGER stock_movements_append_only \
                     BEFORE UPDATE OR DELETE OR TRUNCATE ON stock_movements \
                     FOR EACH STATEMENT EXECUTE FUNCTION stock_movements_append_only()",
                )
                .await?;
            }
            Dialect::Sqlite => {
                for event in ["UPDATE", "DELETE"] {
                    let name = event.to_ascii_lowercase();
                    exec(
                        manager,
                        &format!(
                            "CREATE TRIGGER stock_movements_no_{name} BEFORE {event} ON stock_movements \
                             BEGIN SELECT RAISE(ABORT, 'stock_movements is append-only'); END"
                        ),
                    )
                    .await?;
                }
                // INSERT OR REPLACE would otherwise drop the old row without firing DELETE.
                exec(
                    manager,
                    "CREATE TRIGGER stock_movements_no_replace BEFORE INSERT ON stock_movements \
                     WHEN EXISTS (SELECT 1 FROM stock_movements m \
                       WHERE m.store_id = NEW.store_id AND m.id = NEW.id) \
                     BEGIN SELECT RAISE(ABORT, 'stock_movements is append-only'); END",
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        exec(manager, "DROP TABLE IF EXISTS stock_movements").await?;
        if dialect_of(manager) == Dialect::Postgres {
            exec(
                manager,
                "DROP FUNCTION IF EXISTS stock_movements_append_only()",
            )
            .await?;
        }
        Ok(())
    }
}
