//! Snoozed tickets (`docs/spec/03-work-sequences.md` §Snoozed tickets).
//!
//! A **snooze** defers a ticket until an instant — the next working morning by
//! the `docs/spec/04` work schedule. While it is in force the ticket and its
//! subtree are not work: no head, no remaining hours, no hard-deadline
//! promise. It is not closed and it still blocks what it blocks, so the work
//! behind it waits instead of jumping ahead.
//!
//! This module only holds the set and the scoping rule. The instant a snooze
//! ends is [`crate::workhours::next_workday_start`], and the app derives the
//! active set from the `snooze` table at its own `now` (spec 01).

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};

use crate::issue::IssueGraph;

/// The snoozes in force at the instant the caller loaded them, by issue id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snoozes {
    until: HashMap<String, DateTime<Utc>>,
}

impl Snoozes {
    /// A set from `(issue id, until)` pairs already filtered to the ones still
    /// in force.
    pub fn new(entries: impl IntoIterator<Item = (String, DateTime<Utc>)>) -> Self {
        Self {
            until: entries.into_iter().collect(),
        }
    }

    /// Whether `issue_id` itself is snoozed.
    pub fn is_snoozed(&self, issue_id: &str) -> bool {
        self.until.contains_key(issue_id)
    }

    /// When the snooze of `issue_id` ends, when it has one.
    pub fn until(&self, issue_id: &str) -> Option<DateTime<Utc>> {
        self.until.get(issue_id).copied()
    }

    /// Whether `issue_id` is covered by a snooze: itself or one of its
    /// ancestors is snoozed.
    ///
    /// A snoozed parent defers its subtree — snoozing "the ticket" defers the
    /// work under it, not only the parent row that no scheduler packet can
    /// name. A broken parent cycle stops instead of looping, like
    /// [`crate::sequence::root_of`].
    pub fn covers(&self, graph: &IssueGraph, issue_id: &str) -> bool {
        let mut seen: HashSet<String> = HashSet::new();
        let mut current = Some(issue_id.to_owned());
        while let Some(id) = current {
            if !seen.insert(id.clone()) {
                break;
            }
            if self.is_snoozed(&id) {
                return true;
            }
            current = graph.node(&id).and_then(|node| node.parent_id.clone());
        }
        false
    }

    /// Whether the set holds no snooze at all.
    pub fn is_empty(&self) -> bool {
        self.until.is_empty()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::issue::GraphBuilder;
    use chrono::TimeZone as _;

    fn until(hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 20, hour, 0, 0)
            .single()
            .unwrap()
    }

    #[test]
    fn a_snooze_covers_the_ticket_and_its_subtree() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("child", "KFF-2", |n| n.parent("root").mine().creator("me"))
            .node("grandchild", "KFF-3", |n| {
                n.parent("child").mine().creator("me")
            })
            .node("sibling", "KFF-4", |n| {
                n.parent("root").mine().creator("me")
            })
            .build();
        let snoozes = Snoozes::new([("child".to_owned(), until(9))]);

        assert!(snoozes.covers(&graph, "child"));
        assert!(
            snoozes.covers(&graph, "grandchild"),
            "a child defers its own subtree"
        );
        assert!(
            !snoozes.covers(&graph, "sibling"),
            "a sibling is not covered"
        );
        assert!(
            !snoozes.covers(&graph, "root"),
            "a parent is not covered by a child"
        );
    }

    #[test]
    fn a_snoozed_parent_covers_every_descendant() {
        let graph = GraphBuilder::new()
            .me("me")
            .node("root", "KFF-1", |n| n.mine().creator("me"))
            .node("child", "KFF-2", |n| n.parent("root").mine().creator("me"))
            .build();
        let snoozes = Snoozes::new([("root".to_owned(), until(9))]);

        assert!(snoozes.covers(&graph, "root"));
        assert!(snoozes.covers(&graph, "child"));
    }

    #[test]
    fn the_set_reports_the_end_of_each_snooze() {
        let snoozes = Snoozes::new([("KFF-1".to_owned(), until(9))]);
        assert_eq!(snoozes.until("KFF-1"), Some(until(9)));
        assert_eq!(snoozes.until("KFF-2"), None);
        assert!(!snoozes.is_empty());
        assert!(Snoozes::default().is_empty());
    }
}
