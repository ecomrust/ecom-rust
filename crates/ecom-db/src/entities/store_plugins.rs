use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "store_plugins")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub plugin_id: Uuid,
    pub status: String,
    pub config: Json,
    pub config_version: String,
    pub revision: i64,
    pub connection_status: String,
    pub connection_error: Option<String>,
    pub connection_checked_at: Option<String>,
    pub replaced_emails: Json,
    pub call_log_enabled: bool,
    pub enabled_at: Option<String>,
    pub enabled_by_type: Option<String>,
    pub enabled_by_id: Option<Uuid>,
    pub disabled_at: Option<String>,
    pub metadata: Json,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
