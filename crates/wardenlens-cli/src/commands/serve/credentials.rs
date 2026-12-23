//! A camera's login read from the vault when a driver asks for it ([`VaultCredentials`]).

use std::path::PathBuf;

use wardenlens_core::camera::{CameraError, CameraId, Credential};
use wardenlens_core::config::Config;
use wardenlens_core::entry::EntryKind;
use wardenlens_secrets::KeyFile;
use wardenlens_vault::{Value, Vault};

use crate::commands::import::vault_path;
use crate::wiring::{BlockingLookup, OneAtATime};

/// Why a login could not be read. It names the step, never a value (SEC-6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum VaultReadError {
    /// The key file is missing or refused.
    #[error("the key file cannot be used")]
    Key,
    /// The vault cannot be opened with the key.
    #[error("the vault cannot be opened")]
    Vault,
    /// The credential entry cannot be used; a fixed word says why.
    #[error("the credential in the vault cannot be used: {0}")]
    Entry(&'static str),
}

/// The logins of the vault. One read at a time in this process, its handle closed before the next
/// one opens: closing one descriptor of a file drops every POSIX lock the process has on it,
/// those of another reader's `SQLite` connection included.
pub(crate) type VaultCredentials = OneAtATime<VaultFile>;

/// Reads `cam:<id>:credential` on every call, so a changed login is seen without a restart. The
/// key file and the vault are opened for the call only: the service keeps neither the key nor a
/// handle on the vault, and a `vault rekey` is followed.
pub(crate) struct VaultFile {
    key_file: PathBuf,
    vault: PathBuf,
}

impl VaultFile {
    pub(crate) fn new(config: &Config) -> Self {
        Self {
            key_file: config.key_file().to_path_buf(),
            vault: vault_path(config),
        }
    }
}

impl BlockingLookup for VaultFile {
    type Error = VaultReadError;

    /// Blocks while another process writes the vault, for the vault's busy timeout or longer.
    fn lookup(&self, camera: &CameraId) -> Result<Option<Credential>, VaultReadError> {
        let key = KeyFile::load(&self.key_file).map_err(|_| VaultReadError::Key)?;
        let vault = Vault::open(&self.vault, key).map_err(|_| VaultReadError::Vault)?;
        read_credential(&vault, camera).map_err(VaultReadError::Entry)
    }
}

/// The camera's login, `None` when the vault has none. The reason is a fixed word, never a value.
pub(super) fn read_credential(
    vault: &Vault,
    camera: &CameraId,
) -> Result<Option<Credential>, &'static str> {
    let id = camera
        .entry_id(EntryKind::Credential)
        .map_err(|_: CameraError| "bad entry id")?;
    match vault.get(&id) {
        Ok(None) => Ok(None),
        Ok(Some(entry)) => match entry.value {
            Value::Credential(c) => Ok(Some(Credential::new(c.username, c.password))),
            _ => Err("entry has the wrong shape"),
        },
        Err(_) => Err("entry unreadable"),
    }
}

#[cfg(test)]
mod tests;
