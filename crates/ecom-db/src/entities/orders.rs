use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "orders")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub channel_id: Uuid,
    pub market_id: Uuid,
    pub token_hash: Vec<u8>,
    pub currency: String,
    pub locale: String,
    pub customer_id: Option<Uuid>,
    pub company_id: Option<Uuid>,
    pub email: Option<String>,
    pub ship_address_id: Option<Uuid>,
    pub bill_address_id: Option<Uuid>,
    pub preferred_stock_location_id: Option<Uuid>,
    pub coupon_code: Option<String>,
    pub gift_card_id: Option<Uuid>,
    pub po_number: Option<String>,
    pub po_document_file_id: Option<Uuid>,
    pub customer_note: Option<String>,
    pub accept_marketing: bool,
    pub signup_for_an_account: bool,
    pub last_ip_address: Option<String>,
    pub token_nonce: Vec<u8>,
    pub lock_version: i32,
    pub totals_stale: bool,
    pub total_quantity: i32,
    pub item_total: Decimal,
    pub delivery_total: Decimal,
    pub discount_total: Decimal,
    pub manual_discount_total: Decimal,
    pub fee_total: Decimal,
    pub included_tax_total: Decimal,
    pub additional_tax_total: Decimal,
    pub adjustment_total: Decimal,
    pub total: Decimal,
    pub payment_total: Decimal,
    pub delivery_method_id: Option<Uuid>,
    pub number: String,
    pub status: String,
    pub payment_status: String,
    pub fulfillment_status: Option<String>,
    pub cart_id: Option<Uuid>,
    pub order_group_id: Option<Uuid>,
    pub seller_id: Option<Uuid>,
    pub commission_amount_total: Decimal,
    pub commission_tax_total: Decimal,
    pub commission_total: Decimal,
    pub completed_at: Option<String>,
    pub canceled_at: Option<String>,
    pub metadata: Json,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
