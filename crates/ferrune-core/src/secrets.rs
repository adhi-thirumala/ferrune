//! Session secrets: access/refresh tokens and the store passphrase.
//!
//! The engine never writes them to disk itself. The host supplies a [`SecretStore`] backed by
//! the OS credential store (Keychain, Credential Manager, Secret Service); the engine calls it
//! on a blocking worker, never on an async worker or the UI thread.

use std::path::PathBuf;

use matrix_sdk::{
    AuthSession,
    authentication::{matrix::MatrixSession, oauth::OAuthSession},
};
use serde::{Deserialize, Serialize};
use url::Url;
use zeroize::Zeroizing;

/// Blocking access to one secret per account. Implementations may prompt the user.
pub trait SecretStore: Send + Sync + 'static {
    fn read(&self, account: &str) -> Result<Option<Zeroizing<Vec<u8>>>, String>;
    fn write(&self, account: &str, secret: &[u8]) -> Result<(), String>;
    fn delete(&self, account: &str) -> Result<(), String>;
}

/// Everything needed to resume a session, serialized as one keyring secret.
#[derive(Serialize, Deserialize)]
pub(crate) struct StoredSession {
    pub homeserver: Url,
    pub auth: StoredAuth,
    /// Encrypts the SQLite state, crypto and event-cache stores.
    pub passphrase: Zeroizing<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum StoredAuth {
    Matrix(MatrixSession),
    OAuth(Box<OAuthSession>),
}

impl StoredAuth {
    pub fn from_session(session: AuthSession) -> Option<Self> {
        match session {
            AuthSession::Matrix(s) => Some(Self::Matrix(s)),
            AuthSession::OAuth(s) => Some(Self::OAuth(s)),
            _ => None,
        }
    }

    pub fn into_session(self) -> AuthSession {
        match self {
            Self::Matrix(s) => AuthSession::Matrix(s),
            Self::OAuth(s) => AuthSession::OAuth(s),
        }
    }
}

/// The non-secret account index kept in the data folder: which account to restore and where
/// its stores live.
#[derive(Serialize, Deserialize, Clone)]
pub(crate) struct AccountIndex {
    pub user_id: String,
    pub store: String,
}

pub(crate) struct Paths {
    pub data: PathBuf,
    pub cache: PathBuf,
}

impl Paths {
    pub fn index(&self) -> PathBuf {
        self.data.join("account.json")
    }

    pub fn store(&self, name: &str) -> (PathBuf, PathBuf) {
        (self.data.join("stores").join(name), self.cache.join("stores").join(name))
    }
}

/// A random 32-byte value, hex-encoded: store passphrases and store folder names.
pub(crate) fn random_hex() -> String {
    let mut bytes = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *bytes).expect("the OS random source is available");
    let mut out = String::with_capacity(64);
    for b in bytes.iter() {
        out.push(char::from_digit(u32::from(b >> 4), 16).unwrap_or('0'));
        out.push(char::from_digit(u32::from(b & 0xf), 16).unwrap_or('0'));
    }
    out
}
