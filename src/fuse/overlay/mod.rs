//! HDMaster overlay on top of a CryFS `rustfs` device.
//!
//! [`HdMasterDevice<B>`] decorates any [`Device`] implementation (`B`) with the
//! virtual files `key` and `pub`. Ordinary operations are forwarded to `B`;
//! only directory lookup and enumeration are intercepted.
//!
//! The decorator is generic rather than a trait object because the `Device`
//! API uses generic associated types: a `HdMasterDevice<CryDevice<..>>` and a
//! `HdMasterDevice<PlainDevice>` share this implementation, but neither can be
//! stored behind one `dyn Device`.

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use cryfs_rustfs::object_based_api::Device;
use cryfs_rustfs::{FsError, FsResult, Gid, Statfs, Uid};
use cryfs_utils::async_drop::{AsyncDrop, AsyncDropGuard};
use cryfs_utils::path::AbsolutePath;

use crate::fuse::generator::Generator;
use crate::fuse::policy::VirtualFilePolicy;
use crate::fuse::read_only_error;
use crate::fuse::virtual_file::VirtualFile;

mod content;
mod dir;
mod file;
mod node;
mod open_file;
mod symlink;

pub use content::VirtualContent;
pub use dir::HdDir;
pub use file::HdFile;
pub use node::HdNode;
pub use open_file::HdOpenFile;
pub use symlink::HdSymlink;

/// State shared by every node of one mount.
///
/// Public only because it appears in the fields of the public node types; it
/// is constructed by [`HdMasterDevice::new`] and never by callers.
pub struct Overlay<G, P> {
    generator: G,
    policy: P,
    uid: Uid,
    gid: Gid,
}

impl<G, P> Overlay<G, P>
where
    G: Generator,
    P: VirtualFilePolicy,
{
    fn new(generator: G, policy: P, uid: Uid, gid: Gid) -> Self {
        Self {
            generator,
            policy,
            uid,
            gid,
        }
    }

    /// Whether `dir` exposes the virtual files at all.
    fn exposes(&self, dir: &AbsolutePath) -> bool {
        self.policy.expose(Path::new(dir.as_str()))
    }

    /// Whether `name` in `dir` is a virtual file rather than a backed one.
    fn is_virtual_child(
        &self,
        dir: &AbsolutePath,
        name: &cryfs_utils::path::PathComponent,
    ) -> bool {
        self.exposes(dir) && VirtualFile::is_name(name.as_ref())
    }

    /// Whether the final component of `path` is a virtual file.
    fn is_virtual_path(&self, path: &AbsolutePath) -> bool {
        match path.split_last() {
            Some((parent, name)) => self.is_virtual_child(parent, name),
            None => false,
        }
    }

    fn content(&self, dir: &AbsolutePath, file: VirtualFile) -> Arc<VirtualContent> {
        Arc::new(VirtualContent::new(
            self.generator.generate(Path::new(dir.as_str()), file),
        ))
    }
}

/// Decorates a backing device with the HDMaster virtual files.
pub struct HdMasterDevice<B: Device + fmt::Debug, G: Send + Sync, P: Send + Sync> {
    inner: AsyncDropGuard<B>,
    overlay: Arc<Overlay<G, P>>,
}

impl<B, G, P> HdMasterDevice<B, G, P>
where
    B: Device + fmt::Debug,
    G: Generator + Send + Sync + 'static,
    P: VirtualFilePolicy + Send + Sync + 'static,
{
    pub fn new(
        inner: AsyncDropGuard<B>,
        generator: G,
        policy: P,
        uid: Uid,
        gid: Gid,
    ) -> AsyncDropGuard<Self> {
        AsyncDropGuard::new(Self {
            inner,
            overlay: Arc::new(Overlay::new(generator, policy, uid, gid)),
        })
    }
}

impl<B: Device + fmt::Debug, G: Send + Sync, P: Send + Sync> fmt::Debug
    for HdMasterDevice<B, G, P>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HdMasterDevice").finish_non_exhaustive()
    }
}

impl<B, G, P> AsyncDrop for HdMasterDevice<B, G, P>
where
    B: Device + fmt::Debug + Send + AsyncDrop<Error = FsError>,
    G: Generator + Send + Sync + 'static,
    P: VirtualFilePolicy + Send + Sync + 'static,
{
    type Error = FsError;

    async fn async_drop_impl(self) -> Result<(), Self::Error> {
        self.inner.async_drop().await
    }
}

impl<B, G, P> Device for HdMasterDevice<B, G, P>
where
    B: Device + fmt::Debug + Send + Sync + 'static,
    for<'x> B::File<'x>: Send,
    B::OpenFile: Send + Sync,
    G: Generator + Send + Sync + 'static,
    P: VirtualFilePolicy + Send + Sync + 'static,
{
    type Node = HdNode<B, G, P>;
    type Dir<'a>
        = HdDir<'a, B, G, P>
    where
        Self: 'a;
    type Symlink<'a>
        = HdSymlink<'a, B, G, P>
    where
        Self: 'a;
    type File<'a>
        = HdFile<'a, B, G, P>
    where
        Self: 'a;
    type OpenFile = HdOpenFile<B, G, P>;

    async fn rootdir(&self) -> FsResult<AsyncDropGuard<Self::Dir<'_>>> {
        let inner = self.inner.rootdir().await?;
        Ok(HdDir::new(
            inner,
            AbsolutePath::root().to_owned(),
            Arc::clone(&self.overlay),
        ))
    }

    async fn rename(&self, from: &AbsolutePath, to: &AbsolutePath) -> FsResult<()> {
        if self.overlay.is_virtual_path(from) || self.overlay.is_virtual_path(to) {
            return Err(read_only_error());
        }
        self.inner.rename(from, to).await
    }

    async fn statfs(&self) -> FsResult<Statfs> {
        self.inner.statfs().await
    }

    async fn on_operation(&self) -> FsResult<()> {
        self.inner.on_operation().await
    }
}

pub(crate) fn path_component(name: &'static str) -> cryfs_utils::path::PathComponentBuf {
    cryfs_utils::path::PathComponentBuf::try_from_string(name.to_owned())
        .expect("static virtual file names are valid path components")
}
