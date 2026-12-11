use std::os::unix::fs::MetadataExt;
use std::{fs, path::Path};

use rust_hdmaster::fuse::BackingStore;

#[test]
fn operations_survive_root_rename() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");

    fs::create_dir(&root).unwrap();
    fs::write(root.join("a.txt"), b"hello").unwrap();
    fs::create_dir(root.join("sub")).unwrap();

    let store = BackingStore::new(&root).unwrap();

    // The path is gone, but the descriptor still refers to the directory.
    fs::rename(&root, tmp.path().join("moved")).unwrap();

    assert_eq!(
        store.read_range(Path::new("/a.txt"), 0, 16).unwrap(),
        b"hello"
    );
    assert!(store.metadata(Path::new("/sub")).unwrap().is_dir());

    let names: Vec<String> = store
        .read_dir(Path::new("/"))
        .unwrap()
        .into_iter()
        .map(|(name, _)| name)
        .collect();

    assert_eq!(names, vec!["a.txt".to_string(), "sub".to_string()]);
}

#[test]
fn mutating_operations_are_relative_to_root() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");

    fs::create_dir(&root).unwrap();

    let store = BackingStore::new(&root).unwrap();

    store.create(Path::new("/f"), 0o644).unwrap();
    assert_eq!(store.write(Path::new("/f"), 0, b"abc").unwrap(), 3);
    assert_eq!(store.read_range(Path::new("/f"), 1, 2).unwrap(), b"bc");

    store.mkdir(Path::new("/d"), 0o755).unwrap();
    store.rename(Path::new("/f"), Path::new("/d/g")).unwrap();
    assert_eq!(store.read_range(Path::new("/d/g"), 0, 3).unwrap(), b"abc");

    store.remove_file(Path::new("/d/g")).unwrap();
    store.remove_dir(Path::new("/d")).unwrap();
    assert!(store.metadata(Path::new("/d")).is_err());
}

#[test]
fn reads_ignore_whatever_is_mounted_over_the_root_path() {
    // Stands in for a self-mount (`--source DIR --mountpoint DIR`): once the
    // mount is live, the path leads into the FUSE view while the descriptor
    // still leads to the original directory. Any operation that resolved
    // `root.join(path)` would read the mount instead and recurse.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("dir");

    fs::create_dir(&root).unwrap();
    fs::write(root.join("key"), b"backing").unwrap();

    let store = BackingStore::new(&root).unwrap();

    // Replace what the path points at, the way a mount over it would.
    fs::rename(&root, tmp.path().join("moved")).unwrap();
    fs::create_dir(&root).unwrap();
    fs::write(root.join("shadow"), b"mount view").unwrap();

    let names: Vec<String> = store
        .read_dir(Path::new("/"))
        .unwrap()
        .into_iter()
        .map(|(name, _)| name)
        .collect();

    assert_eq!(names, vec!["key".to_string()]);
    assert_eq!(
        store.read_range(Path::new("/key"), 0, 16).unwrap(),
        b"backing"
    );
    assert!(store.metadata(Path::new("/shadow")).is_err());
}

#[test]
fn paths_cannot_escape_root() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");

    fs::create_dir(&root).unwrap();

    let store = BackingStore::new(&root).unwrap();

    assert!(store.metadata(Path::new("/../root")).is_err());
    assert!(store.read_range(Path::new("/../root"), 0, 1).is_err());
}

#[test]
fn set_attrs_truncates_and_changes_mode() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");

    fs::create_dir(&root).unwrap();

    let store = BackingStore::new(&root).unwrap();

    store.create(Path::new("/f"), 0o644).unwrap();
    store.write(Path::new("/f"), 0, b"abcdef").unwrap();

    let metadata = store
        .set_attrs(
            Path::new("/f"),
            Some(0o600),
            None,
            None,
            Some(2),
            None,
            None,
        )
        .unwrap();

    assert_eq!(metadata.len(), 2);
    assert_eq!(metadata.mode() & 0o777, 0o600);
    assert_eq!(store.read_range(Path::new("/f"), 0, 16).unwrap(), b"ab");
}

#[test]
fn create_open_and_symlink_are_relative_to_root() {
    use std::io::Write as _;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");

    fs::create_dir(&root).unwrap();

    let store = BackingStore::new(&root).unwrap();

    let mut file = store
        .create_open(Path::new("/f"), 0o640, libc::O_WRONLY)
        .unwrap();
    file.write_all(b"data").unwrap();
    drop(file);

    assert_eq!(store.read_range(Path::new("/f"), 0, 16).unwrap(), b"data");
    assert_eq!(
        store.metadata(Path::new("/f")).unwrap().mode() & 0o777,
        0o640
    );

    store.symlink(Path::new("/l"), "f").unwrap();
    assert_eq!(store.read_link(Path::new("/l")).unwrap(), Path::new("f"));
}
