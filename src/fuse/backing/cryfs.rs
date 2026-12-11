//! CryFS encrypted-vault backing.
//!
//! The vault is opened in-process: HDMaster builds the same encrypted block
//! store stack the `cryfs` CLI builds, loads a `CryDevice` on top of it and
//! serves it through the HDMaster overlay. No CryFS subprocess and no second
//! mount is involved.
//!
//! Mounting has to happen inside [`setup_blockstore_stack`]'s callback because
//! the concrete encrypted block store type is only nameable there.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use cryfs_blobstore::{BlobId, BlobStoreOnBlocks};
use cryfs_blockstore::{
    AllowIntegrityViolations, IntegrityConfig, LLBlockStore, LockingBlockStore,
    MissingBlockIsIntegrityViolation, OnDiskBlockStore,
};
use cryfs_cli_utils::password_provider::InteractivePasswordProvider;
use cryfs_cli_utils::{setup_blockstore_stack, BlockstoreCallback};
use cryfs_config::config::{load_readonly, CommandLineFlags, Console, CryConfig};
use cryfs_config::localstate::LocalStateDir;
use cryfs_filesystem::filesystem::CryDevice;
use cryfs_rustfs::object_based_api::{RustfsBackend, RustfsFuserBackend};
use cryfs_rustfs::AtimeUpdateBehavior;
use cryfs_utils::async_drop::{AsyncDrop, AsyncDropGuard};
use cryfs_utils::progress::ConsoleProgressBarManager;
use tokio_util::sync::CancellationToken;

use crate::fuse::generator::Generator;
use crate::fuse::overlay::HdMasterDevice;
use crate::fuse::policy::VirtualFilePolicy;

/// Name of the CryFS configuration file inside a vault directory.
const CONFIG_FILE: &str = "cryfs.config";

/// Where a CryFS vault and its local state live.
#[derive(Debug, Clone)]
pub struct CryfsVault {
    pub vaultdir: PathBuf,
    pub local_state_dir: PathBuf,
}

/// Opens `vault` and serves it at `mountpoint` with the HDMaster overlay.
///
/// The vault configuration is loaded read-only; the block store itself stays
/// writable so ordinary backing mutations can be forwarded.
pub async fn mount<G, P>(
    vault: CryfsVault,
    mountpoint: &Path,
    runtime: tokio::runtime::Handle,
    generator: G,
    policy: P,
) -> Result<()>
where
    G: Generator + Send + Sync + 'static,
    P: VirtualFilePolicy + Send + Sync + 'static,
{
    let local_state_dir = LocalStateDir::new(vault.local_state_dir.clone());

    // Only the configuration file is loaded read-only; the block store below
    // is writable so the overlay can forward backing mutations.
    let loaded = load_readonly(
        vault.vaultdir.join(CONFIG_FILE),
        &InteractivePasswordProvider,
        &NonInteractiveConsole,
        &CommandLineFlags {
            missing_block_is_integrity_violation: None,
            expected_cipher: None,
            blocksize: None,
        },
        &local_state_dir,
        ConsoleProgressBarManager,
    )
    .map_err(|err| anyhow!("Failed to load CryFS configuration: {err}"))?;

    let config: CryConfig = loaded.config.config().clone();
    let client_id = loaded.my_client_id;

    let unmount = CancellationToken::new();
    let unmount_on_violation = unmount.clone();
    let integrity_violation = Arc::new(AtomicBool::new(false));
    let violation_flag = Arc::clone(&integrity_violation);

    let missing_block_is_integrity_violation = if config.missing_block_is_integrity_violation() {
        MissingBlockIsIntegrityViolation::IsAViolation
    } else {
        MissingBlockIsIntegrityViolation::IsNotAViolation
    };

    let result = setup_blockstore_stack(
        OnDiskBlockStore::new(vault.vaultdir.clone()),
        &config,
        client_id,
        &local_state_dir,
        IntegrityConfig {
            // Corrupted or attacker-modified blocks must never be served.
            allow_integrity_violations: AllowIntegrityViolations::DontAllowViolations,
            missing_block_is_integrity_violation,
            on_integrity_violation: Box::new(move |_| {
                violation_flag.store(true, Ordering::SeqCst);
                unmount_on_violation.cancel();
            }),
        },
        MountCallback {
            config: config.clone(),
            mountpoint: mountpoint.to_owned(),
            runtime,
            generator,
            policy,
            unmount,
        },
    )
    .await
    .map_err(|err| anyhow!("CryFS storage setup failed: {err}"))?;

    result?;

    if integrity_violation.load(Ordering::SeqCst) {
        return Err(anyhow!(
            "CryFS integrity violation detected, filesystem was unmounted"
        ));
    }

    Ok(())
}

struct MountCallback<G, P> {
    config: CryConfig,
    mountpoint: PathBuf,
    runtime: tokio::runtime::Handle,
    generator: G,
    policy: P,
    unmount: CancellationToken,
}

impl<G, P> BlockstoreCallback for MountCallback<G, P>
where
    G: Generator + Send + Sync + 'static,
    P: VirtualFilePolicy + Send + Sync + 'static,
{
    type Result = Result<()>;

    async fn callback<B: LLBlockStore + AsyncDrop + Send + Sync + 'static>(
        self,
        blockstore: AsyncDropGuard<LockingBlockStore<B>>,
    ) -> Self::Result {
        let blobstore = BlobStoreOnBlocks::new(blockstore, self.config.blocksize)
            .await
            .context("Failed to set up CryFS blob store")?;

        let root_blob_id = match BlobId::from_hex(&self.config.root_blob) {
            Ok(root_blob_id) => root_blob_id,
            Err(err) => {
                blobstore.async_drop().await?;
                return Err(err).context("Failed to parse the CryFS root blob id");
            }
        };

        let device =
            CryDevice::load_filesystem(blobstore, root_blob_id, AtimeUpdateBehavior::Noatime);

        let sanity_check = device
            .sanity_check()
            .await
            .context("CryFS sanity check failed");
        let ((), device) = device.async_drop_on_err(sanity_check).await?;

        let generator = self.generator;
        let policy = self.policy;
        // The device guard is moved into the mount closure. CryFS's own CLI
        // does the same; if the mount fails before the closure runs, the guard
        // is dropped without `async_drop` and panics. Failing loudly there is
        // preferable to leaking a vault lock.
        let fs = move |uid, gid| HdMasterDevice::new(device, generator, policy, uid, gid);

        RustfsFuserBackend::mount(
            fs,
            &self.mountpoint,
            self.runtime,
            Some(self.unmount),
            &crate::fuse::mount_config(&self.mountpoint),
            || {},
        )
        .await
        .context("Failed to mount the CryFS filesystem")
    }
}

/// Refuses every interactive CryFS security question.
///
/// HDMaster never answers "yes" to "continue despite a changed encryption key
/// / replaced filesystem / disabled single-client mode" on the user's behalf.
/// The user has to resolve such a state with the `cryfs` CLI first.
struct NonInteractiveConsole;

fn console_refusal() -> anyhow::Error {
    anyhow!(
        "HDMaster does not answer interactive CryFS security questions. \
         Run `cryfs` on this vault to resolve the reported issue first."
    )
}

impl Console for NonInteractiveConsole {
    fn ask_migrate_filesystem(
        &self,
        _current_filesystem_format_version: &cryfs_version::Version<&str>,
        _new_filesystem_format_version: &cryfs_version::Version<&str>,
        _cryfs_version: &cryfs_version::VersionInfo<&str>,
    ) -> Result<bool> {
        Err(console_refusal())
    }

    fn ask_allow_changed_encryption_key(&self) -> Result<bool> {
        Err(console_refusal())
    }

    fn ask_allow_replaced_filesystem(&self) -> Result<bool> {
        Err(console_refusal())
    }

    fn ask_disable_single_client_mode(&self) -> Result<bool> {
        Err(console_refusal())
    }

    fn ask_single_client_mode_for_new_filesystem(&self) -> Result<bool> {
        Err(console_refusal())
    }

    fn ask_scrypt_settings_for_new_filesystem(
        &self,
    ) -> Result<cryfs_crypto::kdf::scrypt::ScryptSettings> {
        Err(console_refusal())
    }

    fn ask_cipher_for_new_filesystem(&self) -> Result<String> {
        Err(console_refusal())
    }

    fn ask_blocksize_bytes_for_new_filesystem(&self) -> Result<byte_unit::Byte> {
        Err(console_refusal())
    }

    fn ask_create_vaultdir(&self, _path: &Path) -> Result<bool> {
        Err(console_refusal())
    }

    fn ask_create_mountdir(&self, _path: &Path) -> Result<bool> {
        Err(console_refusal())
    }
}
