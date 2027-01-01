//! Database search, transactional email, and outbound webhooks.

pub mod csv;
pub mod email;
pub mod retry;
mod sql;
pub mod webhooks;

use ecom_db::Dialect;
use ecom_kernel::ports::dto::WorkflowError;
use ecom_kernel::ports::dto::{SearchPage, SearchRequest};
use ecom_kernel::ports::SearchPort;
use ecom_kernel::{Db, TenantContext};
use sea_orm::{ConnectionTrait, Statement};
use uuid::Uuid;

pub fn name() -> &'static str {
    "ecom-platform"
}

#[derive(Clone)]
pub struct DatabaseSearch {
    db: Db,
    plugins: Option<std::sync::Arc<ecom_kernel::Plugins>>,
}

impl DatabaseSearch {
    pub fn new(db: Db) -> Self {
        Self { db, plugins: None }
    }

    pub fn with_plugins(db: Db, plugins: std::sync::Arc<ecom_kernel::Plugins>) -> Self {
        Self {
            db,
            plugins: Some(plugins),
        }
    }
}

#[async_trait::async_trait]
impl SearchPort for DatabaseSearch {
    async fn search(
        &self,
        tenant: &TenantContext,
        req: &SearchRequest,
    ) -> Result<SearchPage, WorkflowError> {
        if let Some(plugins) = &self.plugins
            && !plugins.providers("search").await.is_empty()
        {
            let answer = plugins
                .invoke_provider(
                    tenant,
                    ecom_kernel::ProviderCall {
                        contract: "search".into(),
                        provider: "ecom.search:database".into(),
                        operation: "search".into(),
                        payload: serde_json::json!({
                            "scope": {
                                "audience": "storefront",
                                "catalog_ids": [],
                                "locale": "en",
                                "currency": "USD",
                                "prices_hidden": req.prices_hidden,
                            },
                            "query": req.query,
                            "filters": [],
                            "page": { "limit": 20 },
                        }),
                        ..Default::default()
                    },
                )
                .await
                .map_err(|err| WorkflowError::new(err.code, err.message))?;
            let mut product_ids = Vec::new();
            if let Some(ids) = answer.get("product_ids").and_then(|ids| ids.as_array()) {
                for id in ids {
                    let raw = id.as_str().ok_or_else(|| {
                        WorkflowError::new("plugin_unavailable", "search provider returned a bad id")
                    })?;
                    product_ids.push(Uuid::parse_str(raw).map_err(|_| {
                        WorkflowError::new("plugin_unavailable", "search provider returned a bad id")
                    })?);
                }
            }
            return Ok(SearchPage { product_ids });
        }
        self.database_search(tenant, req).await
    }

    async fn database_search(
        &self,
        tenant: &TenantContext,
        req: &SearchRequest,
    ) -> Result<SearchPage, WorkflowError> {
        let query = req.query.trim();
        if query.is_empty() {
            return Ok(SearchPage {
                product_ids: Vec::new(),
            });
        }
        let tx = self
            .db
            .begin_read(tenant)
            .await
            .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        let mut ids = document_hits(&tx, query).await?;
        for id in fallback_hits(&tx, query).await? {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        tx.commit()
            .await
            .map_err(|e| WorkflowError::new("internal_error", e.to_string()))?;
        Ok(SearchPage { product_ids: ids })
    }
}

async fn document_hits(tx: &ecom_kernel::Tx, query: &str) -> Result<Vec<Uuid>, WorkflowError> {
    match tx.dialect() {
        Dialect::Postgres => {
            let prefix = prefix_token(query);
            let sql = if prefix.is_some() {
                "SELECT product_id FROM search_documents WHERE store_id = $1::uuid AND (\
                   document @@ websearch_to_tsquery('simple', $2) \
                   OR document @@ to_tsquery('simple', $3))"
            } else {
                "SELECT product_id FROM search_documents WHERE store_id = $1::uuid AND \
                   document @@ websearch_to_tsquery('simple', $2)"
            };
            let mut values = vec![
                uuid_val(tx.dialect(), tx.store_id()),
                query.to_string().into(),
            ];
            if let Some(prefix) = prefix {
                values.push(prefix.into());
            }
            let rows = tx
                .conn()
                .query_all_raw(Statement::from_sql_and_values(
                    backend(tx.dialect()),
                    sql,
                    values,
                ))
                .await
                .map_err(db_err)?;
            collect_ids(tx.dialect(), &rows, "product_id")
        }
        Dialect::Sqlite => {
            let Some(match_query) = fts_prefix(query) else {
                return Ok(Vec::new());
            };
            let rows = tx
                .conn()
                .query_all_raw(Statement::from_sql_and_values(
                    backend(tx.dialect()),
                    "SELECT d.product_id FROM search_documents_fts f \
                     JOIN search_documents d ON d.store_id = f.store_id AND d.id = f.document_id \
                     WHERE d.store_id = ? AND search_documents_fts MATCH ?",
                    [uuid_val(tx.dialect(), tx.store_id()), match_query.into()],
                ))
                .await
                .map_err(db_err)?;
            collect_ids(tx.dialect(), &rows, "product_id")
        }
    }
}

async fn fallback_hits(tx: &ecom_kernel::Tx, query: &str) -> Result<Vec<Uuid>, WorkflowError> {
    let needle = format!("%{}%", query.to_lowercase());
    let sql = match tx.dialect() {
        Dialect::Postgres => {
            "SELECT p.id FROM products p \
             WHERE p.store_id = $1::uuid AND p.deleted_at IS NULL \
             AND NOT EXISTS (SELECT 1 FROM search_documents d WHERE d.store_id = p.store_id AND d.product_id = p.id) \
             AND (lower(p.name) LIKE $2 OR EXISTS (\
               SELECT 1 FROM variants v WHERE v.store_id = p.store_id AND v.product_id = p.id \
               AND v.deleted_at IS NULL AND lower(coalesce(v.sku, '')) LIKE $2))"
        }
        Dialect::Sqlite => {
            "SELECT p.id FROM products p \
             WHERE p.store_id = ? AND p.deleted_at IS NULL \
             AND NOT EXISTS (SELECT 1 FROM search_documents d WHERE d.store_id = p.store_id AND d.product_id = p.id) \
             AND (lower(p.name) LIKE ? OR EXISTS (\
               SELECT 1 FROM variants v WHERE v.store_id = p.store_id AND v.product_id = p.id \
               AND v.deleted_at IS NULL AND lower(coalesce(v.sku, '')) LIKE ?))"
        }
    };
    let values = match tx.dialect() {
        Dialect::Postgres => vec![uuid_val(tx.dialect(), tx.store_id()), needle.into()],
        Dialect::Sqlite => vec![
            uuid_val(tx.dialect(), tx.store_id()),
            needle.clone().into(),
            needle.into(),
        ],
    };
    let rows = tx
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            backend(tx.dialect()),
            sql,
            values,
        ))
        .await
        .map_err(db_err)?;
    collect_ids(tx.dialect(), &rows, "id")
}

fn prefix_token(query: &str) -> Option<String> {
    let token = query.trim();
    if token.is_empty() || !token.chars().all(|ch| ch.is_ascii_alphanumeric()) {
        return None;
    }
    Some(format!("{token}:*"))
}

fn fts_prefix(query: &str) -> Option<String> {
    let terms: Vec<String> = query
        .split_whitespace()
        .filter_map(|term| {
            let clean: String = term
                .chars()
                .filter(|ch| ch.is_ascii_alphanumeric())
                .collect();
            if clean.is_empty() {
                None
            } else {
                Some(format!("{clean}*"))
            }
        })
        .collect();
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" "))
    }
}

fn collect_ids(
    dialect: Dialect,
    rows: &[sea_orm::QueryResult],
    col: &str,
) -> Result<Vec<Uuid>, WorkflowError> {
    let mut ids = Vec::new();
    for row in rows {
        ids.push(parse_uuid(dialect, row, col).map_err(|e| WorkflowError::new("internal_error", e))?);
    }
    Ok(ids)
}

fn db_err(err: sea_orm::DbErr) -> WorkflowError {
    WorkflowError::new("internal_error", err.to_string())
}

fn backend(dialect: Dialect) -> sea_orm::DatabaseBackend {
    match dialect {
        Dialect::Postgres => sea_orm::DatabaseBackend::Postgres,
        Dialect::Sqlite => sea_orm::DatabaseBackend::Sqlite,
    }
}

fn uuid_val(dialect: Dialect, id: Uuid) -> sea_orm::Value {
    match dialect {
        Dialect::Postgres => id.to_string().into(),
        Dialect::Sqlite => id.as_bytes().to_vec().into(),
    }
}

fn parse_uuid(dialect: Dialect, row: &sea_orm::QueryResult, col: &str) -> Result<Uuid, String> {
    match dialect {
        Dialect::Postgres => {
            if let Ok(id) = row.try_get::<Uuid>("", col) {
                return Ok(id);
            }
            let raw: String = row.try_get("", col).map_err(|e| e.to_string())?;
            Uuid::parse_str(&raw).map_err(|e| e.to_string())
        }
        Dialect::Sqlite => {
            let raw: Vec<u8> = row.try_get("", col).map_err(|e| e.to_string())?;
            Uuid::from_slice(&raw).map_err(|e| e.to_string())
        }
    }
}
