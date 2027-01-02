use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "seller_transfers")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub seller_id: Uuid,
    pub order_id: Uuid,
    pub payout_id: Option<Uuid>,
    pub kind: String,
    pub reversed_from_id: Option<Uuid>,
    pub refund_id: Option<Uuid>,
    pub amount: Decimal,
    pub currency: String,
    pub settled_amount: Decimal,
    pub settled_currency: String,
    pub status: String,
    pub provider: String,
    pub reference: Option<String>,
    pub provider_data: Json,
    pub attempts: i32,
    pub sent_at: Option<String>,
    pub last_error: Option<String>,
    pub completed_at: Option<String>,
    pub stage: Option<String>,
    pub metadata: Json,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
