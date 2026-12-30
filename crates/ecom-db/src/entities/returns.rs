use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "returns")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub number: String,
    pub order_id: Uuid,
    pub stock_location_id: Uuid,
    pub reason_id: Option<Uuid>,
    pub status: String,
    pub currency: String,
    pub memo: Option<String>,
    pub cancel_reason: Option<String>,
    pub refund_method: Option<String>,
    pub settlement_amount: Option<Decimal>,
    pub settlement_status: Option<String>,
    pub created_by_type: Option<String>,
    pub created_by_id: Option<Uuid>,
    pub approved_by_type: Option<String>,
    pub approved_by_id: Option<Uuid>,
    pub approved_at: Option<String>,
    pub received_at: Option<String>,
    pub refunded_at: Option<String>,
    pub canceled_at: Option<String>,
    pub metadata: Json,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
