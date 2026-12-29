use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "fulfillments")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub cart_id: Option<Uuid>,
    pub order_id: Option<Uuid>,
    pub sequence: Option<i32>,
    pub number: Option<String>,
    pub stock_location_id: Uuid,
    pub address_id: Option<Uuid>,
    pub delivery_profile_id: Option<Uuid>,
    pub status: String,
    pub fulfillment_type: String,
    pub currency: String,
    pub cost: Decimal,
    pub discount_total: Decimal,
    pub fee_total: Decimal,
    pub pre_tax_amount: Decimal,
    pub included_tax_total: Decimal,
    pub additional_tax_total: Decimal,
    pub dispatch_claimed_at: Option<String>,
    pub fulfilled_at: Option<String>,
    pub delivered_at: Option<String>,
    pub canceled_at: Option<String>,
    pub lock_version: i32,
    pub metadata: Json,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
