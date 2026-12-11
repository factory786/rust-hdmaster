use std::fmt;
use std::sync::Arc;

use cryfs_rustfs::object_based_api::{Device, Dir};
use cryfs_rustfs::{DirEntry, FsError, FsResult, Gid, Mode, NodeAttrs, NodeKind, OpenInFlags, Uid};
use cryfs_utils::async_drop::{AsyncDrop, AsyncDropGuard};
use cryfs_utils::path::{AbsolutePathBuf, PathComponent};

use crate::fuse::generator::Generator;
use crate::fuse::policy::VirtualFilePolicy;
use crate::fuse::virtual_file::VirtualFile;

use super::{
    path_component, read_only_error, HdMasterDevice, HdNode, HdOpenFile, HdSymlink, Overlay,
};

/// A directory of the backing device, seen through the HDMaster overlay.
pub struct HdDir<'a, B: Device, G: Send + Sync, P: Send + Sync>
where
    B: 'a,
{
    inner: AsyncDropGuard<B::Dir<'a>>,
    path: AbsolutePathBuf,
    overlay: Arc<Overlay<G, P>>,
}

impl<'a, B, G, P> HdDir<'a, B, G, P>
where
    B: Device + fmt::Debug + Send + Sync + 'static,
    for<'x> B::File<'x>: Send,
    B::OpenFile: Send + Sync,
    G: Send + Sync,
    P: Send + Sync,
{
    pub(super) fn new(
        inner: AsyncDropGuard<B::Dir<'a>>,
        path: AbsolutePathBuf,
        overlay: Arc<Overlay<G, P>>,
    ) -> AsyncDropGuard<Self> {
        AsyncDropGuard::new(Self {
            inner,
            path,
            overlay,
        })
    }
}

impl<'a, B, G, P> fmt::Debug for HdDir<'a, B, G, P>
where
    B: Device + fmt::Debug + Send + Sync + 'static,
    for<'x> B::File<'x>: Send,
    B::OpenFile: Send + Sync,
    G: Send + Sync,
    P: Send + Sync,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HdDir")
            .field("path", &self.path.as_str())
            .finish_non_exhaustive()
    }
}

impl<'a, B, G, P> AsyncDrop for HdDir<'a, B, G, P>
where
    B: Device + fmt::Debug + Send + Sync + 'static,
    for<'x> B::File<'x>: Send,
    B::OpenFile: Send + Sync,
    G: Send + Sync,
    P: Send + Sync,
{
    type Error = FsError;

    async fn async_drop_impl(self) -> Result<(), Self::Error> {
        self.inner.async_drop().await
    }
}

impl<'a, B, G, P> Dir for HdDir<'a, B, G, P>
where
    B: Device + fmt::Debug + Send + Sync + 'static,
    for<'x> B::File<'x>: Send,
    B::OpenFile: Send + Sync,
    G: Generator + Send + Sync + 'static,
    P: VirtualFilePolicy + Send + Sync + 'static,
{
    type Device = HdMasterDevice<B, G, P>;

    fn into_node(this: AsyncDropGuard<Self>) -> AsyncDropGuard<HdNode<B, G, P>> {
        let Self {
            inner,
            path,
            overlay,
        } = this.unsafe_into_inner_dont_drop();
        AsyncDropGuard::new(HdNode::backed(
            <B::Dir<'a> as Dir>::into_node(inner),
            path,
            overlay,
        ))
    }

    async fn entries(&self) -> FsResult<Vec<DirEntry>> {
        let mut entries = self.inner.entries().await?;

        if self.overlay.exposes(&self.path) {
            // Virtual entries take precedence over backing entries with the
            // same name, so hide those to keep the listing unambiguous.
            entries.retain(|entry| !VirtualFile::is_name(entry.name.as_ref()));
            for file in [VirtualFile::Key, VirtualFile::Pub] {
                entries.push(DirEntry {
                    name: path_component(file.name()),
                    kind: NodeKind::File,
                });
            }
        }

        Ok(entries)
    }

    async fn lookup_child(
        &self,
        name: &PathComponent,
    ) -> FsResult<AsyncDropGuard<HdNode<B, G, P>>> {
        if self.overlay.exposes(&self.path) {
            if let Some(file) = VirtualFile::from_name(name.as_ref()) {
                return Ok(HdNode::virtual_file(
                    Arc::clone(&self.overlay),
                    &self.path,
                    file,
                ));
            }
        }

        let inner = self.inner.lookup_child(name).await?;
        Ok(AsyncDropGuard::new(HdNode::backed(
            inner,
            self.path.clone().push(name),
            Arc::clone(&self.overlay),
        )))
    }

    async fn rename_child(&self, oldname: &PathComponent, newname: &PathComponent) -> FsResult<()> {
        if self.overlay.is_virtual_child(&self.path, oldname)
            || self.overlay.is_virtual_child(&self.path, newname)
        {
            return Err(read_only_error());
        }
        self.inner.rename_child(oldname, newname).await
    }

    async fn move_child_to(
        &self,
        oldname: &PathComponent,
        newparent: AsyncDropGuard<Self>,
        newname: &PathComponent,
    ) -> FsResult<()> {
        let old_is_virtual = self.overlay.is_virtual_child(&self.path, oldname);
        let new_is_virtual = newparent.overlay.is_virtual_child(&newparent.path, newname);

        if old_is_virtual || new_is_virtual {
            // The parent guard is owned by this call, so it must be dropped even
            // though the operation is rejected.
            newparent.async_drop().await?;
            return Err(read_only_error());
        }

        let HdDir { inner, .. } = newparent.unsafe_into_inner_dont_drop();
        self.inner.move_child_to(oldname, inner, newname).await
    }

    async fn create_child_dir(
        &self,
        name: &PathComponent,
        mode: Mode,
        uid: Uid,
        gid: Gid,
    ) -> FsResult<(NodeAttrs, AsyncDropGuard<HdDir<'_, B, G, P>>)> {
        if self.overlay.is_virtual_child(&self.path, name) {
            return Err(read_only_error());
        }

        let (attrs, inner) = self.inner.create_child_dir(name, mode, uid, gid).await?;
        Ok((
            attrs,
            HdDir::new(
                inner,
                self.path.clone().push(name),
                Arc::clone(&self.overlay),
            ),
        ))
    }

    async fn remove_child_dir(&self, name: &PathComponent) -> FsResult<()> {
        if self.overlay.is_virtual_child(&self.path, name) {
            return Err(read_only_error());
        }
        self.inner.remove_child_dir(name).await
    }

    async fn create_child_symlink(
        &self,
        name: &PathComponent,
        target: &str,
        uid: Uid,
        gid: Gid,
    ) -> FsResult<(NodeAttrs, AsyncDropGuard<HdSymlink<'_, B, G, P>>)> {
        if self.overlay.is_virtual_child(&self.path, name) {
            return Err(read_only_error());
        }

        let (attrs, inner) = self
            .inner
            .create_child_symlink(name, target, uid, gid)
            .await?;
        Ok((
            attrs,
            HdSymlink::new(
                inner,
                self.path.clone().push(name),
                Arc::clone(&self.overlay),
            ),
        ))
    }

    async fn remove_child_file_or_symlink(&self, name: &PathComponent) -> FsResult<()> {
        if self.overlay.is_virtual_child(&self.path, name) {
            return Err(read_only_error());
        }
        self.inner.remove_child_file_or_symlink(name).await
    }

    async fn create_and_open_file(
        &self,
        name: &PathComponent,
        mode: Mode,
        uid: Uid,
        gid: Gid,
        flags: OpenInFlags,
    ) -> FsResult<(
        NodeAttrs,
        AsyncDropGuard<HdNode<B, G, P>>,
        AsyncDropGuard<HdOpenFile<B, G, P>>,
    )> {
        if self.overlay.is_virtual_child(&self.path, name) {
            return Err(read_only_error());
        }

        let (attrs, node, open) = self
            .inner
            .create_and_open_file(name, mode, uid, gid, flags)
            .await?;

        Ok((
            attrs,
            AsyncDropGuard::new(HdNode::backed(
                node,
                self.path.clone().push(name),
                Arc::clone(&self.overlay),
            )),
            HdOpenFile::backed(open),
        ))
    }

    async fn fsync(&self, datasync: bool) -> FsResult<()> {
        self.inner.fsync(datasync).await
    }
}
