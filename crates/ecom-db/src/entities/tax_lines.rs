use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "tax_lines")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub cart_id: Option<Uuid>,
    pub order_id: Option<Uuid>,
    pub target_type: String,
    pub line_item_id: Option<Uuid>,
    pub fulfillment_id: Option<Uuid>,
    pub fee_id: Option<Uuid>,
    pub return_line_item_id: Option<Uuid>,
    pub tax_rate_id: Option<Uuid>,
    pub original_tax_line_id: Option<Uuid>,
    pub post_sale_id: Option<Uuid>,
    pub currency: String,
    pub amount: Decimal,
    pub rate: Decimal,
    pub label: String,
    pub included: bool,
    pub credit: bool,
    pub taxability_reason: String,
    pub country_code: Option<String>,
    pub state_code: Option<String>,
    pub provider: String,
    pub data: Json,
    pub metadata: Json,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
