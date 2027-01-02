use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "seller_payouts")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub seller_id: Uuid,
    pub amount: Decimal,
    pub currency: String,
    pub status: String,
    pub period_start: String,
    pub period_end: String,
    pub provider: String,
    pub reference: Option<String>,
    pub provider_data: Json,
    pub transfers_count: i32,
    pub sent_at: Option<String>,
    pub failure_message: Option<String>,
    pub completed_at: Option<String>,
    pub completed_by_type: Option<String>,
    pub completed_by_id: Option<Uuid>,
    pub stage: Option<String>,
    pub metadata: Json,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
