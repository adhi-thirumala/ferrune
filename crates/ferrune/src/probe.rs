//! Lengths, sizes and first pictures of the videos and audio files the user sends, read with
//! the platform's decoders.

use std::path::Path;

use ferrune_core::{MediaFacts, MediaProbe};

pub struct PlatformProbe;

#[cfg(not(target_os = "linux"))]
impl MediaProbe for PlatformProbe {
    fn probe(&self, path: &Path, video: bool, bounds: (u32, u32)) -> Result<MediaFacts, String> {
        use ferrune_core::Picture;

        let info = rune::media::probe_media(path)?;
        let picture = video.then_some(info.natural_size).flatten().and_then(|(width, height)| {
            let (width, height) = fit(width, height, bounds);
            let frames = rune::media::Thumbnails::request(path).at(0.0).max_size(width.max(height)).start();
            frames.wait();
            let (width, height, rgba) = frames.frame(0)?.pixels().to_rgba()?;
            Some(Picture { width, height, rgb: rgba.as_chunks().0.iter().flat_map(|[r, g, b, _]| [*r, *g, *b]).collect() })
        });
        Ok(MediaFacts { duration: duration(info.duration), size: info.natural_size, picture })
    }
}

#[cfg(target_os = "linux")]
impl MediaProbe for PlatformProbe {
    fn probe(&self, path: &Path, video: bool, bounds: (u32, u32)) -> Result<MediaFacts, String> {
        // Pausing the decoder after its picture can deadlock within GStreamer (the sink's full
        // queue against its preroll lock), so it runs on threads that can be left behind.
        for _ in 0..2 {
            let (answer, facts) = std::sync::mpsc::sync_channel(1);
            let path = path.to_owned();
            std::thread::Builder::new()
                .name("ferrune-probe".into())
                .spawn(move || answer.send(open(&path, video, bounds)))
                .map_err(|err| err.to_string())?;
            match facts.recv_timeout(PATIENCE) {
                Ok(facts) => return facts,
                Err(err) => tracing::warn!("a media file's details didn't arrive: {err}"),
            }
        }
        Err("reading the file took too long".into())
    }
}

/// How long one attempt at reading a file may take. The first use of GStreamer also looks
/// through its plugins, which takes seconds.
#[cfg(target_os = "linux")]
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(15);

/// Rune's thumbnailer and prober have no GStreamer backend, but its player, which does, opens a
/// file and decodes a picture synchronously when pulled on a virtual clock, as headless runs do.
#[cfg(target_os = "linux")]
fn open(path: &Path, video: bool, bounds: (u32, u32)) -> Result<MediaFacts, String> {
    use rune::{Player, PlayerState, live::Wake, native_surface::Clock};

    let player = if video { Player::video_only(path) } else { Player::audio(path) };
    let surface = player.surface();
    let source = surface.video_source().ok_or("the player has no source")?;
    source.pull(surface, Clock::Virtual(0.0), &Wake::new(std::sync::Arc::new(|| {})), None);
    if let PlayerState::Failed(err) = player.state() {
        return Err(err);
    }
    let frame = surface.latest_video_frame();
    let picture = frame.as_ref().and_then(|frame| picture(frame.as_bytes()?, bounds));
    Ok(MediaFacts { duration: duration(player.duration()), size: player.natural_size(), picture })
}

fn duration(seconds: Option<f64>) -> Option<std::time::Duration> {
    seconds.filter(|s| *s > 0.0).and_then(|s| std::time::Duration::try_from_secs_f64(s).ok())
}

/// The largest size with the shape of `width` × `height` within `bounds`, never larger than it.
fn fit(width: u32, height: u32, bounds: (u32, u32)) -> (u32, u32) {
    let scale = (f64::from(bounds.0) / f64::from(width)).min(f64::from(bounds.1) / f64::from(height)).min(1.0);
    let scaled = |side: u32| ((f64::from(side) * scale).round() as u32).max(1);
    (scaled(width), scaled(height))
}

/// Scales a decoded frame down to `bounds` as sRGB: each pixel averages the part of the frame it
/// covers.
#[cfg(target_os = "linux")]
fn picture(frame: &rune::native_surface::ByteFrame, bounds: (u32, u32)) -> Option<ferrune_core::Picture> {
    use rune::native_surface::{Format, nv12_reference, p010_reference};

    let (width, height) = fit(frame.width, frame.height, bounds);
    let [first, second] = &frame.planes;
    // The average of channel `offset` over columns and rows of a plane with `step` channels of
    // `bytes` bytes each.
    let average = |plane: &[u8], stride: usize, step: usize, bytes: usize, offset: usize, xs: &std::ops::Range<usize>, ys: &std::ops::Range<usize>| {
        let mut sum = 0u64;
        for y in ys.clone() {
            for x in xs.clone() {
                let at = y * stride + (x * step + offset) * bytes;
                sum += match bytes {
                    1 => u64::from(plane[at]),
                    _ => u64::from(u16::from_le_bytes([plane[at], plane[at + 1]])),
                };
            }
        }
        sum / (xs.len() * ys.len()) as u64
    };
    let columns = frame.width as usize;
    let rows = frame.height as usize;
    let mut rgb = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height as usize {
        for x in 0..width as usize {
            let span = |at: usize, out: u32, total: usize| at * total / out as usize..(at + 1) * total / out as usize;
            let (xs, ys) = (span(x, width, columns), span(y, height, rows));
            let (cxs, cys) = (xs.start / 2..xs.end.div_ceil(2), ys.start / 2..ys.end.div_ceil(2));
            let chroma_stride = columns.div_ceil(2) * 2;
            match frame.format {
                Format::Nv12Video | Format::Nv12Full => {
                    let luma = average(first, columns, 1, 1, 0, &xs, &ys) as u8;
                    let [cb, cr] = [0, 1].map(|c| average(second, chroma_stride, 2, 1, c, &cxs, &cys) as u8);
                    rgb.extend(nv12_reference(luma, cb, cr, frame.format, frame.color).map(srgb));
                }
                Format::P010Video | Format::P010Full => {
                    let luma = average(first, columns * 2, 1, 2, 0, &xs, &ys) as u16;
                    let [cb, cr] = [0, 1].map(|c| average(second, chroma_stride * 2, 2, 2, c, &cxs, &cys) as u16);
                    rgb.extend(p010_reference(luma, cb, cr, frame.format, frame.color).map(srgb));
                }
                Format::Bgra | Format::Bgrx => rgb.extend([2, 1, 0].map(|c| average(first, columns * 4, 4, 1, c, &xs, &ys) as u8)),
                Format::Rgbx => rgb.extend([0, 1, 2].map(|c| average(first, columns * 4, 4, 1, c, &xs, &ys) as u8)),
                Format::Rgba16Float => return None,
            }
        }
    }
    Some(ferrune_core::Picture { width, height, rgb })
}

/// Linear light to an sRGB byte.
#[cfg(target_os = "linux")]
fn srgb(linear: f32) -> u8 {
    let v = linear.clamp(0.0, 1.0);
    let encoded = if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    (encoded * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_keep_their_shape_within_bounds() {
        assert_eq!(fit(1920, 1080, (800, 600)), (800, 450));
        assert_eq!(fit(1080, 1920, (800, 600)), (338, 600));
        assert_eq!(fit(320, 240, (800, 600)), (320, 240));
    }

    #[test]
    #[ignore = "needs GStreamer or the platform's decoder"]
    fn reads_a_video() {
        let clip = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/preview/clip.mp4");
        let facts = PlatformProbe.probe(&clip, true, (240, 240)).expect("reads the clip");
        assert_eq!(facts.size, Some((480, 270)));
        assert!(facts.duration.is_some_and(|d| (2.9..3.2).contains(&d.as_secs_f64())), "{:?}", facts.duration);
        // A white ball on black.
        let picture = facts.picture.expect("a picture");
        assert_eq!((picture.width, picture.height, picture.rgb.len()), (240, 135, 240 * 135 * 3));
        assert!(picture.rgb.iter().any(|v| *v > 240) && picture.rgb.iter().filter(|v| **v < 16).count() > picture.rgb.len() / 2);
        let sound = PlatformProbe.probe(&clip, false, (240, 240)).expect("reads its sound");
        assert!(sound.duration.is_some_and(|d| d.as_secs_f64() > 2.9) && sound.picture.is_none());
    }

    #[test]
    #[ignore = "needs GStreamer or the platform's decoder"]
    fn an_unreadable_file_is_an_error() {
        assert!(PlatformProbe.probe(Path::new(file!()), true, (240, 240)).is_err());
    }
}
