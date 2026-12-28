use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "addresses")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub owner_type: String,
    pub customer_id: Option<Uuid>,
    pub company_id: Option<Uuid>,
    pub seller_id: Option<Uuid>,
    pub label: Option<String>,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub company: Option<String>,
    pub address1: Option<String>,
    pub address2: Option<String>,
    pub city: String,
    pub postal_code: Option<String>,
    pub country_code: String,
    pub state_code: Option<String>,
    pub state_name: Option<String>,
    pub phone: Option<String>,
    pub alternative_phone: Option<String>,
    pub quick_checkout: bool,
    pub business: bool,
    pub deleted_at: Option<String>,
    pub metadata: Json,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
