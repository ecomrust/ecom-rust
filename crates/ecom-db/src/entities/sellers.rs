use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "sellers")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub name: String,
    pub slug: String,
    pub status: String,
    pub status_note: Option<String>,
    pub legal_name: Option<String>,
    pub registration_number: Option<String>,
    pub contact_email: Option<String>,
    pub billing_email: Option<String>,
    pub about: Option<String>,
    pub billing_address_id: Option<Uuid>,
    pub logo_file_id: Option<Uuid>,
    pub square_logo_file_id: Option<Uuid>,
    pub cover_photo_file_id: Option<Uuid>,
    pub terms_accepted_at: Option<String>,
    pub holiday_mode_until: Option<String>,
    pub holiday_ended_announced: bool,
    pub tax_remittance: String,
    pub payouts_schedule_interval: Option<String>,
    pub minimum_payout_amount: Option<Decimal>,
    pub minimum_payout_amount_currency: Option<String>,
    pub payout_provider: Option<String>,
    pub payout_account_state: String,
    pub payout_account_message: Option<String>,
    pub payouts_enabled_at: Option<String>,
    pub approved_at: Option<String>,
    pub lock_version: i32,
    pub stage: Option<String>,
    pub deleted_at: Option<String>,
    pub metadata: Json,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
