//! Where passwords are kept: the system's password store.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

pub trait Secrets: Send + Sync {
    /// The secret of `server` (`sftp://me@host`), if there is one.
    fn get(&self, server: &str) -> Option<String>;
    fn set(&self, server: &str, secret: &str) -> Result<(), String>;
}

/// Windows Credential Manager, macOS Keychain or the Secret Service.
pub struct SystemSecrets;

const SERVICE: &str = "Ferrite";

impl Secrets for SystemSecrets {
    fn get(&self, server: &str) -> Option<String> {
        match keyring::Entry::new(SERVICE, server).and_then(|e| e.get_password()) {
            Ok(secret) => Some(secret),
            Err(keyring::Error::NoEntry) => None,
            Err(err) => {
                log::warn!("could not read the password store: {err}");
                None
            }
        }
    }

    fn set(&self, server: &str, secret: &str) -> Result<(), String> {
        keyring::Entry::new(SERVICE, server)
            .and_then(|e| e.set_password(secret))
            .map_err(|e| e.to_string())
    }
}

/// Forgets everything at the end; for tests.
#[derive(Default)]
pub struct MemorySecrets(Mutex<HashMap<String, String>>);

impl Secrets for MemorySecrets {
    fn get(&self, server: &str) -> Option<String> {
        let map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        map.get(server).cloned()
    }

    fn set(&self, server: &str, secret: &str) -> Result<(), String> {
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        map.insert(server.to_owned(), secret.to_owned());
        Ok(())
    }
}
