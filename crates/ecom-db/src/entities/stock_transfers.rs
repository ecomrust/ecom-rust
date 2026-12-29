use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "stock_transfers")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub number: String,
    pub status: String,
    pub source_location_id: Uuid,
    pub destination_location_id: Uuid,
    pub reference: Option<String>,
    pub notes: Option<String>,
    pub shipped_at: Option<String>,
    pub received_at: Option<String>,
    pub closed_short_at: Option<String>,
    pub close_reason: Option<String>,
    pub created_by_type: Option<String>,
    pub created_by_id: Option<Uuid>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
