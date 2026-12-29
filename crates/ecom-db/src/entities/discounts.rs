use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "discounts")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub cart_id: Option<Uuid>,
    pub order_id: Option<Uuid>,
    pub line_item_id: Option<Uuid>,
    pub fulfillment_id: Option<Uuid>,
    pub kind: String,
    pub scope: String,
    pub promotion_id: Option<Uuid>,
    pub promotion_action_id: Option<Uuid>,
    pub label: String,
    pub code: Option<String>,
    pub currency: String,
    pub amount: Decimal,
    pub value: Option<Decimal>,
    pub value_type: Option<String>,
    pub metadata: Json,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
