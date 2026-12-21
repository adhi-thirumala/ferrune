//! The account's sessions (devices), as Element's Sessions tab lists them: server-side
//! activity merged with this device's view of their cross-signing trust.

use std::sync::Arc;

use matrix_sdk::{
    Client,
    ruma::{DeviceId, OwnedDeviceId},
};

use crate::settings::{Uia, with_uia};

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: Arc<str>,
    pub name: Option<Arc<str>>,
    /// Milliseconds since the Unix epoch.
    pub last_seen_ts: Option<i64>,
    pub last_seen_ip: Option<Arc<str>>,
    /// Cross-signed by the account (or manually trusted here).
    pub verified: bool,
    /// This session.
    pub current: bool,
}

/// Every session of the account: this one first, then the most recently active.
pub(crate) async fn list(client: &Client) -> matrix_sdk::Result<Arc<[Device]>> {
    let own_user = client.user_id().ok_or(matrix_sdk::Error::AuthenticationRequired)?;
    let own_device = client.device_id();
    let response = client.devices().await?;
    let crypto = client.encryption().get_user_devices(own_user).await.ok();
    let mut devices: Vec<Device> = response
        .devices
        .into_iter()
        .map(|device| Device {
            verified: crypto.as_ref().and_then(|c| c.get(&device.device_id)).is_some_and(|d| d.is_verified()),
            current: own_device == Some(&*device.device_id),
            id: Arc::from(device.device_id.as_str()),
            name: device.display_name.map(Arc::from),
            last_seen_ts: device.last_seen_ts.map(|ts| i64::from(ts.0)),
            last_seen_ip: device.last_seen_ip.map(Arc::from),
        })
        .collect();
    devices.sort_by(|a, b| b.current.cmp(&a.current).then(b.last_seen_ts.cmp(&a.last_seen_ts)));
    Ok(devices.into())
}

pub(crate) async fn rename(client: &Client, device: &str, name: &str) -> Result<(), String> {
    client.rename_device(<&DeviceId>::from(device), name).await.map(drop).map_err(|err| err.to_string())
}

/// Signs the given sessions out, answering the server's interactive auth with the password.
pub(crate) async fn sign_out(client: &Client, devices: &[Arc<str>], password: Option<&str>) -> Result<(), Uia> {
    let ids: &[OwnedDeviceId] = &devices.iter().map(|id| OwnedDeviceId::from(&**id)).collect::<Vec<_>>();
    with_uia(client, password, |auth| async move { client.delete_devices(ids, auth).await.map(drop).map_err(Into::into) })
        .await
}
