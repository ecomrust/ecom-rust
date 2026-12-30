use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "delivery_rates")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub cart_id: Option<Uuid>,
    pub order_id: Option<Uuid>,
    pub fulfillment_id: Uuid,
    pub stock_location_id: Option<Uuid>,
    pub delivery_profile_id: Option<Uuid>,
    pub delivery_method_id: Uuid,
    pub fulfillment_type: String,
    pub name: String,
    pub cost: Decimal,
    pub currency: String,
    pub selected: bool,
    pub estimated_delivery_date: Option<String>,
    pub metadata: Json,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
