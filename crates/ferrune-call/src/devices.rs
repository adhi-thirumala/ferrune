//! The microphones, speakers and cameras a call can use.

use livekit::PlatformAudio;
use tracing::warn;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// Stable across hot-plugging; what selection commands take.
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Devices {
    pub microphones: Vec<Device>,
    pub speakers: Vec<Device>,
    pub cameras: Vec<Device>,
}

/// Lists the devices; audio ones only when the platform audio module is up. Blocks on the
/// platform APIs.
pub(crate) fn list(audio: Option<&PlatformAudio>) -> Devices {
    let cameras = crate::camera::cameras().unwrap_or_else(|err| {
        warn!("couldn't list cameras: {err}");
        Vec::new()
    });
    let Some(audio) = audio else { return Devices { cameras, ..Devices::default() } };
    Devices {
        microphones: audio
            .recording_devices()
            .map(|device| Device { id: device.id.as_str().to_owned(), name: device.name })
            .collect(),
        speakers: audio
            .playout_devices()
            .map(|device| Device { id: device.id.as_str().to_owned(), name: device.name })
            .collect(),
        cameras,
    }
}
