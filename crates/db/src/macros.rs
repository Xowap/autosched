//! Internal macros.

/// Define a plain data-transfer struct mirroring one entity `Model` plus the
/// two conversions the repositories need.
///
/// The field list must match the entity's columns one to one (same names,
/// same Rust types), which the compiler enforces through the generated `From`
/// impls. Keeping repositories on DTOs instead of sea-orm `Model`s decouples
/// callers from the ORM: `autosched-core` conversion helpers can be added
/// later without touching this crate.
macro_rules! row_dto {
    (
        $(#[$meta:meta])*
        $entity:ty => $dto:ident {
            $($(#[$field_meta:meta])* $field:ident: $ty:ty),* $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
        pub struct $dto {
            $($(#[$field_meta])* pub $field: $ty,)*
        }

        impl ::core::convert::From<<$entity as ::sea_orm::EntityTrait>::Model> for $dto {
            fn from(model: <$entity as ::sea_orm::EntityTrait>::Model) -> Self {
                Self { $($field: model.$field,)* }
            }
        }

        impl ::core::convert::From<&$dto> for <$entity as ::sea_orm::EntityTrait>::ActiveModel {
            fn from(row: &$dto) -> Self {
                Self { $($field: ::sea_orm::Set(row.$field.clone()),)* }
            }
        }
    };
}
