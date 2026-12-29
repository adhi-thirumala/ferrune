//! The microphones, speakers and cameras a call can use.

use livekit::PlatformAudio;
use tracing::warn;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// Stable across hot-plugging; what selection commands take.
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Devices {
    pub microphones: Vec<Device>,
    pub speakers: Vec<Device>,
    /// A failure to list cameras doesn't prevent choosing audio devices.
    pub cameras: Result<Vec<Device>, String>,
}

pub(crate) async fn list(audio: Option<PlatformAudio>) -> Devices {
    let cameras = crate::camera::cameras()
        .await
        .map(|cameras| {
            cameras.into_iter().map(|info| Device { id: info.index().to_string(), name: info.human_name() }).collect()
        })
        .map_err(|err| {
            warn!("couldn't list cameras: {err}");
            err.text()
        });
    let Some(audio) = audio else { return Devices { microphones: Vec::new(), speakers: Vec::new(), cameras } };
    let (microphones, speakers) = tokio::task::spawn_blocking(move || {
        let microphones = audio
            .recording_devices()
            .map(|device| Device { id: device.id.as_str().to_owned(), name: device.name })
            .collect();
        let speakers = audio
            .playout_devices()
            .map(|device| Device { id: device.id.as_str().to_owned(), name: device.name })
            .collect();
        (microphones, speakers)
    })
    .await
    .unwrap_or_default();
    Devices { microphones, speakers, cameras }
}
