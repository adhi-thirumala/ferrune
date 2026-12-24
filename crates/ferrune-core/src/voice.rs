//! Voice messages: encoding a recording as Ogg Opus with its waveform, and sending it.

use std::{sync::Arc, time::Duration};

use ferrune_l10n::{msg, tr};
use matrix_sdk::{
    attachment::{AttachmentInfo, BaseAudioInfo},
    ruma::{EventId, UInt},
};
use matrix_sdk_ui::timeline::{AttachmentConfig, AttachmentSource, Timeline};
use ogg::{PacketWriteEndInfo, PacketWriter};
use opus_rs::{Application, OpusEncoder};

use crate::{Event, engine::Ctx};

/// The sample rate recordings are encoded at, the only one [`crate::Command::EncodeVoice`] takes.
pub const VOICE_RATE: u32 = 48_000;
/// Element's voice message bitrate.
const BITRATE: i32 = 24_000;
/// 20 ms, the Opus frame length Element records with.
const FRAME: usize = VOICE_RATE as usize / 50;
/// The largest packet Opus produces for one frame (RFC 6716).
const MAX_PACKET: usize = 1276;
/// Packets per Ogg page: a second of audio, which bounds how far a seek has to scan.
const PAGE_PACKETS: usize = 50;
/// Waveform samples sent with a message; MSC3245 suggests 30 to 120.
const WAVEFORM: usize = 100;

/// An encoded recording, ready to play back and send. Cloning shares the audio.
#[derive(Clone)]
pub struct VoiceMessage {
    /// Mono Opus in an Ogg container.
    pub ogg: Arc<[u8]>,
    pub duration: Duration,
    /// Loudness over time, scaled so the loudest part is 1.
    pub waveform: Arc<[f32]>,
}

impl std::fmt::Debug for VoiceMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "VoiceMessage({:?}, {} bytes)", self.duration, self.ogg.len())
    }
}

/// What the UI asks for.
#[derive(Debug)]
pub enum VoiceRequest {
    Send { voice: VoiceMessage, reply_to: Option<Arc<str>> },
}

/// Runs a request against `timeline`, the open room's or its open thread's.
pub(crate) fn handle(ctx: Arc<Ctx>, timeline: Arc<Timeline>, request: VoiceRequest) {
    let VoiceRequest::Send { voice, reply_to } = request;
    ctx.tasks().spawn_in_order(async move {
        let info = BaseAudioInfo {
            duration: Some(voice.duration),
            size: UInt::new(voice.ogg.len() as u64),
            waveform: Some(voice.waveform.to_vec()),
        };
        let config = AttachmentConfig {
            info: Some(AttachmentInfo::Voice(info)),
            in_reply_to: reply_to.and_then(|id| EventId::parse(&*id).ok()),
            ..Default::default()
        };
        let source = AttachmentSource::Data { bytes: voice.ogg.to_vec(), filename: "Voice message.ogg".into() };
        let mime = "audio/ogg".parse().expect("a valid MIME type");
        // Through the send queue: the message shows at once and a failed upload can be retried,
        // since the recording exists nowhere else.
        if let Err(err) = timeline.send_attachment(source, mime, config).use_send_queue().await {
            ctx.error(msg!("Couldn't send the voice message"), err);
        }
    });
}

/// Encodes a recording off the async threads and reports it as [`Event::VoiceEncoded`].
pub(crate) fn encode(ctx: Arc<Ctx>, id: Arc<str>, wav: Vec<u8>) {
    ctx.tasks().spawn(async move {
        let voice = match tokio::task::spawn_blocking(move || encode_wav(&wav)).await {
            Ok(result) => result,
            Err(err) => Err(err.to_string()),
        };
        ctx.emit(Event::VoiceEncoded { id, voice });
    });
}

fn encode_wav(wav: &[u8]) -> Result<VoiceMessage, String> {
    let pcm = wav_samples(wav)?;
    let samples = pcm.len() / 2;
    if samples == 0 {
        return Err(tr!("nothing was recorded").into());
    }
    Ok(VoiceMessage {
        ogg: encode_opus(pcm)?.into(),
        duration: Duration::from_micros(samples as u64 * 1_000_000 / u64::from(VOICE_RATE)),
        waveform: waveform(pcm, WAVEFORM).into(),
    })
}

/// The samples of a WAV file holding what the recorder writes: 16-bit mono PCM at [`VOICE_RATE`].
fn wav_samples(wav: &[u8]) -> Result<&[u8], String> {
    let malformed = || tr!("the recording isn't a WAV file").to_owned();
    let mut rest = wav.strip_prefix(b"RIFF").and_then(|r| r.get(4..)).and_then(|r| r.strip_prefix(b"WAVE")).ok_or_else(malformed)?;
    let mut supported = false;
    while let Some((header, body)) = rest.split_at_checked(8) {
        let len = u32::from_le_bytes(header[4..].try_into().expect("four bytes")) as usize;
        // The last chunk may be cut short.
        let chunk = &body[..len.min(body.len())];
        match &header[..4] {
            b"fmt " => {
                let field = |at: usize| chunk.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
                let rate = field(4).zip(field(6)).map(|(low, high)| u32::from(low) | u32::from(high) << 16);
                supported = field(2) == Some(1) && rate == Some(VOICE_RATE) && field(14) == Some(16);
            }
            b"data" if supported => return Ok(&chunk[..chunk.len() & !1]),
            b"data" => return Err(tr!("the microphone recorded in an unexpected format").into()),
            _ => {}
        }
        // Chunks are padded to an even length.
        rest = body.get(len.saturating_add(len & 1)..).unwrap_or_default();
    }
    Err(malformed())
}

fn samples(pcm: &[u8]) -> impl Iterator<Item = i16> {
    pcm.as_chunks().0.iter().copied().map(i16::from_le_bytes)
}

/// Encodes 16-bit little-endian mono samples as Ogg Opus (RFC 7845).
fn encode_opus(pcm: &[u8]) -> Result<Vec<u8>, String> {
    let mut encoder = OpusEncoder::new(VOICE_RATE as i32, 1, Application::Voip)?;
    encoder.bitrate_bps = BITRATE;
    let pre_skip = encoder.lookahead();

    let mut serial = [0; 4];
    getrandom::fill(&mut serial).map_err(|err| err.to_string())?;
    let serial = u32::from_le_bytes(serial);
    let mut ogg = Vec::with_capacity(pcm.len() / 24);
    let mut pages = PacketWriter::new(&mut ogg);

    let mut head = Vec::with_capacity(19);
    head.extend_from_slice(b"OpusHead");
    head.extend_from_slice(&[1, 1]); // version, channels
    head.extend_from_slice(&(pre_skip as u16).to_le_bytes());
    head.extend_from_slice(&VOICE_RATE.to_le_bytes());
    head.extend_from_slice(&[0; 3]); // no gain, mono channel mapping
    let vendor = b"Ferrune";
    let mut tags = Vec::with_capacity(24);
    tags.extend_from_slice(b"OpusTags");
    tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    tags.extend_from_slice(vendor);
    tags.extend_from_slice(&0u32.to_le_bytes()); // no comments
    for header in [head, tags] {
        pages.write_packet(header, serial, PacketWriteEndInfo::EndPage, 0).map_err(|err| err.to_string())?;
    }

    // The decoder drops the encoder's delay from the start and, through the last page's
    // position, the padding from the end.
    let total = pcm.len() / 2 + pre_skip;
    let frames = total.div_ceil(FRAME);
    let mut input = samples(pcm).chain(std::iter::repeat(0));
    let mut frame = [0i16; FRAME];
    let mut packet = [0u8; MAX_PACKET];
    for n in 1..=frames {
        frame.fill_with(|| input.next().unwrap_or_default());
        let len = encoder.encode_i16(&frame, FRAME, &mut packet)?;
        let end = match n {
            n if n == frames => PacketWriteEndInfo::EndStream,
            n if n % PAGE_PACKETS == 0 => PacketWriteEndInfo::EndPage,
            _ => PacketWriteEndInfo::NormalPacket,
        };
        let position = (n * FRAME).min(total) as u64;
        pages.write_packet(packet[..len].to_vec(), serial, end, position).map_err(|err| err.to_string())?;
    }
    drop(pages);
    Ok(ogg)
}

/// The loudness (RMS) of up to `bins` equal stretches, scaled so the loudest is 1. Silence
/// stays 0.
fn waveform(pcm: &[u8], bins: usize) -> Vec<f32> {
    let count = pcm.len() / 2;
    let bins = bins.min(count);
    let mut levels: Vec<f32> = (0..bins)
        .map(|bin| {
            let (start, end) = (bin * count / bins, (bin + 1) * count / bins);
            let power: f64 = samples(&pcm[start * 2..end * 2]).map(|s| f64::from(s).powi(2)).sum();
            (power / (end - start) as f64).sqrt() as f32
        })
        .collect();
    let loudest = levels.iter().copied().fold(0.0, f32::max);
    if loudest > 0.0 {
        levels.iter_mut().for_each(|level| *level /= loudest);
    }
    levels
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A WAV file as recorders write it, with an unrelated chunk before the samples.
    fn wav(rate: u32, samples: impl IntoIterator<Item = i16>) -> Vec<u8> {
        let data: Vec<u8> = samples.into_iter().flat_map(i16::to_le_bytes).collect();
        let mut out = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
        out.extend(rate.to_le_bytes());
        out.extend((rate * 2).to_le_bytes());
        out.extend(b"\x02\0\x10\0LIST\x03\0\0\0abc\0data");
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
        out
    }

    fn tone(seconds: f32, amplitude: impl Fn(f32) -> f32) -> impl Iterator<Item = i16> {
        (0..(seconds * VOICE_RATE as f32) as usize).map(move |i| {
            let t = i as f32 / VOICE_RATE as f32;
            ((t * 440.0 * std::f32::consts::TAU).sin() * amplitude(t) * f32::from(i16::MAX)) as i16
        })
    }

    #[test]
    fn encoded_recording_decodes_to_the_same_length_and_sound() {
        // Not a whole number of Opus frames, and more than one Ogg page.
        let input: Vec<i16> = tone(2.345, |_| 0.5).collect();
        let voice = encode_wav(&wav(VOICE_RATE, input.iter().copied())).expect("encodes");
        assert_eq!(voice.duration, Duration::from_millis(2345));

        let decoded = rune_audio::decode_trimmed(&voice.ogg).expect("a valid Ogg Opus file").audio;
        let output = decoded.samples();
        assert_eq!(output.len(), input.len(), "encoder delay and padding are trimmed");
        // Aligned with the input: the error of a shifted 440 Hz tone would exceed the signal.
        let (mut signal, mut error) = (0.0, 0.0);
        for (a, b) in input.iter().zip(output) {
            let a = f32::from(*a) / 32768.0;
            signal += a * a;
            error += (a - b) * (a - b);
        }
        assert!(error < signal * 0.05, "signal {signal}, error {error}");
    }

    #[test]
    fn a_recording_shorter_than_a_frame_encodes() {
        let voice = encode_wav(&wav(VOICE_RATE, [1000; 10])).expect("encodes");
        assert_eq!(rune_audio::decode_trimmed(&voice.ogg).expect("valid").audio.samples().len(), 10);
        assert_eq!(voice.waveform.len(), 10);
    }

    #[test]
    fn waveform_follows_loudness() {
        // Silence, then quiet, then loud.
        let pcm: Vec<u8> = tone(3.0, |t| if t < 1.0 { 0.0 } else if t < 2.0 { 0.2 } else { 0.8 }).flat_map(i16::to_le_bytes).collect();
        let levels = waveform(&pcm, 30);
        assert_eq!(levels.len(), 30);
        assert!(levels[..10].iter().all(|l| *l == 0.0));
        assert!(levels[10..20].iter().all(|l| (l - 0.25).abs() < 0.02), "{levels:?}");
        assert!(levels[20..].iter().all(|l| *l > 0.98 && *l <= 1.0), "{levels:?}");
    }

    #[test]
    fn silence_has_a_flat_waveform() {
        assert_eq!(waveform(&[0; 400], 100), vec![0.0; 100]);
    }

    #[test]
    fn unusable_recordings_are_errors() {
        assert!(encode_wav(b"not audio").is_err());
        assert!(encode_wav(&wav(VOICE_RATE, [])).is_err());
        assert!(encode_wav(&wav(44_100, [0; 100])).is_err());
        assert!(encode_wav(&wav(VOICE_RATE, [0; 100])[..30]).is_err());
    }
}
