//! `snooze` repository — tickets deferred to the next working morning
//! (`docs/spec/03-work-sequences.md` §Snoozed tickets).

use sea_orm::entity::prelude::*;
use sea_orm::{ConnectionTrait, QueryOrder, Set};

use crate::entity;
use crate::error::Result;
use crate::row::SnoozeRow;

/// Snooze `issue_id` until `until`. Idempotent: snoozing again moves the end
/// (and the start) instead of failing.
pub async fn snooze<C>(
    db: &C,
    issue_id: &str,
    until: DateTimeUtc,
    now: DateTimeUtc,
) -> Result<SnoozeRow>
where
    C: ConnectionTrait,
{
    let active = entity::snooze::ActiveModel {
        issue_id: Set(issue_id.to_owned()),
        until: Set(until),
        snoozed_at: Set(now),
    };
    entity::snooze::Entity::insert(active)
        .on_conflict(
            sea_orm::sea_query::OnConflict::column(entity::snooze::Column::IssueId)
                .update_columns([
                    entity::snooze::Column::Until,
                    entity::snooze::Column::SnoozedAt,
                ])
                .to_owned(),
        )
        .exec_without_returning(db)
        .await?;

    Ok(SnoozeRow {
        issue_id: issue_id.to_owned(),
        until,
        snoozed_at: now,
    })
}

/// End the snooze of `issue_id` ("Unsnooze"). Returns whether a row was
/// removed.
pub async fn unsnooze<C>(db: &C, issue_id: &str) -> Result<bool>
where
    C: ConnectionTrait,
{
    let result = entity::snooze::Entity::delete_by_id(issue_id.to_owned())
        .exec(db)
        .await?;
    Ok(result.rows_affected > 0)
}

/// Every still-active snooze at `now`, ordered by issue id.
///
/// The rows are small — at most one per ticket ever snoozed — so the end is
/// compared here rather than in SQL, where the timestamps are `TEXT`: the
/// comparison is then the same `DateTime` comparison the caller uses.
pub async fn active<C>(db: &C, now: DateTimeUtc) -> Result<Vec<SnoozeRow>>
where
    C: ConnectionTrait,
{
    Ok(list(db)
        .await?
        .into_iter()
        .filter(|row| row.until > now)
        .collect())
}

/// Every snooze row, active or not (the tests and a future "show history"
/// read it; the views only ever ask for [`active`]).
pub async fn list<C>(db: &C) -> Result<Vec<SnoozeRow>>
where
    C: ConnectionTrait,
{
    Ok(entity::snooze::Entity::find()
        .order_by_asc(entity::snooze::Column::IssueId)
        .all(db)
        .await?
        .into_iter()
        .map(SnoozeRow::from)
        .collect())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use chrono::Duration;

    use super::*;

    fn now() -> DateTimeUtc {
        DateTimeUtc::from_timestamp(1_793_000_000, 0).unwrap()
    }

    #[tokio::test]
    async fn a_snooze_is_upserted_and_unsnoozed() {
        let db = crate::testing::memory_db().await;
        let until = now() + Duration::hours(18);

        let row = snooze(&db, "issue-a", until, now()).await.expect("snooze");
        assert_eq!(row.until, until);
        assert_eq!(row.snoozed_at, now());

        // Snoozing again moves the end instead of adding a second row.
        let later = until + Duration::days(1);
        snooze(&db, "issue-a", later, now() + Duration::hours(1))
            .await
            .expect("snooze again");
        let rows = list(&db).await.expect("list");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].until, later);

        assert!(unsnooze(&db, "issue-a").await.expect("unsnooze"));
        assert!(!unsnooze(&db, "issue-a").await.expect("nothing to undo"));
        assert!(list(&db).await.expect("list").is_empty());
    }

    #[tokio::test]
    async fn only_snoozes_that_end_after_now_are_active() {
        let db = crate::testing::memory_db().await;
        snooze(
            &db,
            "expired",
            now() - Duration::hours(1),
            now() - Duration::hours(20),
        )
        .await
        .expect("snooze");
        snooze(&db, "in-force", now() + Duration::hours(2), now())
            .await
            .expect("snooze");

        let in_force = active(&db, now()).await.expect("active");
        assert_eq!(
            in_force
                .iter()
                .map(|row| row.issue_id.as_str())
                .collect::<Vec<_>>(),
            ["in-force"]
        );
        assert_eq!(
            active(&db, now() + Duration::hours(3))
                .await
                .expect("active")
                .len(),
            0,
            "a snooze ends at its instant"
        );
    }
}
