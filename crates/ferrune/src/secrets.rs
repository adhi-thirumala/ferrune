//! The engine's [`SecretStore`] over the OS credential store (Keychain, Windows Credential
//! Manager, Secret Service), through Rune's credentials bridge. Headless runs get Rune's
//! in-memory store automatically.

use ferrune_core::{SecretStore, Zeroizing};
use rune::credentials::Credentials;

pub struct OsSecrets {
    service: &'static str,
    store: Credentials,
}

impl OsSecrets {
    pub fn new(service: &'static str) -> Self {
        Self { service, store: Credentials::system() }
    }
}

impl SecretStore for OsSecrets {
    fn read(&self, account: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        self.store
            .read_account(self.service, account)
            .map(|found| found.map(|credential| Zeroizing::new(credential.secret().to_vec())))
            .map_err(|err| err.to_string())
    }

    fn write(&self, account: &str, secret: &[u8]) -> Result<(), String> {
        self.store.write_account(self.service, account, secret).map_err(|err| err.to_string())
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        self.store.delete_account(self.service, account).map(drop).map_err(|err| err.to_string())
    }
}
