//! Plain (unencrypted) directory backing.
//!
//! All operations go through [`BackingStore`], which resolves paths relative
//! to a directory descriptor opened before the mount. Blocking syscalls are
//! moved to `spawn_blocking` so they never run on a runtime worker.
//!
//! The backing is writable. Open files keep their own descriptor, so reads,
//! writes and attribute changes stay valid even if the path is renamed after
//! the file was opened.

use std::fs::{File as StdFile, Metadata};
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cryfs_rustfs::object_based_api::{Device, Dir, File, Node, OpenFile, Symlink};
use cryfs_rustfs::{
    Data, DirEntry, FsError, FsResult, Gid, Mode, NodeAttrs, NodeKind, NumBytes, OpenInFlags,
    Statfs, Uid,
};
use cryfs_utils::async_drop::{AsyncDrop, AsyncDropGuard};
use cryfs_utils::path::{AbsolutePath, AbsolutePathBuf, PathComponent, PathComponentBuf};

use super::store::BackingStore;

/// A directory tree exposed as a `rustfs` device.
pub struct PlainDevice {
    store: Arc<BackingStore>,
}

impl PlainDevice {
    pub fn new(store: Arc<BackingStore>) -> AsyncDropGuard<Self> {
        AsyncDropGuard::new(Self { store })
    }
}

impl std::fmt::Debug for PlainDevice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlainDevice")
            .field("root", &self.store.root())
            .finish()
    }
}

impl AsyncDrop for PlainDevice {
    type Error = FsError;

    async fn async_drop_impl(self) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl Device for PlainDevice {
    type Node = PlainNode;
    type Dir<'a> = PlainDir;
    type Symlink<'a> = PlainSymlink;
    type File<'a> = PlainFile;
    type OpenFile = PlainOpenFile;

    async fn rootdir(&self) -> FsResult<AsyncDropGuard<PlainDir>> {
        Ok(AsyncDropGuard::new(PlainDir {
            store: Arc::clone(&self.store),
            path: AbsolutePathBuf::root(),
        }))
    }

    async fn rename(&self, from: &AbsolutePath, to: &AbsolutePath) -> FsResult<()> {
        let from = PathBuf::from(from.as_str());
        let to = PathBuf::from(to.as_str());
        blocking(Arc::clone(&self.store), move |store| {
            store.rename(&from, &to)
        })
        .await
    }

    async fn statfs(&self) -> FsResult<Statfs> {
        let stat = blocking(Arc::clone(&self.store), |store| store.statvfs()).await?;
        Ok(Statfs {
            max_filename_length: stat.f_namemax as u32,
            blocksize: stat.f_bsize as u32,
            num_total_blocks: stat.f_blocks,
            num_free_blocks: stat.f_bfree,
            num_available_blocks: stat.f_bavail,
            num_total_inodes: stat.f_files,
            num_free_inodes: stat.f_ffree,
        })
    }
}

pub struct PlainDir {
    store: Arc<BackingStore>,
    path: AbsolutePathBuf,
}

impl std::fmt::Debug for PlainDir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlainDir")
            .field("path", &self.path.as_str())
            .finish()
    }
}

impl AsyncDrop for PlainDir {
    type Error = FsError;

    async fn async_drop_impl(self) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl Dir for PlainDir {
    type Device = PlainDevice;

    fn into_node(this: AsyncDropGuard<Self>) -> AsyncDropGuard<PlainNode> {
        let this = this.unsafe_into_inner_dont_drop();
        AsyncDropGuard::new(PlainNode {
            store: this.store,
            path: this.path,
        })
    }

    async fn entries(&self) -> FsResult<Vec<DirEntry>> {
        let entries = blocking(Arc::clone(&self.store), {
            let path = PathBuf::from(self.path.as_str());
            move |store| store.read_dir(&path)
        })
        .await?;

        entries
            .into_iter()
            .map(|(name, metadata)| {
                Ok(DirEntry {
                    name: PathComponentBuf::try_from_string(name)
                        .map_err(|_| FsError::InvalidPath)?,
                    kind: node_kind(&metadata),
                })
            })
            .collect()
    }

    async fn lookup_child(&self, name: &PathComponent) -> FsResult<AsyncDropGuard<PlainNode>> {
        let path = self.path.clone().push(name);
        let path_for_io = PathBuf::from(path.as_str());

        blocking(Arc::clone(&self.store), move |store| {
            store.symlink_metadata(&path_for_io)
        })
        .await?;

        Ok(AsyncDropGuard::new(PlainNode {
            store: Arc::clone(&self.store),
            path,
        }))
    }

    async fn rename_child(&self, oldname: &PathComponent, newname: &PathComponent) -> FsResult<()> {
        let from = PathBuf::from(self.path.clone().push(oldname).as_str());
        let to = PathBuf::from(self.path.clone().push(newname).as_str());
        blocking(Arc::clone(&self.store), move |store| {
            store.rename(&from, &to)
        })
        .await
    }

    async fn move_child_to(
        &self,
        oldname: &PathComponent,
        newparent: AsyncDropGuard<Self>,
        newname: &PathComponent,
    ) -> FsResult<()> {
        let newparent = newparent.unsafe_into_inner_dont_drop();
        let from = PathBuf::from(self.path.clone().push(oldname).as_str());
        let to = PathBuf::from(newparent.path.push(newname).as_str());
        blocking(Arc::clone(&self.store), move |store| {
            store.rename(&from, &to)
        })
        .await
    }

    async fn create_child_dir(
        &self,
        name: &PathComponent,
        mode: Mode,
        _uid: Uid,
        _gid: Gid,
    ) -> FsResult<(NodeAttrs, AsyncDropGuard<PlainDir>)> {
        let path = self.path.clone().push(name);
        let path_for_io = PathBuf::from(path.as_str());
        let mode = u32::from(mode) & 0o7777;

        let metadata = blocking(Arc::clone(&self.store), move |store| {
            store.mkdir(&path_for_io, mode)?;
            store.symlink_metadata(&path_for_io)
        })
        .await?;

        Ok((
            node_attrs(&metadata),
            AsyncDropGuard::new(PlainDir {
                store: Arc::clone(&self.store),
                path,
            }),
        ))
    }

    async fn remove_child_dir(&self, name: &PathComponent) -> FsResult<()> {
        let path = PathBuf::from(self.path.clone().push(name).as_str());
        blocking(Arc::clone(&self.store), move |store| {
            store.remove_dir(&path)
        })
        .await
    }

    async fn create_child_symlink(
        &self,
        name: &PathComponent,
        target: &str,
        _uid: Uid,
        _gid: Gid,
    ) -> FsResult<(NodeAttrs, AsyncDropGuard<PlainSymlink>)> {
        let path = self.path.clone().push(name);
        let path_for_io = PathBuf::from(path.as_str());
        let target = target.to_owned();

        let metadata = blocking(Arc::clone(&self.store), move |store| {
            store.symlink(&path_for_io, &target)?;
            store.symlink_metadata(&path_for_io)
        })
        .await?;

        Ok((
            node_attrs(&metadata),
            AsyncDropGuard::new(PlainSymlink {
                store: Arc::clone(&self.store),
                path,
            }),
        ))
    }

    async fn remove_child_file_or_symlink(&self, name: &PathComponent) -> FsResult<()> {
        let path = PathBuf::from(self.path.clone().push(name).as_str());
        blocking(Arc::clone(&self.store), move |store| {
            store.remove_file(&path)
        })
        .await
    }

    async fn create_and_open_file(
        &self,
        name: &PathComponent,
        mode: Mode,
        _uid: Uid,
        _gid: Gid,
        flags: OpenInFlags,
    ) -> FsResult<(
        NodeAttrs,
        AsyncDropGuard<PlainNode>,
        AsyncDropGuard<PlainOpenFile>,
    )> {
        let path = self.path.clone().push(name);
        let path_for_io = PathBuf::from(path.as_str());
        let mode = u32::from(mode) & 0o7777;
        let access = access_flags(flags);

        let (metadata, file) = blocking(Arc::clone(&self.store), move |store| {
            let file = store.create_open(&path_for_io, mode, access)?;
            let metadata = file.metadata()?;
            Ok((metadata, file))
        })
        .await?;

        Ok((
            node_attrs(&metadata),
            AsyncDropGuard::new(PlainNode {
                store: Arc::clone(&self.store),
                path: path.clone(),
            }),
            AsyncDropGuard::new(PlainOpenFile {
                file: Arc::new(file),
                path,
                flags,
            }),
        ))
    }

    async fn fsync(&self, _datasync: bool) -> FsResult<()> {
        Ok(())
    }
}

pub struct PlainNode {
    store: Arc<BackingStore>,
    path: AbsolutePathBuf,
}

impl PlainNode {
    async fn metadata(&self) -> FsResult<Metadata> {
        let path = PathBuf::from(self.path.as_str());
        blocking(Arc::clone(&self.store), move |store| {
            store.symlink_metadata(&path)
        })
        .await
    }
}

impl std::fmt::Debug for PlainNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlainNode")
            .field("path", &self.path.as_str())
            .finish()
    }
}

impl AsyncDrop for PlainNode {
    type Error = FsError;

    async fn async_drop_impl(self) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl Node for PlainNode {
    type Device = PlainDevice;

    async fn as_file(&self) -> FsResult<AsyncDropGuard<PlainFile>> {
        if self.metadata().await?.is_dir() {
            return Err(FsError::NodeIsADirectory);
        }
        Ok(AsyncDropGuard::new(PlainFile {
            store: Arc::clone(&self.store),
            path: self.path.clone(),
        }))
    }

    async fn as_dir(&self) -> FsResult<AsyncDropGuard<PlainDir>> {
        if !self.metadata().await?.is_dir() {
            return Err(FsError::NodeIsNotADirectory);
        }
        Ok(AsyncDropGuard::new(PlainDir {
            store: Arc::clone(&self.store),
            path: self.path.clone(),
        }))
    }

    async fn as_symlink(&self) -> FsResult<AsyncDropGuard<PlainSymlink>> {
        if !self.metadata().await?.file_type().is_symlink() {
            return Err(FsError::NodeIsNotASymlink);
        }
        Ok(AsyncDropGuard::new(PlainSymlink {
            store: Arc::clone(&self.store),
            path: self.path.clone(),
        }))
    }

    async fn getattr(&self) -> FsResult<NodeAttrs> {
        Ok(node_attrs(&self.metadata().await?))
    }

    async fn setattr(
        &self,
        mode: Option<Mode>,
        uid: Option<Uid>,
        gid: Option<Gid>,
        size: Option<NumBytes>,
        atime: Option<SystemTime>,
        mtime: Option<SystemTime>,
        _ctime: Option<SystemTime>,
    ) -> FsResult<NodeAttrs> {
        let path = PathBuf::from(self.path.as_str());
        let metadata = blocking(Arc::clone(&self.store), move |store| {
            store.set_attrs(
                &path,
                mode.map(u32::from),
                uid.map(u32::from),
                gid.map(u32::from),
                size.map(u64::from),
                atime,
                mtime,
            )
        })
        .await?;
        Ok(node_attrs(&metadata))
    }
}

pub struct PlainFile {
    store: Arc<BackingStore>,
    path: AbsolutePathBuf,
}

impl std::fmt::Debug for PlainFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlainFile")
            .field("path", &self.path.as_str())
            .finish()
    }
}

impl AsyncDrop for PlainFile {
    type Error = FsError;

    async fn async_drop_impl(self) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl File for PlainFile {
    type Device = PlainDevice;

    async fn into_open(
        this: AsyncDropGuard<Self>,
        flags: OpenInFlags,
    ) -> FsResult<AsyncDropGuard<PlainOpenFile>> {
        let this = this.unsafe_into_inner_dont_drop();
        let path = PathBuf::from(this.path.as_str());
        let access = access_flags(flags);

        let file = blocking(Arc::clone(&this.store), move |store| {
            store.open_file(&path, access)
        })
        .await?;

        Ok(AsyncDropGuard::new(PlainOpenFile {
            file: Arc::new(file),
            path: this.path,
            flags,
        }))
    }
}

pub struct PlainOpenFile {
    file: Arc<StdFile>,
    path: AbsolutePathBuf,
    flags: OpenInFlags,
}

impl std::fmt::Debug for PlainOpenFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlainOpenFile")
            .field("path", &self.path.as_str())
            .field("flags", &self.flags)
            .finish()
    }
}

impl AsyncDrop for PlainOpenFile {
    type Error = FsError;

    async fn async_drop_impl(self) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl OpenFile for PlainOpenFile {
    async fn getattr(&self) -> FsResult<NodeAttrs> {
        let file = Arc::clone(&self.file);
        let metadata = blocking_io(move || file.metadata()).await?;
        Ok(node_attrs(&metadata))
    }

    async fn setattr(
        &self,
        mode: Option<Mode>,
        uid: Option<Uid>,
        gid: Option<Gid>,
        size: Option<NumBytes>,
        atime: Option<SystemTime>,
        mtime: Option<SystemTime>,
        _ctime: Option<SystemTime>,
    ) -> FsResult<NodeAttrs> {
        let file = Arc::clone(&self.file);
        let metadata = blocking_io(move || {
            set_file_attrs(
                &file,
                mode.map(u32::from),
                uid.map(u32::from),
                gid.map(u32::from),
                size.map(u64::from),
                atime,
                mtime,
            )
        })
        .await?;
        Ok(node_attrs(&metadata))
    }

    async fn read(&self, offset: NumBytes, size: NumBytes) -> FsResult<Data> {
        if self.flags == OpenInFlags::Write {
            return Err(FsError::ReadOnWriteOnlyFileDescriptor);
        }

        let file = Arc::clone(&self.file);
        let offset = u64::from(offset);
        let size = usize::try_from(u64::from(size)).unwrap_or(usize::MAX);

        let data = blocking_io(move || {
            let mut buffer = vec![0u8; size];
            let read = file.read_at(&mut buffer, offset)?;
            buffer.truncate(read);
            Ok(buffer)
        })
        .await?;

        Ok(Data::from(data))
    }

    async fn write(&self, offset: NumBytes, data: Data) -> FsResult<()> {
        if self.flags == OpenInFlags::Read {
            return Err(FsError::WriteOnReadOnlyFileDescriptor);
        }

        let file = Arc::clone(&self.file);
        let offset = u64::from(offset);
        let data = data.as_ref().to_vec();

        blocking_io(move || file.write_at(&data, offset).map(|_| ())).await
    }

    async fn flush(&self) -> FsResult<()> {
        Ok(())
    }

    async fn fsync(&self, datasync: bool) -> FsResult<()> {
        let file = Arc::clone(&self.file);
        blocking_io(move || {
            if datasync {
                file.sync_data()
            } else {
                file.sync_all()
            }
        })
        .await
    }
}

pub struct PlainSymlink {
    store: Arc<BackingStore>,
    path: AbsolutePathBuf,
}

impl std::fmt::Debug for PlainSymlink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlainSymlink")
            .field("path", &self.path.as_str())
            .finish()
    }
}

impl AsyncDrop for PlainSymlink {
    type Error = FsError;

    async fn async_drop_impl(self) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl Symlink for PlainSymlink {
    type Device = PlainDevice;

    fn into_node(this: AsyncDropGuard<Self>) -> AsyncDropGuard<PlainNode> {
        let this = this.unsafe_into_inner_dont_drop();
        AsyncDropGuard::new(PlainNode {
            store: this.store,
            path: this.path,
        })
    }

    async fn target(&self) -> FsResult<String> {
        let path = PathBuf::from(self.path.as_str());
        let target = blocking(Arc::clone(&self.store), move |store| store.read_link(&path)).await?;

        target
            .into_os_string()
            .into_string()
            .map_err(|_| FsError::InvalidPath)
    }
}

async fn blocking<T, F>(store: Arc<BackingStore>, operation: F) -> FsResult<T>
where
    F: FnOnce(&BackingStore) -> io::Result<T> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(move || operation(&store))
        .await
        .map_err(|_| FsError::Custom {
            error_code: libc::EIO,
        })?
        .map_err(io_error)
}

async fn blocking_io<T, F>(operation: F) -> FsResult<T>
where
    F: FnOnce() -> io::Result<T> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|_| FsError::Custom {
            error_code: libc::EIO,
        })?
        .map_err(io_error)
}

fn access_flags(flags: OpenInFlags) -> libc::c_int {
    match flags {
        OpenInFlags::Read => libc::O_RDONLY,
        OpenInFlags::Write => libc::O_WRONLY,
        OpenInFlags::ReadWrite => libc::O_RDWR,
    }
}

fn set_file_attrs(
    file: &StdFile,
    mode: Option<u32>,
    uid: Option<u32>,
    gid: Option<u32>,
    size: Option<u64>,
    atime: Option<SystemTime>,
    mtime: Option<SystemTime>,
) -> io::Result<Metadata> {
    let fd = file.as_raw_fd();

    if let Some(size) = size {
        cvt(unsafe { libc::ftruncate(fd, size as libc::off_t) })?;
    }
    if let Some(mode) = mode {
        cvt(unsafe { libc::fchmod(fd, (mode & 0o7777) as libc::mode_t) })?;
    }
    if uid.is_some() || gid.is_some() {
        let uid = uid.map_or(!0, |uid| uid as libc::uid_t);
        let gid = gid.map_or(!0, |gid| gid as libc::gid_t);
        cvt(unsafe { libc::fchown(fd, uid, gid) })?;
    }
    if atime.is_some() || mtime.is_some() {
        let times = [
            system_time_to_timespec(atime),
            system_time_to_timespec(mtime),
        ];
        cvt(unsafe { libc::futimens(fd, times.as_ptr()) })?;
    }

    file.metadata()
}

fn system_time_to_timespec(time: Option<SystemTime>) -> libc::timespec {
    match time.and_then(|time| time.duration_since(UNIX_EPOCH).ok()) {
        Some(duration) => libc::timespec {
            tv_sec: duration.as_secs() as libc::time_t,
            tv_nsec: duration.subsec_nanos() as libc::c_long,
        },
        None => libc::timespec {
            tv_sec: 0,
            tv_nsec: libc::UTIME_OMIT,
        },
    }
}

fn cvt(result: libc::c_int) -> io::Result<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn io_error(error: io::Error) -> FsError {
    match error.raw_os_error() {
        Some(error_code) => FsError::Custom { error_code },
        None => FsError::Custom {
            error_code: libc::EIO,
        },
    }
}

fn node_kind(metadata: &Metadata) -> NodeKind {
    let file_type = metadata.file_type();
    if file_type.is_dir() {
        NodeKind::Dir
    } else if file_type.is_symlink() {
        NodeKind::Symlink
    } else {
        NodeKind::File
    }
}

fn node_attrs(metadata: &Metadata) -> NodeAttrs {
    NodeAttrs {
        nlink: u32::try_from(metadata.nlink()).unwrap_or(u32::MAX),
        mode: Mode::from(metadata.mode()),
        uid: Uid::from(metadata.uid()),
        gid: Gid::from(metadata.gid()),
        num_bytes: NumBytes::from(metadata.len()),
        num_blocks: Some(metadata.blocks()),
        atime: system_time(metadata.atime(), metadata.atime_nsec()),
        mtime: system_time(metadata.mtime(), metadata.mtime_nsec()),
        ctime: system_time(metadata.ctime(), metadata.ctime_nsec()),
    }
}

fn system_time(seconds: i64, nanos: i64) -> SystemTime {
    let nanos = u32::try_from(nanos.clamp(0, 999_999_999)).unwrap_or(0);
    if seconds >= 0 {
        UNIX_EPOCH + Duration::new(seconds as u64, nanos)
    } else {
        UNIX_EPOCH - Duration::new(seconds.unsigned_abs(), 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn move_child_to_renames_between_directories() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("f"), b"move").unwrap();

        let store = Arc::new(BackingStore::new(tmp.path()).unwrap());
        let device = PlainDevice::new(store);

        let root = device.rootdir().await.unwrap();
        let (_, dst) = root
            .create_child_dir(
                PathComponent::try_from_str("dst").unwrap(),
                Mode::from(0o755),
                Uid::from(0u32),
                Gid::from(0u32),
            )
            .await
            .unwrap();

        root.move_child_to(
            PathComponent::try_from_str("f").unwrap(),
            dst,
            PathComponent::try_from_str("g").unwrap(),
        )
        .await
        .unwrap();

        assert!(tmp.path().join("dst/g").is_file());

        root.async_drop().await.unwrap();
        device.async_drop().await.unwrap();
    }
}
