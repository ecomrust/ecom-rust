mod m20261228_000001_bootstrap;
mod m20261228_000002_tenant_stores;
mod m20261228_000003_money_probe;

use sea_orm_migration::prelude::*;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20261228_000001_bootstrap::Migration),
            Box::new(m20261228_000002_tenant_stores::Migration),
            Box::new(m20261228_000003_money_probe::Migration),
        ]
    }
}
