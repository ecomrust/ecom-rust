use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "refunds")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub payment_id: Uuid,
    pub order_id: Option<Uuid>,
    pub amount: Decimal,
    pub tax_amount: Decimal,
    pub currency: String,
    pub status: String,
    pub refund_reason_id: Option<Uuid>,
    pub provider_reference: Option<String>,
    pub failure_message: Option<String>,
    pub submitted_at: Option<String>,
    pub attempts: i32,
    pub outcome_unknown: bool,
    pub originator_type: Option<String>,
    pub return_id: Option<Uuid>,
    pub refunder_type: Option<String>,
    pub refunder_id: Option<Uuid>,
    pub metadata: Json,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
