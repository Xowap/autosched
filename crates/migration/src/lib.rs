//! `autosched-migration` — sea-orm-migration migrations for the Autosched
//! SQLite database (schema of `docs/spec/01-data-model.md`).
//!
//! One file per migration, named `mYYYYMMDD_NNNNNN_<name>.rs`, registered in
//! [`Migrator::migrations`]. Never edit a committed migration; add a new one.
pub use sea_orm_migration::prelude::*;

mod m20261027_000001_initial_schema;
mod m20261027_000002_estimation_cache_keys;
mod m20261027_000003_one_position_space;
mod m20261027_000004_multi_account;
mod m20261027_000005_job_runs_and_logs;
mod m20261028_000006_issue_state_id;
mod m20261119_000007_snooze;

/// All migrations of the Autosched database, in application order.
pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20261027_000001_initial_schema::Migration),
            Box::new(m20261027_000002_estimation_cache_keys::Migration),
            Box::new(m20261027_000003_one_position_space::Migration),
            Box::new(m20261027_000004_multi_account::Migration),
            Box::new(m20261027_000005_job_runs_and_logs::Migration),
            Box::new(m20261028_000006_issue_state_id::Migration),
            Box::new(m20261119_000007_snooze::Migration),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrator_exposes_every_migration_in_order() {
        let migrations = Migrator::migrations();
        let names: Vec<&str> = migrations.iter().map(|m| m.name()).collect();
        assert_eq!(
            names,
            vec![
                "m20261027_000001_initial_schema",
                "m20261027_000002_estimation_cache_keys",
                "m20261027_000003_one_position_space",
                "m20261027_000004_multi_account",
                "m20261027_000005_job_runs_and_logs",
                "m20261028_000006_issue_state_id",
                "m20261119_000007_snooze",
            ]
        );
    }
}
