use std::fmt;
use std::sync::Arc;
use std::time::SystemTime;

use cryfs_rustfs::object_based_api::{Device, OpenFile};
use cryfs_rustfs::{Data, FsError, FsResult, Gid, Mode, NodeAttrs, NumBytes, Uid};
use cryfs_utils::async_drop::{AsyncDrop, AsyncDropGuard};

use super::{read_only_error, Overlay, VirtualContent};

/// An open file of the backing device, or an open generated virtual file.
pub enum HdOpenFile<B: Device + fmt::Debug + Send + Sync + 'static, G: Send + Sync, P: Send + Sync>
{
    Backed(AsyncDropGuard<B::OpenFile>),
    Virtual {
        content: Arc<VirtualContent>,
        overlay: Arc<Overlay<G, P>>,
    },
}

impl<B, G, P> HdOpenFile<B, G, P>
where
    B: Device + fmt::Debug + Send + Sync + 'static,
    for<'x> B::File<'x>: Send,
    B::OpenFile: Send + Sync,
    G: Send + Sync,
    P: Send + Sync,
{
    pub(super) fn backed(inner: AsyncDropGuard<B::OpenFile>) -> AsyncDropGuard<Self> {
        AsyncDropGuard::new(Self::Backed(inner))
    }

    pub(super) fn virtual_file(
        content: Arc<VirtualContent>,
        overlay: Arc<Overlay<G, P>>,
    ) -> AsyncDropGuard<Self> {
        AsyncDropGuard::new(Self::Virtual { content, overlay })
    }
}

impl<B, G, P> fmt::Debug for HdOpenFile<B, G, P>
where
    B: Device + fmt::Debug + Send + Sync + 'static,
    for<'x> B::File<'x>: Send,
    B::OpenFile: Send + Sync,
    G: Send + Sync,
    P: Send + Sync,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backed(_) => f.debug_struct("HdOpenFile::Backed").finish_non_exhaustive(),
            Self::Virtual { content, .. } => f
                .debug_struct("HdOpenFile::Virtual")
                .field("content", content)
                .finish_non_exhaustive(),
        }
    }
}

impl<B, G, P> AsyncDrop for HdOpenFile<B, G, P>
where
    B: Device + fmt::Debug + Send + Sync + 'static,
    for<'x> B::File<'x>: Send,
    B::OpenFile: Send + Sync,
    G: Send + Sync,
    P: Send + Sync,
{
    type Error = FsError;

    async fn async_drop_impl(self) -> Result<(), Self::Error> {
        match self {
            Self::Backed(inner) => inner.async_drop().await,
            Self::Virtual { .. } => Ok(()),
        }
    }
}

impl<B, G, P> OpenFile for HdOpenFile<B, G, P>
where
    B: Device + fmt::Debug + Send + Sync + 'static,
    for<'x> B::File<'x>: Send,
    B::OpenFile: Send + Sync,
    G: Send + Sync,
    P: Send + Sync,
{
    async fn getattr(&self) -> FsResult<NodeAttrs> {
        match self {
            Self::Backed(inner) => inner.getattr().await,
            Self::Virtual { content, overlay } => Ok(content.attrs(overlay.uid, overlay.gid)),
        }
    }

    async fn setattr(
        &self,
        mode: Option<Mode>,
        uid: Option<Uid>,
        gid: Option<Gid>,
        size: Option<NumBytes>,
        atime: Option<SystemTime>,
        mtime: Option<SystemTime>,
        ctime: Option<SystemTime>,
    ) -> FsResult<NodeAttrs> {
        match self {
            Self::Backed(inner) => {
                inner
                    .setattr(mode, uid, gid, size, atime, mtime, ctime)
                    .await
            }
            Self::Virtual { .. } => Err(read_only_error()),
        }
    }

    async fn read(&self, offset: NumBytes, size: NumBytes) -> FsResult<Data> {
        match self {
            Self::Backed(inner) => inner.read(offset, size).await,
            Self::Virtual { content, .. } => {
                let offset = usize::try_from(u64::from(offset)).unwrap_or(usize::MAX);
                let size = usize::try_from(u64::from(size)).unwrap_or(usize::MAX);
                Ok(Data::from(content.slice(offset, size)))
            }
        }
    }

    async fn write(&self, offset: NumBytes, data: Data) -> FsResult<()> {
        match self {
            Self::Backed(inner) => inner.write(offset, data).await,
            Self::Virtual { .. } => Err(read_only_error()),
        }
    }

    async fn flush(&self) -> FsResult<()> {
        match self {
            Self::Backed(inner) => inner.flush().await,
            Self::Virtual { .. } => Ok(()),
        }
    }

    async fn fsync(&self, datasync: bool) -> FsResult<()> {
        match self {
            Self::Backed(inner) => inner.fsync(datasync).await,
            Self::Virtual { .. } => Ok(()),
        }
    }
}
