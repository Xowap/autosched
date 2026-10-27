//! Thin helpers over the injected [`ObjectStore`]
//! (`docs/spec/07-replication.md` §Object layout).
//!
//! Every key of the bucket is a plain string built by [`crate::layout`], so the
//! shipper and the restore path go through these helpers instead of repeating
//! the `object_store::path::Path` conversions.

use object_store::path::Path as ObjectPath;
use object_store::{ObjectMeta, ObjectStore, ObjectStoreExt};

use crate::error::Result;

/// The bytes of `key`.
pub async fn get(store: &dyn ObjectStore, key: &str) -> Result<Vec<u8>> {
    let bytes = store.get(&ObjectPath::from(key)).await?.bytes().await?;
    Ok(bytes.to_vec())
}

/// Replaces `key` with `data`.
pub async fn put(store: &dyn ObjectStore, key: &str, data: Vec<u8>) -> Result<()> {
    store.put(&ObjectPath::from(key), data.into()).await?;
    Ok(())
}

/// Every key under `prefix`, in no particular order.
pub async fn list(store: &dyn ObjectStore, prefix: &str) -> Result<Vec<String>> {
    Ok(list_meta(store, prefix)
        .await?
        .into_iter()
        .map(|meta| meta.location.to_string())
        .collect())
}

/// Every object under `prefix` with its metadata (size, write time).
pub async fn list_meta(store: &dyn ObjectStore, prefix: &str) -> Result<Vec<ObjectMeta>> {
    use futures::TryStreamExt;
    Ok(store
        .list(Some(&ObjectPath::from(prefix)))
        .try_collect::<Vec<_>>()
        .await?)
}

/// Deletes `key`.
pub async fn delete(store: &dyn ObjectStore, key: &str) -> Result<()> {
    store.delete(&ObjectPath::from(key)).await?;
    Ok(())
}
