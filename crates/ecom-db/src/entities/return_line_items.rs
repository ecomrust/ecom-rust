use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "return_line_items")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub return_id: Uuid,
    pub fulfillment_item_id: Uuid,
    pub line_item_id: Uuid,
    pub variant_id: Uuid,
    pub quantity: i32,
    pub received_quantity: i32,
    pub resellable_quantity: i32,
    pub pre_tax_amount: Decimal,
    pub included_tax_total: Decimal,
    pub additional_tax_total: Decimal,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
