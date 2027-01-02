use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "order_groups")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub number: String,
    pub cart_id: Option<Uuid>,
    pub customer_id: Option<Uuid>,
    pub email: Option<String>,
    pub currency: String,
    pub ship_address_id: Option<Uuid>,
    pub bill_address_id: Option<Uuid>,
    pub token_nonce: Vec<u8>,
    pub token_hash: Vec<u8>,
    pub guest_access: bool,
    pub completed_at: Option<String>,
    pub confirmation_delivered: bool,
    pub store_owner_notification_delivered: bool,
    pub metadata: Json,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
