use crate::dialect::{Dialect, money_amount_column, money_currency_column};
use crate::schema::{
    TenantOpts, bool_ty, dialect_of, exec, tenant_fk, tenant_table, tenant_unique,
};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

struct Types {
    uuid: &'static str,
    ts: &'static str,
    bool_ty: &'static str,
    bool_true: &'static str,
    bool_false: &'static str,
    money: &'static str,
    currency: String,
}

fn types(d: Dialect) -> Types {
    let (uuid, ts, bool_true, bool_false) = match d {
        Dialect::Postgres => ("uuid", "timestamptz", "TRUE", "FALSE"),
        Dialect::Sqlite => ("BLOB", "TEXT", "1", "0"),
    };
    let currency = match d {
        Dialect::Postgres => money_currency_column(d).to_string(),
        Dialect::Sqlite => "TEXT CHECK (length(currency) = 3)".to_string(),
    };
    Types {
        uuid,
        ts,
        bool_ty: bool_ty(d),
        bool_true,
        bool_false,
        money: money_amount_column(d),
        currency,
    }
}

async fn table(
    manager: &SchemaManager<'_>,
    name: &str,
    deleted_at: bool,
    metadata: bool,
    extra: &str,
) -> Result<(), DbErr> {
    tenant_table(
        manager,
        name,
        TenantOpts {
            deleted_at,
            metadata,
        },
        extra,
    )
    .await
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let d = dialect_of(manager);
        let t = types(d);

        table(
            manager,
            "files",
            true,
            true,
            &format!(
                "visibility TEXT NOT NULL CHECK (visibility IN ('public', 'private')), \
                 storage_key TEXT NOT NULL, \
                 filename TEXT NOT NULL, \
                 content_type TEXT NOT NULL, \
                 byte_size BIGINT NOT NULL, \
                 checksum TEXT, \
                 status TEXT NOT NULL DEFAULT 'pending' \
                    CHECK (status IN ('pending', 'ready', 'rejected')), \
                 uploaded_by_type TEXT, \
                 uploaded_by_id {uuid}, \
                 seller_id {uuid}, \
                 width INTEGER, \
                 height INTEGER, \
                 attached_at {ts}",
                uuid = t.uuid,
                ts = t.ts
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "files",
            "files_store_storage_key",
            "store_id, storage_key",
            None,
        )
        .await?;

        table(
            manager,
            "products",
            true,
            true,
            &format!(
                "seller_id {uuid}, \
                 name TEXT NOT NULL, \
                 description TEXT, \
                 slug TEXT NOT NULL, \
                 status TEXT NOT NULL DEFAULT 'draft' \
                    CHECK (status IN ('draft', 'active', 'archived')), \
                 tax_category_id {uuid}, \
                 default_variant_id {uuid}",
                uuid = t.uuid
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "products",
            "products_store_slug_live",
            "store_id, slug",
            Some("deleted_at IS NULL"),
        )
        .await?;

        table(
            manager,
            "variants",
            true,
            true,
            &format!(
                "product_id {uuid} NOT NULL, \
                 position INTEGER NOT NULL DEFAULT 0, \
                 sku TEXT, \
                 track_inventory {bool_ty} NOT NULL DEFAULT {bool_true}, \
                 tax_category_id {uuid}, \
                 seller_id {uuid}",
                uuid = t.uuid,
                bool_ty = t.bool_ty,
                bool_true = t.bool_true
            ),
        )
        .await?;
        tenant_fk(manager, "variants", "product_id", "products").await?;

        table(
            manager,
            "option_types",
            false,
            true,
            &format!(
                "name TEXT NOT NULL, \
                 label TEXT NOT NULL, \
                 kind TEXT NOT NULL DEFAULT 'dropdown', \
                 filterable {bool_ty} NOT NULL DEFAULT {bool_true}, \
                 position INTEGER NOT NULL DEFAULT 0",
                bool_ty = t.bool_ty,
                bool_true = t.bool_true
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "option_types",
            "option_types_store_name",
            "store_id, name",
            None,
        )
        .await?;

        table(
            manager,
            "option_values",
            false,
            true,
            &format!(
                "option_type_id {uuid} NOT NULL, \
                 name TEXT NOT NULL, \
                 label TEXT NOT NULL, \
                 color_code TEXT, \
                 position INTEGER NOT NULL DEFAULT 0, \
                 image_file_id {uuid}",
                uuid = t.uuid
            ),
        )
        .await?;
        tenant_fk(manager, "option_values", "option_type_id", "option_types").await?;
        tenant_unique(
            manager,
            "option_values",
            "option_values_store_type_name",
            "store_id, option_type_id, name",
            None,
        )
        .await?;

        table(
            manager,
            "product_option_types",
            false,
            false,
            &format!(
                "product_id {uuid} NOT NULL, \
                 option_type_id {uuid} NOT NULL, \
                 position INTEGER NOT NULL DEFAULT 0",
                uuid = t.uuid
            ),
        )
        .await?;
        tenant_fk(manager, "product_option_types", "product_id", "products").await?;
        tenant_fk(
            manager,
            "product_option_types",
            "option_type_id",
            "option_types",
        )
        .await?;
        tenant_unique(
            manager,
            "product_option_types",
            "product_option_types_store_product_type",
            "store_id, product_id, option_type_id",
            None,
        )
        .await?;

        table(
            manager,
            "variant_option_values",
            false,
            false,
            &format!(
                "variant_id {uuid} NOT NULL, \
                 option_type_id {uuid} NOT NULL, \
                 option_value_id {uuid} NOT NULL",
                uuid = t.uuid
            ),
        )
        .await?;
        tenant_fk(manager, "variant_option_values", "variant_id", "variants").await?;
        tenant_unique(
            manager,
            "variant_option_values",
            "variant_option_values_store_variant_type",
            "store_id, variant_id, option_type_id",
            None,
        )
        .await?;

        table(
            manager,
            "categories",
            false,
            true,
            &format!(
                "parent_id {uuid}, \
                 position INTEGER NOT NULL DEFAULT 0, \
                 depth INTEGER NOT NULL DEFAULT 0, \
                 name TEXT NOT NULL, \
                 pretty_name TEXT NOT NULL, \
                 permalink TEXT NOT NULL, \
                 description TEXT, \
                 hide_from_nav {bool_ty} NOT NULL DEFAULT {bool_false}",
                uuid = t.uuid,
                bool_ty = t.bool_ty,
                bool_false = t.bool_false
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "categories",
            "categories_store_permalink",
            "store_id, permalink",
            None,
        )
        .await?;

        table(
            manager,
            "category_paths",
            false,
            false,
            &format!(
                "ancestor_id {uuid} NOT NULL, \
                 descendant_id {uuid} NOT NULL, \
                 distance INTEGER NOT NULL",
                uuid = t.uuid
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "category_paths",
            "category_paths_store_ancestor_descendant",
            "store_id, ancestor_id, descendant_id",
            None,
        )
        .await?;

        table(
            manager,
            "product_categories",
            false,
            false,
            &format!(
                "product_id {uuid} NOT NULL, \
                 category_id {uuid} NOT NULL, \
                 position INTEGER NOT NULL DEFAULT 0",
                uuid = t.uuid
            ),
        )
        .await?;
        tenant_fk(manager, "product_categories", "product_id", "products").await?;
        tenant_fk(manager, "product_categories", "category_id", "categories").await?;
        tenant_unique(
            manager,
            "product_categories",
            "product_categories_store_category_product",
            "store_id, category_id, product_id",
            None,
        )
        .await?;

        table(
            manager,
            "media_items",
            false,
            true,
            &format!(
                "owner_type TEXT, \
                 product_id {uuid}, \
                 category_id {uuid}, \
                 media_type TEXT NOT NULL DEFAULT 'image', \
                 file_id {uuid}, \
                 alt TEXT, \
                 position INTEGER NOT NULL DEFAULT 0",
                uuid = t.uuid
            ),
        )
        .await?;
        tenant_fk(manager, "media_items", "file_id", "files").await?;
        tenant_fk(manager, "media_items", "product_id", "products").await?;

        table(
            manager,
            "variant_media_items",
            false,
            false,
            &format!(
                "variant_id {uuid} NOT NULL, \
                 media_id {uuid} NOT NULL",
                uuid = t.uuid
            ),
        )
        .await?;
        tenant_fk(manager, "variant_media_items", "variant_id", "variants").await?;
        tenant_fk(manager, "variant_media_items", "media_id", "media_items").await?;
        tenant_unique(
            manager,
            "variant_media_items",
            "variant_media_items_store_variant_media",
            "store_id, variant_id, media_id",
            None,
        )
        .await?;

        table(
            manager,
            "slug_histories",
            false,
            false,
            &format!(
                "resource_type TEXT NOT NULL \
                    CHECK (resource_type IN ('product', 'category')), \
                 resource_id {uuid} NOT NULL, \
                 locale TEXT NOT NULL DEFAULT '', \
                 slug TEXT NOT NULL",
                uuid = t.uuid
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "slug_histories",
            "slug_histories_store_type_locale_slug",
            "store_id, resource_type, locale, slug",
            None,
        )
        .await?;

        table(
            manager,
            "product_publications",
            false,
            false,
            &format!(
                "product_id {uuid} NOT NULL, \
                 channel_id {uuid} NOT NULL, \
                 published_at {ts}, \
                 unpublished_at {ts}, \
                 announced {bool_ty} NOT NULL DEFAULT {bool_false}",
                uuid = t.uuid,
                ts = t.ts,
                bool_ty = t.bool_ty,
                bool_false = t.bool_false
            ),
        )
        .await?;
        tenant_fk(manager, "product_publications", "product_id", "products").await?;
        tenant_fk(manager, "product_publications", "channel_id", "channels").await?;
        tenant_unique(
            manager,
            "product_publications",
            "product_publications_store_product_channel",
            "store_id, product_id, channel_id",
            None,
        )
        .await?;

        table(
            manager,
            "category_publications",
            false,
            false,
            &format!(
                "category_id {uuid} NOT NULL, \
                 channel_id {uuid} NOT NULL, \
                 published_at {ts}, \
                 unpublished_at {ts}, \
                 announced {bool_ty} NOT NULL DEFAULT {bool_false}",
                uuid = t.uuid,
                ts = t.ts,
                bool_ty = t.bool_ty,
                bool_false = t.bool_false
            ),
        )
        .await?;
        tenant_fk(
            manager,
            "category_publications",
            "category_id",
            "categories",
        )
        .await?;
        tenant_fk(manager, "category_publications", "channel_id", "channels").await?;
        tenant_unique(
            manager,
            "category_publications",
            "category_publications_store_category_channel",
            "store_id, category_id, channel_id",
            None,
        )
        .await?;

        let search_extra = match d {
            Dialect::Postgres => format!(
                "product_id {uuid} NOT NULL, \
                 locale TEXT NOT NULL, \
                 title TEXT NOT NULL, \
                 body TEXT NOT NULL, \
                 version BIGINT NOT NULL, \
                 document tsvector GENERATED ALWAYS AS ( \
                    setweight(to_tsvector('simple', coalesce(title, '')), 'A') || \
                    setweight(to_tsvector('simple', coalesce(body, '')), 'B') \
                 ) STORED",
                uuid = t.uuid
            ),
            Dialect::Sqlite => format!(
                "product_id {uuid} NOT NULL, \
                 locale TEXT NOT NULL, \
                 title TEXT NOT NULL, \
                 body TEXT NOT NULL, \
                 version BIGINT NOT NULL",
                uuid = t.uuid
            ),
        };
        table(manager, "search_documents", false, false, &search_extra).await?;
        tenant_fk(manager, "search_documents", "product_id", "products").await?;
        tenant_unique(
            manager,
            "search_documents",
            "search_documents_store_product_locale",
            "store_id, product_id, locale",
            None,
        )
        .await?;
        if d == Dialect::Postgres {
            exec(
                manager,
                "CREATE INDEX search_documents_document_gin ON search_documents USING GIN (document)",
            )
            .await?;
        } else {
            exec(
                manager,
                "CREATE VIRTUAL TABLE search_documents_fts USING fts5(\
                    store_id UNINDEXED, \
                    document_id UNINDEXED, \
                    title, \
                    body\
                )",
            )
            .await?;
        }

        table(
            manager,
            "prices",
            true,
            false,
            &format!(
                "variant_id {uuid} NOT NULL, \
                 price_list_id {uuid}, \
                 currency {currency} NOT NULL, \
                 amount {money}, \
                 compare_at_amount {money}, \
                 min_quantity INTEGER NOT NULL DEFAULT 1",
                uuid = t.uuid,
                currency = t.currency,
                money = t.money
            ),
        )
        .await?;
        tenant_fk(manager, "prices", "variant_id", "variants").await?;
        tenant_unique(
            manager,
            "prices",
            "prices_store_variant_currency_base",
            "store_id, variant_id, currency",
            Some("price_list_id IS NULL AND deleted_at IS NULL"),
        )
        .await?;

        table(
            manager,
            "stock_locations",
            true,
            false,
            &format!(
                "seller_id {uuid}, \
                 name TEXT NOT NULL, \
                 kind TEXT NOT NULL DEFAULT 'warehouse', \
                 is_default {bool_ty} NOT NULL DEFAULT {bool_false}, \
                 active {bool_ty} NOT NULL DEFAULT {bool_true}",
                uuid = t.uuid,
                bool_ty = t.bool_ty,
                bool_false = t.bool_false,
                bool_true = t.bool_true
            ),
        )
        .await?;
        tenant_unique(
            manager,
            "stock_locations",
            "stock_locations_store_default",
            "store_id",
            Some("is_default AND seller_id IS NULL AND deleted_at IS NULL"),
        )
        .await?;

        table(
            manager,
            "stock_levels",
            true,
            true,
            &format!(
                "stock_location_id {uuid} NOT NULL, \
                 variant_id {uuid} NOT NULL, \
                 count_on_hand INTEGER NOT NULL DEFAULT 0, \
                 allocated_count INTEGER NOT NULL DEFAULT 0, \
                 reserved_count INTEGER NOT NULL DEFAULT 0, \
                 incoming_count INTEGER NOT NULL DEFAULT 0, \
                 backorderable {bool_ty} NOT NULL DEFAULT {bool_false}",
                uuid = t.uuid,
                bool_ty = t.bool_ty,
                bool_false = t.bool_false
            ),
        )
        .await?;
        tenant_fk(
            manager,
            "stock_levels",
            "stock_location_id",
            "stock_locations",
        )
        .await?;
        tenant_fk(manager, "stock_levels", "variant_id", "variants").await?;
        tenant_unique(
            manager,
            "stock_levels",
            "stock_levels_store_variant_location_live",
            "store_id, variant_id, stock_location_id",
            Some("deleted_at IS NULL"),
        )
        .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in [
            "stock_levels",
            "stock_locations",
            "prices",
            "search_documents_fts",
            "search_documents",
            "category_publications",
            "product_publications",
            "slug_histories",
            "variant_media_items",
            "media_items",
            "product_categories",
            "category_paths",
            "categories",
            "variant_option_values",
            "product_option_types",
            "option_values",
            "option_types",
            "variants",
            "products",
            "files",
        ] {
            exec(manager, &format!("DROP TABLE IF EXISTS {table}")).await?;
        }
        Ok(())
    }
}
