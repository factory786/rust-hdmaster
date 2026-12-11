# rust-hdmaster

`rust-hdmaster` is a Rust-based, extensible hierarchical deterministic
(HD) key-management and key-generation project. It separates
cryptographic operations, algorithm implementations, serialization, and
filesystem access.

## Main subsystems

-   **Core (`src/core`)** --- common key-generation and HD concepts:
    seeds, derivation paths, keys, nodes, and errors. Elliptic-curve HD
    derivation is the current focus. RSA and other key families are
    intended to fit into the broader key-generation model without being
    forced into HD schemes they do not support.
-   **Providers (`src/provider`)** --- plugin-style implementations for
    concrete algorithms and derivation schemes. The current tree
    includes BIP-32/secp256k1 and SLIP-0010/Ed25519 and P-256.
-   **Serialization (`src/serialize`)** --- conversion of internal key
    material into external key encodings. Serialization is separate from
    derivation; PEM, DER, OpenSSH, and OpenPGP are distinct formats and
    require correct format-specific structures.
-   **FUSE (`src/fuse`)** --- a managed virtual filesystem that presents
    a backing store and adds virtual files named `key` and `pub`. These
    files generate private- and public-key representations according to
    the generation context associated with their directory path. The
    backing store is either a plain directory or a CryFS encrypted
    vault, opened in process through CryFS's own filesystem
    implementation.

## Source layout

``` text
src/
├── bin/
│   ├── fuse.rs
│   └── hdmaster.rs
├── core/
│   ├── derivation.rs
│   ├── error.rs
│   ├── key.rs
│   ├── mod.rs
│   ├── node.rs
│   ├── path.rs
│   └── seed.rs
├── fuse/
│   ├── backing/
│   │   ├── cryfs.rs      # CryFS vault -> CryDevice
│   │   ├── mod.rs
│   │   ├── plain.rs      # directory -> rustfs Device
│   │   └── store.rs      # descriptor-relative directory access
│   ├── cli.rs            # --backing / --source / --mountpoint
│   ├── generator.rs
│   ├── mod.rs
│   ├── overlay/          # HdMasterDevice<B> decorator
│   │   ├── content.rs
│   │   ├── dir.rs
│   │   ├── file.rs
│   │   ├── mod.rs
│   │   ├── node.rs
│   │   ├── open_file.rs
│   │   └── symlink.rs
│   ├── policy.rs
│   └── virtual_file.rs
├── provider/
│   ├── bip32/
│   │   ├── mod.rs
│   │   └── secp.rs
│   ├── slip10/
│   │   ├── ed25519.rs
│   │   ├── mod.rs
│   │   └── p256.rs
│   ├── mod.rs
│   └── registry.rs
├── serialize/
│   └── mod.rs
└── lib.rs
```

## How the FUSE view works

The mounted view combines ordinary files and directories from a backing
store with virtual entries supplied by HDMaster. The FUSE server is
CryFS's `rustfs` backend (`fuser` 0.17); HDMaster implements the
object-based `Device` interface and does not speak the FUSE protocol
itself. When the exposure
policy allows virtual files in a directory, `key` and `pub` appear in
directory listings even if they do not exist on disk. Opening and
reading these entries invokes the generator.

Conceptually:

``` text
some/path/
├── ordinary-file
├── subdirectory/
├── key       # virtual private-key output
└── pub       # virtual public-key output
```

The current `AlwaysExposePolicy` is an initial policy that exposes the
virtual files in every directory. It can later be replaced with a
path-aware policy that determines which directories represent valid
generation contexts.

The FUSE implementation passes ordinary backing-file and directory
mutations through to the backing store. Creating, writing, truncating,
renaming, changing attributes, and removing backed entries work for both
the plain and CryFS backings. The virtual files `key` and `pub` remain
read-only: attempts to create, write, truncate, rename, or remove them
fail with `EROFS`, so generated output can never be overwritten or
silently replaced.

## Backing modes

``` bash
# ordinary directory
hdmaster fuse --backing plain --source /data/my-files --mountpoint /mnt/hdmaster

# CryFS encrypted vault
hdmaster fuse --backing cryfs --source /data/encrypted-vault --mountpoint /mnt/hdmaster

# a directory mounted over itself: `key` and `pub` appear in place
hdmaster fuse --backing plain --source /data/my-files --mountpoint /data/my-files
```

The plain backing reads through a directory descriptor opened before the
mount, so mounting a directory over itself works: the mount does not
recurse into its own view. A CryFS vault cannot be mounted over itself or
contain the mountpoint, because CryFS resolves the vault by path for every
block access.

Both modes use one FUSE server, one overlay implementation, and one copy
of the virtual-file logic. The overlay decorates whichever backing device
was selected at startup; the backing never contains key-generation or
virtual-file logic, and the overlay contains no encryption or block
storage logic.

For the CryFS mode the password is prompted for on the terminal, and the
vault is opened with integrity checks enabled. See
[CRYFS.md](doc/CRYFS.md) for the pinned revision, the local state
directory, integrity handling, and the current limitations.

## Path-driven generation

The intended model is that a directory path identifies a generation
context. A shared path resolver should translate that path into a typed
request containing the relevant provider/algorithm, derivation scheme
and path, variant where applicable, and output format. FUSE callbacks
should not independently interpret path components.

## Build

``` bash
cargo build
cargo build --bin fuse
```

The FUSE executable requires a Linux FUSE environment and suitable mount
permissions/configuration.

Building pulls in the pinned CryFS workspace and therefore a large
dependency tree with its own build helpers. See
[CRYFS.md](doc/CRYFS.md) before changing those dependencies.

## Security

Private-key output is sensitive. Avoid logging seeds, mnemonics,
private-key bytes, or serialized private keys. Minimize secret copies,
use zeroization where practical, apply restrictive permissions to
exported material, validate path components, and use format-aware
serializers. FUSE is an access interface, not a security boundary by
itself.

## Status and limitations

This document describes the architecture and current direction. The
source tree currently contains elliptic-curve providers, a writable FUSE
implementation with plain and CryFS backings, and a placeholder virtual
file generator. The virtual files `key` and `pub` stay read-only while
ordinary backing entries can be created, written, renamed, and removed.
RSA providers, additional serializers, real path-driven generation, and
CryFS vault creation should be treated as future work unless implemented
in the relevant modules. Self-mounting
(`--source DIR --mountpoint DIR`) is implemented for the plain backing;
for CryFS it is rejected.

The CryFS backing has not been exercised in a real mount in the
development container used so far (no `/dev/fuse`); the overlay and the
plain backing are covered by tests that drive the same object API the
FUSE backend uses.

Self-mounting the backing directory on itself
(`--source DIR --mountpoint DIR`) works for the plain backing because every
one of its operations goes through a directory descriptor opened before the
mount. Merely storing such a descriptor would not be enough if any operation
still resolved paths through the mountpoint, and `tests/backing.rs` guards
against that.

See [DESIGN.md](doc/DESIGN.md) for subsystem boundaries, request flow, FUSE
behavior, and implementation considerations.
