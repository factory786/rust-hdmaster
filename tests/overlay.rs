//! Drives the HDMaster overlay through the CryFS `rustfs` object API.
//!
//! These tests exercise the same code path the FUSE backend uses, without
//! needing `/dev/fuse`.

use std::path::Path;
use std::sync::Arc;

use cryfs_rustfs::object_based_api::{Device, Dir, File, Node, OpenFile, Symlink};
use cryfs_rustfs::{Data, FsError, Gid, Mode, NumBytes, OpenInFlags, Uid};
use cryfs_utils::async_drop::AsyncDropGuard;
use cryfs_utils::path::{AbsolutePath, PathComponent};
use cryfs_utils::with_async_drop;

use rust_hdmaster::fuse::backing::{BackingStore, PlainDevice};
use rust_hdmaster::fuse::generator::FillerGenerator;
use rust_hdmaster::fuse::overlay::HdMasterDevice;
use rust_hdmaster::fuse::policy::{AlwaysExposePolicy, VirtualFilePolicy};

type Device_ = HdMasterDevice<PlainDevice, FillerGenerator, AlwaysExposePolicy>;

fn device(root: &Path) -> AsyncDropGuard<Device_> {
    let store = Arc::new(BackingStore::new(root).unwrap());
    HdMasterDevice::new(
        PlainDevice::new(store),
        FillerGenerator,
        AlwaysExposePolicy,
        Uid::from(0u32),
        Gid::from(0u32),
    )
}

fn component(name: &str) -> &PathComponent {
    PathComponent::try_from_str(name).unwrap()
}

fn names(entries: &[cryfs_rustfs::DirEntry]) -> Vec<String> {
    let mut names: Vec<String> = entries
        .iter()
        .map(|entry| entry.name.as_str().to_owned())
        .collect();
    names.sort();
    names
}

async fn read_all(open: &AsyncDropGuard<impl OpenFile>) -> Vec<u8> {
    open.read(NumBytes::from(0u64), NumBytes::from(4096u64))
        .await
        .unwrap()
        .as_ref()
        .to_vec()
}

#[tokio::test]
async fn root_lists_backing_and_virtual_entries() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), b"hello").unwrap();
    std::fs::create_dir(tmp.path().join("sub")).unwrap();

    let device = device(tmp.path());
    let result: Result<(), FsError> = with_async_drop!(device, {
        let root = device.rootdir().await?;
        with_async_drop!(root, {
            assert_eq!(
                names(&root.entries().await?),
                vec!["a.txt", "key", "pub", "sub"]
            );
            Ok(())
        })
    });
    result.unwrap();
}

#[tokio::test]
async fn virtual_key_and_pub_return_generated_content() {
    let tmp = tempfile::tempdir().unwrap();

    let device = device(tmp.path());
    let result: Result<(), FsError> = with_async_drop!(device, {
        let root = device.rootdir().await?;
        with_async_drop!(root, {
            for name in ["key", "pub"] {
                let node = root.lookup_child(component(name)).await?;
                let expected = format!("GENERATED {} CONTENT for /\n", name);

                let attrs = node.getattr().await?;
                assert_eq!(attrs.num_bytes, NumBytes::from(expected.len() as u64));
                assert_eq!(attrs.mode.node_kind(), cryfs_rustfs::NodeKind::File);

                let file = node.as_file().await?;
                let open = File::into_open(file, OpenInFlags::Read).await?;
                with_async_drop!(open, {
                    assert_eq!(read_all(&open).await, expected.as_bytes());
                    Ok::<(), FsError>(())
                })?;
                node.async_drop().await?;
            }
            Ok(())
        })
    });
    result.unwrap();
}

#[tokio::test]
async fn virtual_files_are_read_only() {
    let tmp = tempfile::tempdir().unwrap();

    let device = device(tmp.path());
    let result: Result<(), FsError> = with_async_drop!(device, {
        let root = device.rootdir().await?;
        with_async_drop!(root, {
            let node = root.lookup_child(component("key")).await?;
            let file = node.as_file().await?;
            let error = File::into_open(file, OpenInFlags::Write).await.unwrap_err();
            assert_eq!(error.system_error_code(), libc::EROFS);

            let error = node
                .setattr(None, None, None, None, None, None, None)
                .await
                .unwrap_err();
            assert_eq!(error.system_error_code(), libc::EROFS);

            let error = root
                .remove_child_file_or_symlink(component("key"))
                .await
                .unwrap_err();
            assert_eq!(error.system_error_code(), libc::EROFS);

            node.async_drop().await?;
            Ok(())
        })
    });
    result.unwrap();
}

#[tokio::test]
async fn backing_files_and_directories_are_passed_through() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), b"hello").unwrap();
    std::fs::create_dir(tmp.path().join("sub")).unwrap();
    std::fs::write(tmp.path().join("sub/b.txt"), b"nested").unwrap();

    let device = device(tmp.path());
    let result: Result<(), FsError> = with_async_drop!(device, {
        let root = device.rootdir().await?;
        with_async_drop!(root, {
            let node = root.lookup_child(component("a.txt")).await?;
            assert_eq!(node.getattr().await?.num_bytes, NumBytes::from(5u64));
            let file = node.as_file().await?;
            let open = File::into_open(file, OpenInFlags::Read).await?;
            with_async_drop!(open, {
                assert_eq!(read_all(&open).await, b"hello");
                Ok::<(), FsError>(())
            })?;
            node.async_drop().await?;

            let sub_node = root.lookup_child(component("sub")).await?;
            let sub = sub_node.as_dir().await?;
            with_async_drop!(sub, {
                assert_eq!(names(&sub.entries().await?), vec!["b.txt", "key", "pub"]);
                Ok::<(), FsError>(())
            })?;
            sub_node.async_drop().await?;

            Ok(())
        })
    });
    result.unwrap();
}

#[tokio::test]
async fn virtual_content_is_per_directory() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("sub")).unwrap();

    let device = device(tmp.path());
    let result: Result<(), FsError> = with_async_drop!(device, {
        let root = device.rootdir().await?;
        with_async_drop!(root, {
            let sub_node = root.lookup_child(component("sub")).await?;
            let sub = sub_node.as_dir().await?;
            with_async_drop!(sub, {
                let key = sub.lookup_child(component("key")).await?;
                let file = key.as_file().await?;
                let open = File::into_open(file, OpenInFlags::Read).await?;
                with_async_drop!(open, {
                    let content = String::from_utf8(read_all(&open).await).unwrap();
                    assert!(
                        content.contains("for /sub"),
                        "unexpected content: {content}"
                    );
                    Ok::<(), FsError>(())
                })?;
                key.async_drop().await?;
                Ok::<(), FsError>(())
            })?;
            sub_node.async_drop().await?;
            Ok(())
        })
    });
    result.unwrap();
}

#[tokio::test]
async fn virtual_entries_take_precedence_over_backing_names() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("key"), b"backing key").unwrap();

    let device = device(tmp.path());
    let result: Result<(), FsError> = with_async_drop!(device, {
        let root = device.rootdir().await?;
        with_async_drop!(root, {
            let entries = root.entries().await?;
            assert_eq!(names(&entries), vec!["key", "pub"]);

            let key = root.lookup_child(component("key")).await?;
            let file = key.as_file().await?;
            let open = File::into_open(file, OpenInFlags::Read).await?;
            with_async_drop!(open, {
                let content = read_all(&open).await;
                assert_ne!(content, b"backing key");
                assert!(String::from_utf8_lossy(&content).starts_with("GENERATED key"));
                Ok::<(), FsError>(())
            })?;
            key.async_drop().await?;
            Ok(())
        })
    });
    result.unwrap();
}

struct HideAll;

impl VirtualFilePolicy for HideAll {
    fn expose(&self, _path: &Path) -> bool {
        false
    }
}

#[tokio::test]
async fn policy_can_hide_virtual_files() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), b"hello").unwrap();

    let store = Arc::new(BackingStore::new(tmp.path()).unwrap());
    let device: AsyncDropGuard<HdMasterDevice<PlainDevice, FillerGenerator, HideAll>> =
        HdMasterDevice::new(
            PlainDevice::new(store),
            FillerGenerator,
            HideAll,
            Uid::from(0u32),
            Gid::from(0u32),
        );

    let result: Result<(), FsError> = with_async_drop!(device, {
        let root = device.rootdir().await?;
        with_async_drop!(root, {
            assert_eq!(names(&root.entries().await?), vec!["a.txt"]);
            let error = root.lookup_child(component("key")).await.unwrap_err();
            assert_eq!(error.system_error_code(), libc::ENOENT);
            Ok(())
        })
    });
    result.unwrap();
}

#[tokio::test]
async fn symlinks_are_passed_through() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), b"hello").unwrap();
    std::os::unix::fs::symlink("a.txt", tmp.path().join("link")).unwrap();

    let device = device(tmp.path());
    let result: Result<(), FsError> = with_async_drop!(device, {
        let root = device.rootdir().await?;
        with_async_drop!(root, {
            let node = root.lookup_child(component("link")).await?;
            assert_eq!(
                node.getattr().await?.mode.node_kind(),
                cryfs_rustfs::NodeKind::Symlink
            );
            let link = node.as_symlink().await?;
            with_async_drop!(link, {
                assert_eq!(link.target().await?, "a.txt");
                Ok::<(), FsError>(())
            })?;
            node.async_drop().await?;
            Ok(())
        })
    });
    result.unwrap();
}

#[tokio::test]
async fn backing_attributes_are_preserved() {
    use std::os::unix::fs::MetadataExt;

    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("a.txt");
    std::fs::write(&path, b"hello").unwrap();
    let metadata = std::fs::metadata(&path).unwrap();

    let device = device(tmp.path());
    let result: Result<(), FsError> = with_async_drop!(device, {
        let root = device.rootdir().await?;
        with_async_drop!(root, {
            let node = root.lookup_child(component("a.txt")).await?;
            let attrs = node.getattr().await?;
            assert_eq!(u32::from(attrs.mode), metadata.mode());
            assert_eq!(u32::from(attrs.uid), metadata.uid());
            assert_eq!(u32::from(attrs.gid), metadata.gid());
            assert_eq!(attrs.num_bytes, NumBytes::from(metadata.len()));
            node.async_drop().await?;
            Ok(())
        })
    });
    result.unwrap();
}

#[tokio::test]
async fn backing_files_can_be_created_and_written() {
    let tmp = tempfile::tempdir().unwrap();

    let device = device(tmp.path());
    let result: Result<(), FsError> = with_async_drop!(device, {
        let root = device.rootdir().await?;
        with_async_drop!(root, {
            let (attrs, node, open) = root
                .create_and_open_file(
                    component("new.txt"),
                    Mode::from(0o644),
                    Uid::from(0u32),
                    Gid::from(0u32),
                    OpenInFlags::ReadWrite,
                )
                .await?;
            assert_eq!(attrs.num_bytes, NumBytes::from(0u64));

            with_async_drop!(open, {
                open.write(NumBytes::from(0u64), Data::from(b"hello".to_vec()))
                    .await?;
                assert_eq!(read_all(&open).await, b"hello");
                Ok::<(), FsError>(())
            })?;

            node.async_drop().await?;
            assert_eq!(std::fs::read(tmp.path().join("new.txt")).unwrap(), b"hello");
            Ok(())
        })
    });
    result.unwrap();
}

#[tokio::test]
async fn backing_files_can_be_written_and_truncated() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), b"hello").unwrap();

    let device = device(tmp.path());
    let result: Result<(), FsError> = with_async_drop!(device, {
        let root = device.rootdir().await?;
        with_async_drop!(root, {
            let node = root.lookup_child(component("a.txt")).await?;
            let file = node.as_file().await?;
            let open = File::into_open(file, OpenInFlags::Write).await?;
            with_async_drop!(open, {
                open.write(NumBytes::from(0u64), Data::from(b"HE".to_vec()))
                    .await?;
                let error = open
                    .read(NumBytes::from(0u64), NumBytes::from(16u64))
                    .await
                    .unwrap_err();
                assert_eq!(error.system_error_code(), libc::EBADF);
                Ok::<(), FsError>(())
            })?;
            node.async_drop().await?;

            assert_eq!(std::fs::read(tmp.path().join("a.txt")).unwrap(), b"HEllo");

            let node = root.lookup_child(component("a.txt")).await?;
            let attrs = node
                .setattr(
                    Some(Mode::from(0o600)),
                    None,
                    None,
                    Some(NumBytes::from(2u64)),
                    None,
                    None,
                    None,
                )
                .await?;
            assert_eq!(attrs.num_bytes, NumBytes::from(2u64));
            assert_eq!(u32::from(attrs.mode) & 0o777, 0o600);
            node.async_drop().await?;

            assert_eq!(std::fs::read(tmp.path().join("a.txt")).unwrap(), b"HE");

            let node = root.lookup_child(component("a.txt")).await?;
            let file = node.as_file().await?;
            let open = File::into_open(file, OpenInFlags::Read).await?;
            with_async_drop!(open, {
                let error = open
                    .write(NumBytes::from(0u64), Data::from(b"x".to_vec()))
                    .await
                    .unwrap_err();
                assert_eq!(error.system_error_code(), libc::EBADF);
                Ok::<(), FsError>(())
            })?;
            node.async_drop().await?;

            Ok(())
        })
    });
    result.unwrap();
}

#[tokio::test]
async fn backing_directories_symlinks_and_renames_are_supported() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("top"), b"top").unwrap();

    let device = device(tmp.path());
    let result: Result<(), FsError> = with_async_drop!(device, {
        device
            .rename(
                AbsolutePath::try_from_str("/top").unwrap(),
                AbsolutePath::try_from_str("/top2").unwrap(),
            )
            .await?;
        assert!(tmp.path().join("top2").is_file());

        let root = device.rootdir().await?;
        with_async_drop!(root, {
            let (dir_attrs, sub) = root
                .create_child_dir(
                    component("d"),
                    Mode::from(0o755),
                    Uid::from(0u32),
                    Gid::from(0u32),
                )
                .await?;
            assert_eq!(dir_attrs.mode.node_kind(), cryfs_rustfs::NodeKind::Dir);

            with_async_drop!(sub, {
                let (_, node, open) = sub
                    .create_and_open_file(
                        component("f"),
                        Mode::from(0o644),
                        Uid::from(0u32),
                        Gid::from(0u32),
                        OpenInFlags::ReadWrite,
                    )
                    .await?;
                with_async_drop!(open, {
                    open.write(NumBytes::from(0u64), Data::from(b"abc".to_vec()))
                        .await?;
                    Ok::<(), FsError>(())
                })?;
                node.async_drop().await?;

                sub.rename_child(component("f"), component("g")).await?;
                assert!(tmp.path().join("d/g").is_file());

                let (_, link) = sub
                    .create_child_symlink(component("l"), "g", Uid::from(0u32), Gid::from(0u32))
                    .await?;
                with_async_drop!(link, {
                    assert_eq!(link.target().await?, "g");
                    Ok::<(), FsError>(())
                })?;

                sub.remove_child_file_or_symlink(component("l")).await?;
                sub.remove_child_file_or_symlink(component("g")).await?;
                Ok::<(), FsError>(())
            })?;

            root.remove_child_dir(component("d")).await?;

            Ok(())
        })
    });
    result.unwrap();
}

#[tokio::test]
async fn virtual_files_reject_every_mutation() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), b"hello").unwrap();

    let device = device(tmp.path());
    let result: Result<(), FsError> = with_async_drop!(device, {
        let error = device
            .rename(
                AbsolutePath::try_from_str("/key").unwrap(),
                AbsolutePath::try_from_str("/x").unwrap(),
            )
            .await
            .unwrap_err();
        assert_eq!(error.system_error_code(), libc::EROFS);

        let error = device
            .rename(
                AbsolutePath::try_from_str("/a.txt").unwrap(),
                AbsolutePath::try_from_str("/pub").unwrap(),
            )
            .await
            .unwrap_err();
        assert_eq!(error.system_error_code(), libc::EROFS);

        let root = device.rootdir().await?;
        with_async_drop!(root, {
            let error = root
                .create_and_open_file(
                    component("key"),
                    Mode::from(0o644),
                    Uid::from(0u32),
                    Gid::from(0u32),
                    OpenInFlags::ReadWrite,
                )
                .await
                .unwrap_err();
            assert_eq!(error.system_error_code(), libc::EROFS);

            let error = root
                .create_child_dir(
                    component("pub"),
                    Mode::from(0o755),
                    Uid::from(0u32),
                    Gid::from(0u32),
                )
                .await
                .unwrap_err();
            assert_eq!(error.system_error_code(), libc::EROFS);

            let error = root
                .create_child_symlink(component("key"), "a.txt", Uid::from(0u32), Gid::from(0u32))
                .await
                .unwrap_err();
            assert_eq!(error.system_error_code(), libc::EROFS);

            let error = root
                .remove_child_file_or_symlink(component("key"))
                .await
                .unwrap_err();
            assert_eq!(error.system_error_code(), libc::EROFS);

            let error = root.remove_child_dir(component("pub")).await.unwrap_err();
            assert_eq!(error.system_error_code(), libc::EROFS);

            let error = root
                .rename_child(component("key"), component("other"))
                .await
                .unwrap_err();
            assert_eq!(error.system_error_code(), libc::EROFS);

            let error = root
                .rename_child(component("a.txt"), component("pub"))
                .await
                .unwrap_err();
            assert_eq!(error.system_error_code(), libc::EROFS);

            let node = root.lookup_child(component("key")).await?;
            let error = node
                .setattr(
                    None,
                    None,
                    None,
                    Some(NumBytes::from(0u64)),
                    None,
                    None,
                    None,
                )
                .await
                .unwrap_err();
            assert_eq!(error.system_error_code(), libc::EROFS);
            node.async_drop().await?;

            let node = root.lookup_child(component("key")).await?;
            let file = node.as_file().await?;
            let error = File::into_open(file, OpenInFlags::ReadWrite)
                .await
                .unwrap_err();
            assert_eq!(error.system_error_code(), libc::EROFS);
            node.async_drop().await?;

            Ok(())
        })
    });
    result.unwrap();
}
