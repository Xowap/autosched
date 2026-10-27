//! Shared repository helpers.

use sea_orm::sea_query::OnConflict;
use sea_orm::{EntityTrait, IdenStatic, Iterable, PrimaryKeyToColumn};

/// `ON CONFLICT (<primary key>) DO UPDATE SET <every other column>`.
///
/// Used by the tables that cache data an upstream owns (`issue`,
/// `issue_relation`, `estimate`, `estimate_aspect`, `embedding`,
/// `model_artifact`): the incoming row is authoritative.
pub(crate) fn upsert_on_primary_key<E>() -> OnConflict
where
    E: EntityTrait,
{
    let primary_keys: Vec<E::Column> = E::PrimaryKey::iter()
        .map(|primary_key| primary_key.into_column())
        .collect();
    // `Column` is not `PartialEq`, so compare column names.
    let primary_key_names: Vec<&'static str> = primary_keys
        .iter()
        .map(|column| IdenStatic::as_str(column))
        .collect();
    let update_columns: Vec<E::Column> = E::Column::iter()
        .filter(|column| !primary_key_names.contains(&IdenStatic::as_str(column)))
        .collect();

    let mut on_conflict = OnConflict::columns(primary_keys);
    on_conflict.update_columns(update_columns);
    on_conflict
}
