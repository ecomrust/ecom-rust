use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "tax_exemption_certificates")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub store_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub company_id: Uuid,
    pub tax_exemption_reason_id: Uuid,
    pub certificate_number: String,
    pub country_code: Option<String>,
    pub state_code: Option<String>,
    pub issuing_authority: Option<String>,
    pub issued_at: Option<String>,
    pub expires_at: Option<String>,
    pub status: String,
    pub verified_at: Option<String>,
    pub document_file_id: Option<Uuid>,
    pub stage: Option<String>,
    pub metadata: Json,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
