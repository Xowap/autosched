//! `snooze` — tickets the user deferred to the next working morning
//! (`docs/spec/03-work-sequences.md` §Snoozed tickets).

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "snooze")]
pub struct Model {
    /// The snoozed issue (a ticket, not necessarily a sequence root).
    #[sea_orm(primary_key, auto_increment = false)]
    pub issue_id: String,
    /// When the snooze ends (the next working day's start).
    #[sea_orm(column_type = "Text")]
    pub until: DateTimeUtc,
    /// When it was set.
    #[sea_orm(column_type = "Text")]
    pub snoozed_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
