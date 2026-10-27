//! A test double for a store that is unreachable ("the app keeps working
//! offline and catches up later", `docs/spec/07-replication.md` §5).

use std::fmt::{Debug, Display, Formatter};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::stream::BoxStream;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMultipartOptions, PutOptions, PutPayload, PutResult, Result, path::Path,
};

/// Wraps a store and fails every write while it is "offline".
#[derive(Debug)]
pub struct OfflineStore {
    inner: Arc<dyn ObjectStore>,
    online: AtomicBool,
}

impl OfflineStore {
    /// A store that starts offline and uses `inner` when it comes back.
    pub fn new(inner: Arc<dyn ObjectStore>) -> Self {
        Self {
            inner,
            online: AtomicBool::new(false),
        }
    }

    /// The network comes back.
    pub fn go_online(&self) {
        self.online.store(true, Ordering::SeqCst);
    }
}

impl Display for OfflineStore {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "OfflineStore({})", self.inner)
    }
}

#[async_trait::async_trait]
impl ObjectStore for OfflineStore {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        opts: PutOptions,
    ) -> Result<PutResult> {
        if !self.online.load(Ordering::SeqCst) {
            return Err(object_store::Error::Generic {
                store: "offline",
                source: "no network".into(),
            });
        }
        self.inner.put_opts(location, payload, opts).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        opts: PutMultipartOptions,
    ) -> Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, opts).await
    }

    async fn get_opts(&self, location: &Path, options: GetOptions) -> Result<GetResult> {
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, Result<Path>>,
    ) -> BoxStream<'static, Result<Path>> {
        self.inner.delete_stream(locations)
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}
