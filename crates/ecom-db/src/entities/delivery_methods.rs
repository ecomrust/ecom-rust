use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "delivery_methods")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub name: String,
    pub code: Option<String>,
    pub active: bool,
    pub storefront_visible: bool,
    pub is_default: bool,
    pub delivery_profile_id: Option<Uuid>,
    pub delivery_zone_id: Option<Uuid>,
    pub fulfillment_type: String,
    pub calculator_kind: String,
    pub calculator_config: Json,
    pub estimated_transit_business_days_min: Option<i32>,
    pub estimated_transit_business_days_max: Option<i32>,
    pub deleted_at: Option<String>,
    pub metadata: Json,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
