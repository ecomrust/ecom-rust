use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "invitations")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub audience: String,
    pub seller_id: Option<Uuid>,
    pub company_id: Option<Uuid>,
    pub role_id: Uuid,
    pub email: String,
    pub token_digest: Vec<u8>,
    pub status: String,
    pub expires_at: String,
    pub accepted_at: Option<String>,
    pub inviter_type: String,
    pub inviter_id: Option<Uuid>,
    pub invitee_customer_id: Option<Uuid>,
    pub send_count: i32,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
