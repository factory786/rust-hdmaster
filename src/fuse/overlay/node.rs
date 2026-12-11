use std::fmt;
use std::sync::Arc;

use cryfs_rustfs::object_based_api::{Device, Node};
use cryfs_rustfs::{FsError, FsResult, Gid, Mode, NodeAttrs, NumBytes, Uid};
use cryfs_utils::async_drop::{AsyncDrop, AsyncDropGuard};
use cryfs_utils::path::{AbsolutePath, AbsolutePathBuf};
use std::time::SystemTime;

use crate::fuse::generator::Generator;
use crate::fuse::policy::VirtualFilePolicy;
use crate::fuse::virtual_file::VirtualFile;

use super::{read_only_error, HdDir, HdFile, HdMasterDevice, HdSymlink, Overlay, VirtualContent};

/// A node of the backing device, or one of the generated virtual files.
pub enum HdNode<B: Device + fmt::Debug + Send + Sync + 'static, G: Send + Sync, P: Send + Sync> {
    Backed {
        inner: AsyncDropGuard<B::Node>,
        path: AbsolutePathBuf,
        overlay: Arc<Overlay<G, P>>,
    },
    Virtual {
        content: Arc<VirtualContent>,
        overlay: Arc<Overlay<G, P>>,
    },
}

impl<B, G, P> HdNode<B, G, P>
where
    B: Device + fmt::Debug + Send + Sync + 'static,
    for<'x> B::File<'x>: Send,
    B::OpenFile: Send + Sync,
    G: Send + Sync,
    P: Send + Sync,
{
    pub(super) fn backed(
        inner: AsyncDropGuard<B::Node>,
        path: AbsolutePathBuf,
        overlay: Arc<Overlay<G, P>>,
    ) -> Self {
        Self::Backed {
            inner,
            path,
            overlay,
        }
    }

    pub(super) fn virtual_file(
        overlay: Arc<Overlay<G, P>>,
        directory: &AbsolutePath,
        file: VirtualFile,
    ) -> AsyncDropGuard<Self>
    where
        G: Generator,
        P: VirtualFilePolicy,
    {
        let content = overlay.content(directory, file);
        AsyncDropGuard::new(Self::Virtual { content, overlay })
    }
}

impl<B, G, P> fmt::Debug for HdNode<B, G, P>
where
    B: Device + fmt::Debug + Send + Sync + 'static,
    for<'x> B::File<'x>: Send,
    B::OpenFile: Send + Sync,
    G: Send + Sync,
    P: Send + Sync,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backed { path, .. } => f
                .debug_struct("HdNode::Backed")
                .field("path", &path.as_str())
                .finish_non_exhaustive(),
            Self::Virtual { content, .. } => f
                .debug_struct("HdNode::Virtual")
                .field("content", content)
                .finish_non_exhaustive(),
        }
    }
}

impl<B, G, P> AsyncDrop for HdNode<B, G, P>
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
            Self::Backed { inner, .. } => inner.async_drop().await,
            Self::Virtual { .. } => Ok(()),
        }
    }
}

impl<B, G, P> Node for HdNode<B, G, P>
where
    B: Device + fmt::Debug + Send + Sync + 'static,
    for<'x> B::File<'x>: Send,
    B::OpenFile: Send + Sync,
    G: Generator + Send + Sync + 'static,
    P: VirtualFilePolicy + Send + Sync + 'static,
{
    type Device = HdMasterDevice<B, G, P>;

    async fn as_file(&self) -> FsResult<AsyncDropGuard<HdFile<'_, B, G, P>>> {
        match self {
            Self::Backed { inner, .. } => Ok(HdFile::backed(inner.as_file().await?)),
            Self::Virtual { content, overlay } => Ok(HdFile::virtual_file(
                Arc::clone(content),
                Arc::clone(overlay),
            )),
        }
    }

    async fn as_dir(&self) -> FsResult<AsyncDropGuard<HdDir<'_, B, G, P>>> {
        match self {
            Self::Backed {
                inner,
                path,
                overlay,
            } => Ok(HdDir::new(
                inner.as_dir().await?,
                path.clone(),
                Arc::clone(overlay),
            )),
            Self::Virtual { .. } => Err(FsError::NodeIsNotADirectory),
        }
    }

    async fn as_symlink(&self) -> FsResult<AsyncDropGuard<HdSymlink<'_, B, G, P>>> {
        match self {
            Self::Backed {
                inner,
                path,
                overlay,
            } => Ok(HdSymlink::new(
                inner.as_symlink().await?,
                path.clone(),
                Arc::clone(overlay),
            )),
            Self::Virtual { .. } => Err(FsError::NodeIsNotASymlink),
        }
    }

    async fn getattr(&self) -> FsResult<NodeAttrs> {
        match self {
            Self::Backed { inner, .. } => inner.getattr().await,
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
            Self::Backed { inner, .. } => {
                inner
                    .setattr(mode, uid, gid, size, atime, mtime, ctime)
                    .await
            }
            Self::Virtual { .. } => Err(read_only_error()),
        }
    }
}
