use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "seller_requirement_submissions")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub seller_id: Uuid,
    pub seller_requirement_id: Uuid,
    pub status: String,
    pub note: Option<String>,
    pub review_note: Option<String>,
    pub reference: Option<String>,
    pub file_id: Option<Uuid>,
    pub submitted_by_type: Option<String>,
    pub submitted_by_id: Option<Uuid>,
    pub reviewed_by_type: Option<String>,
    pub reviewed_by_id: Option<Uuid>,
    pub reviewed_at: Option<String>,
    pub metadata: Json,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
