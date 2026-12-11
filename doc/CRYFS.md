# CryFS integration

`rust-hdmaster` can mount a CryFS encrypted vault directly, in process,
using CryFS's own encryption, block storage and filesystem
implementation. No `cryfs` subprocess is started and no second FUSE
mount is created.

## Pinned revision

| Item | Value |
| --- | --- |
| Repository | <https://github.com/cryfs/cryfs> |
| Revision | `e2da97b1d6e33eefeec7f52bc8859c3ddc60e85d` |
| CryFS version | `2.0.0-alpha3` |
| Upstream Rust edition | 2024, `rust-version = "1.95"` |
| FUSE layer | `fuser` 0.17 (the version the pinned `rustfs` uses) |

Every CryFS dependency in `Cargo.toml` points at that one revision.
Do not follow `main`, do not bump a single CryFS crate, and do not
upgrade `fuser` past what the pinned `rustfs` adapter supports without
re-testing the adapter.

CryFS 2.0 is alpha software and its public Rust API is explicitly not
final. Use disposable vaults while working on this integration, and do
not treat the integration as production ready.

## Workspace configuration

`Cargo.toml` sets `[workspace] resolver = "1"` with an empty member
list. That keeps this package out of any parent workspace and makes the
resolver treat build-dependencies the way the pinned CryFS tree expects;
with resolver 2 the `git2`/`libgit2-sys` build dependency chain pulled in
`openssl` in a way that failed to build here.

CryFS also has a `git2`-based build helper (`git2version`), which is what
makes the resolver setting matter: it drags `libgit2-sys` and
`openssl-sys` into the *build-dependency* graph, where resolver 2 would
build a second, non-vendored copy of `openssl-sys`. It is a build-time
dependency only.

## Architecture

``` text
            HdMasterDevice<B>          src/fuse/overlay
                    |
        virtual files key / pub
                    |
        +-----------+-----------+
        |                       |
   PlainDevice              CryDevice<..>     src/fuse/backing
   (directory)              (CryFS vault)
        |                       |
   BackingStore            OnDiskBlockStore
   (root fd)                     |
                            EncryptedBlockStore
                                 |
                            IntegrityBlockStore
                                 |
                             BlobStoreOnBlocks
```

`HdMasterDevice<B>` is a decorator over any `cryfs_rustfs`
`object_based_api::Device`. It forwards every ordinary operation to `B`
and only intercepts directory lookup and enumeration for the virtual
names. Because the `Device` API uses generic associated types, the
decorator is generic; a `dyn Device` trait object cannot express it.

The CryFS backing builds the same block store stack the `cryfs` CLI
builds (`cryfs_cli_utils::setup_blockstore_stack`), loads a `CryDevice`
from the vault's `cryfs.config`, runs `sanity_check()`, and hands the
device to the overlay. Mounting therefore happens inside the block store
callback: the concrete encrypted block store type is only nameable
there.

## Local state directory

CryFS keeps per-filesystem integrity data and the client id outside the
vault, in a local state directory:

-   `--cryfs-state-dir <DIR>` if given,
-   else `$CRYFS_LOCAL_STATE_DIR`,
-   else `$XDG_DATA_HOME/cryfs`,
-   else `~/.local/share/cryfs`.

Point it at the same directory the `cryfs` CLI uses, otherwise CryFS
sees a new client and a new integrity record for the same vault.

## Password and interactive questions

The password is read from the terminal by CryFS's own
`InteractivePasswordProvider`; there is no `--password` argument, so no
password appears in the process list or shell history. A
non-interactive password source is not implemented.

HDMaster answers no interactive CryFS security question. If CryFS asks
whether to migrate the storage format, to accept a changed encryption
key, to accept a replaced filesystem, or to disable single-client mode,
the mount fails with an error and the user has to resolve the state with
the `cryfs` CLI first. Silently answering "yes" would defeat the point of
those checks.

## Integrity

Blocks are always opened with `AllowIntegrityViolations::DontAllowViolations`.
An integrity violation cancels the mount through CryFS's unmount trigger
and the process exits with an error instead of continuing to serve
possibly tampered data. `missing_block_is_integrity_violation` follows
the vault's own configuration.

## Self-mounting

A CryFS vault cannot be mounted over itself, and the mountpoint must not
be inside the vault. CryFS's block store resolves the vault directory by
path for every block access, so a mount over the vault would read the
decrypted view back as ciphertext. Both cases are rejected before
mounting; use a separate mountpoint directory.

The plain backing has no such restriction; see
[DESIGN.md](DESIGN.md#7-self-mounting-and-pinned-backing-directory).

## Mount options

Both backings mount with `-o default_permissions`, `-o noatime`, subtype
`hdmaster`, and `SessionACL::Owner`. The mount is never widened to
`allow_other`/`allow_root`.

## Status

Implemented and covered by tests:

-   the overlay device, virtual files, policy, and read/write paths,
    driven directly through the `rustfs` object API (`tests/overlay.rs`);
-   the plain backing, including writes and attribute changes;
-   CLI selection, validation, and both mount paths (type-checked
    against the real `RustfsFuserBackend` bounds).

The virtual files `key` and `pub` are read-only in both backing modes.
Every mutation of those names is rejected with `EROFS`.

Not verified in this environment:

-   an actual mount: the build container has no `/dev/fuse`, so no
    runtime mount, unmount, or FUSE request/response was exercised.

Not implemented:

-   creating a new vault (`CryDevice::create_new_filesystem`);
-   any non-interactive password handling.

## Upgrading CryFS

1.  Pick a new revision and update every CryFS dependency in
    `Cargo.toml` to it; they must stay in lockstep.
2.  Re-read `crates/rustfs/src/object_based_api/interface/*` and
    `crates/cryfs-filesystem/src/filesystem/device.rs` for changed
    signatures and bounds.
3.  Re-run `cargo check --all-targets`, `cargo test`, and, on a machine
    with `/dev/fuse`, a mount/read/unmount smoke test with a disposable
    vault.
4.  Update this document.
