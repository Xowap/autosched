//! `autosched-migration` — sea-orm-migration migrations for the Autosched
//! SQLite database (schema of `docs/spec/01-data-model.md`).
//!
//! One file per migration, named `mYYYYMMDD_NNNNNN_<name>.rs`, registered in
//! [`Migrator::migrations`]. Never edit a committed migration; add a new one.
pub use sea_orm_migration::prelude::*;

mod m20261027_000001_initial_schema;

/// All migrations of the Autosched database, in application order.
pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(m20261027_000001_initial_schema::Migration)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrator_exposes_the_initial_schema() {
        let migrations = Migrator::migrations();
        let names: Vec<&str> = migrations.iter().map(|m| m.name()).collect();
        assert_eq!(names, vec!["m20261027_000001_initial_schema"]);
    }
}
