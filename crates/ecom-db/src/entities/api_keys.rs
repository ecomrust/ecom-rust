use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "api_keys")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub name: String,
    pub kind: String,
    pub token_digest: Vec<u8>,
    pub token_prefix: String,
    pub public_token: Option<String>,
    pub scopes: Json,
    pub channel_id: Option<Uuid>,
    pub server_side: bool,
    pub status: String,
    pub created_by_type: String,
    pub created_by_id: Option<Uuid>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
