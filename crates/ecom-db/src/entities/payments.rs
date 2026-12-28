use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "payments")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub cart_id: Option<Uuid>,
    pub order_id: Option<Uuid>,
    pub order_group_id: Option<Uuid>,
    pub payment_method_id: Uuid,
    pub amount: Decimal,
    pub currency: String,
    pub status: String,
    pub operation: Option<String>,
    pub operation_id: Option<Uuid>,
    pub operation_started_at: Option<String>,
    pub operation_sent_at: Option<String>,
    pub previous_status: Option<String>,
    pub attempt: i32,
    pub outcome_unknown: bool,
    pub wasm_provider_ms: Option<i32>,
    pub metadata: Json,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
