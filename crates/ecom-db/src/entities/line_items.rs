use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "line_items")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub cart_id: Option<Uuid>,
    pub order_id: Option<Uuid>,
    pub source_line_item_id: Option<Uuid>,
    pub variant_id: Uuid,
    pub product_id: Uuid,
    pub seller_id: Option<Uuid>,
    pub quantity: i32,
    pub currency: String,
    pub price: Decimal,
    pub compare_at_price: Option<Decimal>,
    pub price_list_id: Option<Uuid>,
    pub price_source: String,
    pub tax_category_id: Option<Uuid>,
    pub name: String,
    pub sku: Option<String>,
    pub options_text: Option<String>,
    pub match_key: Vec<u8>,
    pub discount_total: Decimal,
    pub manual_discount_total: Decimal,
    pub fee_total: Decimal,
    pub included_tax_total: Decimal,
    pub additional_tax_total: Decimal,
    pub adjustment_total: Decimal,
    pub pre_tax_amount: Decimal,
    pub metadata: Json,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
