use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "product_submissions")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub product_id: Uuid,
    pub status: String,
    pub reason: Option<String>,
    pub submitted_by_type: Option<String>,
    pub submitted_by_id: Option<Uuid>,
    pub reviewed_by_type: Option<String>,
    pub reviewed_by_id: Option<Uuid>,
    pub reviewed_at: Option<String>,
    pub review_note: Option<String>,
    pub auto_approved: bool,
    pub metadata: Json,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
