# AGENTS.md

Instructions for AI coding agents and automated contributors working in
`rust-hdmaster`.

## 1. Read the project documentation first

Before making changes, read:

1.  [`README.md`](README.md) --- project purpose, subsystem overview,
    and current scope.
2.  [`doc/DESIGN.md`](doc/DESIGN.md) --- architecture, subsystem
    boundaries, FUSE behavior, and design direction.

Treat `doc/DESIGN.md` as the architectural reference. If implementation
and documentation differ, inspect the code and tests, determine whether
the difference is intentional, and report it. Do not silently assume
that a planned capability is already implemented.

## 2. Project purpose

`rust-hdmaster` is an extensible Rust key-generation and hierarchical
deterministic (HD) key-management project. It has four principal areas:

-   **Core (`src/core`)** --- key-generation domain concepts, seeds,
    derivation paths, keys, nodes, and errors. The broader design
    includes elliptic-curve, RSA, and other key families.
-   **Providers (`src/provider`)** --- plugin-style implementations for
    concrete algorithms and derivation schemes, selected through the
    provider registry.
-   **Serialization (`src/serialize`)** --- conversion of internal key
    material into external key formats.
-   **FUSE (`src/fuse`)** --- a managed filesystem that presents
    backing-directory content and virtual `key` and `pub` files for
    path-driven key generation.

Keep these responsibilities separate.

## 3. Architecture and dependency rules

Preserve these boundaries:

-   Core must not depend on FUSE, mountpoints, inode numbers, or
    filesystem callbacks.
-   Providers implement concrete cryptographic algorithms and derivation
    schemes. Do not scatter provider-specific branching throughout core
    or FUSE code.
-   The provider registry is the central provider-selection mechanism.
    Prefer extending the provider contract and registry over adding
    special cases at call sites.
-   Serialization is separate from derivation and provider selection. Do
    not treat arbitrary base64 output as a substitute for a real PEM,
    DER, OpenSSH, or OpenPGP encoding.
-   FUSE translates filesystem requests into generation requests. It
    must not implement cryptographic algorithms itself.
-   Path-to-generation-request interpretation should have one
    authoritative parser/resolver. Do not independently parse path
    components in multiple FUSE callbacks.
-   Binary entry points belong under `src/bin`.

Do not introduce a dependency from a lower-level subsystem to a
higher-level interface merely to avoid defining an appropriate
abstraction.

## 4. Cryptographic and provider design

-   Do not assume every key family supports HD derivation.
-   BIP-32 and SLIP-0010 support must be represented only for algorithm
    combinations that actually implement them.
-   RSA and other non-HD algorithms should use generation interfaces
    appropriate to their semantics; do not force them into BIP-32 or
    SLIP-0010 abstractions.
-   Validate algorithm, derivation-scheme, variant, and parameter
    combinations before generating key material.
-   Keep provider identity explicit and unambiguous.
-   Return typed errors for unsupported combinations and invalid
    requests.
-   Do not invent cryptographic algorithms or implement cryptographic
    primitives from scratch when a suitable, maintained Rust crate is
    available.

The current source tree includes BIP-32/secp256k1 and SLIP-0010/Ed25519
and P-256 provider modules. Verify their actual implementation before
relying on a capability.

## 5. Serialization rules

-   Keep private and public serialization paths distinct.
-   Use correct format-specific structures and established libraries.
-   Validate that a key type is supported by the requested output
    format.
-   Do not label raw bytes or base64 text as PEM, DER, OpenSSH, or
    OpenPGP unless the correct format encoding has been performed.
-   Avoid lossy conversions and avoid exposing secret material in error
    messages.

## 6. FUSE behavior and invariants

The FUSE implementation is under `src/fuse`; the executable entry points
are `src/bin/fuse.rs` and the `fuse` subcommand of `src/bin/hdmaster.rs`.

The FUSE protocol itself is handled by CryFS's `rustfs` crate
(`fuser` 0.17). HDMaster implements the object-based `Device` interface:

-   `src/fuse/backing/` --- `plain` (a directory) and `cryfs` (an
    encrypted vault) backings, plus the descriptor-relative
    `BackingStore`;
-   `src/fuse/overlay/` --- `HdMasterDevice<B>`, which decorates any
    `Device` with the virtual files and forwards everything else;
-   `src/fuse/cli.rs` --- `--backing`, `--source`, `--mountpoint`.

Inode numbering, `.`/`..` handling and directory offset consistency are
the backend's responsibility. The overlay's own invariant is that
`entries()` and `lookup_child()` agree about whether a name is virtual
or backed for every directory and policy decision.

CryFS integration details (pinned revision, local state directory,
integrity handling, limitations) are in [`doc/CRYFS.md`](doc/CRYFS.md).
Do not start a `cryfs` subprocess, create a second mount, or reimplement
encryption.

### Virtual files

-   `key` represents private-key output.
-   `pub` represents public-key output.
-   These entries are virtual and need not exist in the backing
    directory.
-   The exposure policy is evaluated for the containing directory.
-   `AlwaysExposePolicy` is the initial policy. Do not assume it is the
    final path-aware generation policy.
-   When virtual exposure is active, physical backing entries named
    `key` and `pub` must not collide with the virtual entries; preserve
    the established overlay behavior.
-   Keep `lookup`, `getattr`, `opendir`, `readdir`, `readdirplus`,
    `open`, and `read` consistent about whether a path is virtual or
    backed by the filesystem.

### Inodes and directory enumeration

-   A normalized path should map to a stable inode during the mount
    lifetime.
-   Do not allocate an inode for a backing path until its existence has
    been established.
-   `.` must refer to the current directory.
-   `..` must refer to the parent directory; at the root, it refers to
    the root itself.
-   Directory offsets must remain consistent across partial `readdir`
    and `readdirplus` calls.
-   Preserve correct file types, attributes, and sizes for virtual and
    backing entries.

### Current access mode

The backing is writable: ordinary backing files and directories can be
created, written, truncated, renamed, have their attributes changed, and
be removed. The virtual files `key` and `pub` are the exception. They are
generated output, not backing entries, so every mutation of those names
must be rejected with `EROFS`. Do not make the virtual files writable or
silently ignore writes to them. If write behavior for virtual files is
ever changed, design it explicitly and document it.

### Backing-store and self-mounting

The plain backing supports mounting the FUSE view over the same
directory used as the backing root (`--source DIR --mountpoint DIR`).
This requires a pinned reference to the original backing directory,
acquired before mounting, and descriptor-relative operations for
metadata lookup, file reads, and directory enumeration. `BackingStore`
does this and `tests/backing.rs` pins it; the CryFS backing rejects
self-mounting because CryFS resolves the vault by path per block access.

Important: merely storing an open `root_fd` is not sufficient. Every
relevant backing operation must use that descriptor (for example, via
`openat`-style operations) rather than resolving `root.join(path)`
through the mountpoint. Otherwise self-mounting can recurse into the
FUSE filesystem.

When implementing descriptor-relative access:

-   reject path traversal outside the backing root;
-   define and enforce symlink behavior;
-   avoid symlink races and unintended escapes;
-   keep the root descriptor alive for the entire mount lifetime;
-   test ordinary separate-mount behavior as well as self-mount
    behavior.

Do not weaken this to path-based resolution: the test in
`tests/backing.rs` fails if any operation goes back to resolving the root
path.

## 7. Security requirements

This project handles private keys and potentially seed material. Treat
all such data as secrets.

-   Never log seeds, mnemonics, passphrases, private-key bytes, or
    private-key text.
-   Do not include secret material in panic messages, debug output,
    errors, tracing spans, or test failure output.
-   Minimize secret copies and use zeroization where practical and
    compatible with the types involved.
-   Avoid persistent private-key caching unless explicitly designed and
    configured.
-   If caching is introduced, define cache identity, invalidation,
    lifetime, and secret-clearing behavior.
-   Apply restrictive permissions to exported private-key material.
-   Validate all user-controlled paths and request parameters.
-   Do not assume FUSE mount permissions alone provide a complete
    security boundary.
-   Do not enable broad access such as `allow_other` without an explicit
    permission model.
-   Review dependency and unsafe-code implications when changing
    cryptographic or filesystem code.

## 8. Rust implementation practices

-   Follow the existing Rust edition and style in `Cargo.toml` and
    nearby code.
-   Prefer clear, typed interfaces over loosely structured strings and
    untyped parameter collections.
-   Keep functions focused and avoid unnecessary abstractions.
-   Use `Result` and the project's existing error types; do not silently
    discard errors.
-   Avoid panics for invalid input or expected I/O failures.
-   Keep `unsafe` blocks small, justified, and documented with their
    safety requirements.
-   Do not add dependencies without explaining why they are needed and
    checking whether existing dependencies already provide the
    capability.
-   Preserve public API compatibility unless the task explicitly calls
    for a breaking change.
-   Update module exports when adding, removing, or renaming modules.
-   Do not add placeholder modules or unused infrastructure without a
    concrete need.

## 9. Change workflow

For each task:

1.  Read the relevant code and the applicable parts of `README.md` and
    `doc/DESIGN.md`.
2.  Identify the owning subsystem and preserve the dependency
    boundaries.
3.  Make the smallest coherent change that solves the requested problem.
4.  Avoid unrelated refactoring or formatting churn.
5.  Add or update tests for behavior changes, especially error cases and
    boundary conditions.
6.  Run formatting and relevant build/tests.
7.  Report exactly what changed, what commands were run, and any
    remaining limitations.

For incremental debugging, prefer one focused fix at a time. Do not
combine multiple speculative changes into one patch.

## 10. Validation commands

At minimum, use the checks relevant to the change:

``` bash
cargo fmt --check
cargo check
cargo build
cargo build --bin fuse
cargo test
```

Not every task requires every command. For FUSE changes, build the FUSE
binary and, where a usable FUSE environment is available, perform a
mount/read/listing smoke test. Do not claim a runtime test was performed
unless it was actually run.

For cryptographic changes, add known-answer or interoperability tests
where appropriate. Never print real private keys or seed material in
test logs.

## 11. Documentation maintenance

-   Update `README.md` when project purpose, user-facing capabilities,
    build instructions, or high-level status changes.
-   Update `doc/DESIGN.md` when architecture, subsystem boundaries,
    request flow, path semantics, provider contracts, serialization, or
    FUSE behavior changes.
-   Keep implementation status honest: distinguish implemented behavior
    from planned or proposed behavior.
-   Keep examples consistent with the actual CLI and API. Verify
    command-line flags and invocation syntax before documenting them.

## 12. Agent communication

When reporting work:

-   State the files changed and the behavior changed.
-   Mention tests/build commands and whether they passed.
-   Call out assumptions, unimplemented portions, and security-relevant
    tradeoffs.
-   Do not claim a feature is complete merely because its struct, field,
    or interface exists.
-   If requirements are ambiguous or a design decision affects
    cryptographic semantics or secret exposure, ask before choosing a
    behavior.
