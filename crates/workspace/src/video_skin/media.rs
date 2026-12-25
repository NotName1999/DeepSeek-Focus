use anyhow::{Context as _, Result, bail, ensure};
use async_channel::Sender;
use futures_lite::AsyncReadExt;
use gpui::{DefaultImageDecoder, ImageDecodeLimits, ImageDecoder, ImageFrame, RenderImage};
use rodio::{DeviceSinkBuilder, MixerDeviceSink, Player, buffer::SamplesBuffer, nz};
use serde::Deserialize;
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use util::command::{Stdio, new_command};

fn media_tool(name: &str) -> PathBuf {
    #[cfg(windows)]
    if let Ok(executable) = std::env::current_exe()
        && let Some(directory) = executable.parent()
    {
        let bundled = directory.join("tools").join(format!("{name}.exe"));
        if bundled.is_file() {
            return bundled;
        }
    }
    #[cfg(all(windows, debug_assertions))]
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let installed = PathBuf::from(local)
            .join("Programs")
            .join("DeepSeek Focus")
            .join("tools")
            .join(format!("{name}.exe"));
        if installed.is_file() {
            return installed;
        }
    }
    PathBuf::from(name)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Slot {
    Boot,
    Reveal,
    Background,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Playback {
    Still,
    Loop(f64),
    Intro,
}

impl Playback {
    fn speed(self, duration: Option<Duration>) -> f64 {
        match self {
            Self::Intro => {
                duration
                    .unwrap_or(Duration::from_secs(8))
                    .as_secs_f64()
                    .clamp(3., 120.)
                    / 3.
            }
            Self::Loop(speed) if speed.is_finite() => speed.clamp(0.25, 4.),
            _ => 1.,
        }
    }
}

impl Slot {
    pub fn accepts(self, path: &Path) -> bool {
        is_video(path)
            || (self == Self::Background
                && matches!(
                    extension(path).as_str(),
                    "png" | "jpg" | "jpeg" | "webp" | "gif"
                ))
    }

    fn bundled(self) -> Result<tempfile::TempPath> {
        let bytes: &[u8] = match self {
            Self::Boot => include_bytes!("../../../../assets/video_skin/boot.mp4"),
            Self::Reveal | Self::Background => {
                include_bytes!("../../../../assets/video_skin/deepseek.mp4")
            }
        };
        // The demuxer needs a seekable file even when the assets are embedded.
        let mut file = tempfile::Builder::new().suffix(".mp4").tempfile()?;
        file.write_all(bytes)?;
        Ok(file.into_temp_path())
    }
}

pub(super) fn is_video(path: &Path) -> bool {
    matches!(
        extension(path).as_str(),
        "mp4" | "webm" | "ogv" | "mov" | "mkv"
    )
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

pub(super) struct Sound {
    pub player: Player,
    _device: MixerDeviceSink,
}

pub(super) struct Frame {
    pub image: Arc<RenderImage>,
    pub interval: Duration,
    pub duration: Option<Duration>,
    pub sound: Option<Result<Sound>>,
}

#[derive(Deserialize)]
struct Probe {
    streams: Vec<Stream>,
    format: Format,
}

#[derive(Deserialize)]
struct Stream {
    codec_type: String,
    width: Option<u32>,
    height: Option<u32>,
    avg_frame_rate: Option<String>,
}

#[derive(Deserialize)]
struct Format {
    duration: Option<String>,
}

fn dimensions(width: u32, height: u32) -> Result<(u32, u32)> {
    ensure!(
        width > 0 && height > 0 && width <= 16384 && height <= 16384,
        "Invalid frame size"
    );
    let scale = (1600.0 / width as f64).min(1000.0 / height as f64).min(1.0);
    Ok((
        ((width as f64 * scale).round() as u32).max(1),
        ((height as f64 * scale).round() as u32).max(1),
    ))
}

fn frame_rate(value: Option<&str>) -> f64 {
    let rate = value
        .and_then(|rate| rate.split_once('/'))
        .and_then(|(num, denominator)| {
            Some(num.parse::<f64>().ok()? / denominator.parse::<f64>().ok()?)
        });
    rate.filter(|rate| rate.is_finite() && *rate > 0.)
        .unwrap_or(30.)
        .clamp(1., 30.)
}

async fn probe(path: &Path) -> Result<Probe> {
    let output = new_command(media_tool("ffprobe"))
        .kill_on_drop(true)
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-show_entries",
            "stream=codec_type,width,height,avg_frame_rate:format=duration",
            "-of",
            "json",
            "-i",
        ])
        .arg(path)
        .output()
        .await
        .context("Cannot start ffprobe. Install FFmpeg and ffprobe on PATH")?;
    ensure!(
        output.status.success(),
        "Cannot read {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

async fn audio(path: &Path, speed: f64) -> Result<Sound> {
    let tempo = speed.sqrt();
    let output = new_command(media_tool("ffmpeg"))
        .kill_on_drop(true)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-i",
        ])
        .arg(path)
        .args(["-af", &format!("atempo={tempo},atempo={tempo}")])
        .args([
            "-vn", "-t", "120", "-ac", "2", "-ar", "44100", "-f", "f32le", "pipe:1",
        ])
        .output()
        .await?;
    ensure!(output.status.success(), "Cannot decode intro audio");
    let samples = output
        .stdout
        .chunks_exact(4)
        .map(|bytes| bytes.try_into().map(f32::from_le_bytes))
        .collect::<Result<Vec<_>, _>>()?;
    let mut device = DeviceSinkBuilder::open_default_sink()?;
    device.log_on_drop(false);
    let player = Player::connect_new(device.mixer());
    player.pause();
    player.append(SamplesBuffer::new(nz!(2), nz!(44100), samples));
    Ok(Sound {
        player,
        _device: device,
    })
}

async fn send_image(bytes: &[u8], frames: &Sender<Frame>) -> Result<()> {
    let limits = ImageDecodeLimits {
        max_image_bytes: 192 * 1024 * 1024,
        max_frame_bytes: 64 * 1024 * 1024,
    };
    let image = DefaultImageDecoder
        .decode(bytes, None, limits)?
        .context("Unsupported image")?;
    frames
        .send(Frame {
            image: Arc::new(image),
            interval: Duration::ZERO,
            duration: None,
            sound: None,
        })
        .await
        .map_err(|_| anyhow::anyhow!("Image view closed"))
}

pub(super) async fn decode(
    slot: Slot,
    custom: Option<PathBuf>,
    playback: Playback,
    frames: Sender<Frame>,
) -> Result<()> {
    const POSTER: &[u8] = include_bytes!("../../../../assets/video_skin/deepseek.jpg");
    if slot == Slot::Background && playback == Playback::Still && custom.is_none() {
        return send_image(POSTER, &frames).await;
    }
    let result = decode_file(slot, custom, playback, frames.clone()).await;
    if result.is_err() && slot == Slot::Background && !frames.is_closed() {
        send_image(POSTER, &frames).await?;
    }
    result
}

async fn decode_file(
    slot: Slot,
    custom: Option<PathBuf>,
    playback: Playback,
    frames: Sender<Frame>,
) -> Result<()> {
    let bundled;
    let path = if let Some(path) = custom.as_deref() {
        ensure!(
            path.is_absolute() && path.is_file() && slot.accepts(path),
            "Unavailable media: {}",
            path.display()
        );
        path
    } else {
        bundled = slot.bundled()?;
        bundled.as_ref()
    };
    if !is_video(path) {
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(64 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= 64 * 1024 * 1024,
            "Choose a background smaller than 64 MiB"
        );
        return send_image(&bytes, &frames).await;
    }
    let info = probe(path).await?;
    let video = info
        .streams
        .iter()
        .find(|stream| stream.codec_type == "video")
        .context("No video or image stream")?;
    let (width, height) = dimensions(
        video.width.context("Missing width")?,
        video.height.context("Missing height")?,
    )?;
    let duration = info
        .format
        .duration
        .as_deref()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.)
        .map(|seconds| Duration::from_secs_f64(seconds.min(120.)));
    let still = playback == Playback::Still;
    let speed = playback.speed(duration);
    let duration = duration.map(|duration| duration.div_f64(speed));
    let mut sound = if slot == Slot::Boot
        && info
            .streams
            .iter()
            .any(|stream| stream.codec_type == "audio")
    {
        Some(audio(path, speed).await)
    } else {
        None
    };
    let rate = frame_rate(video.avg_frame_rate.as_deref()).min(30. / speed);
    let interval = Duration::from_secs_f64(1. / (rate * speed));
    let mut decoder = new_command(media_tool("ffmpeg"));
    decoder.kill_on_drop(true).args([
        "-nostdin",
        "-v",
        "error",
        "-threads",
        "2",
        "-protocol_whitelist",
        "file",
    ]);
    if slot == Slot::Background && !still {
        decoder.args(["-stream_loop", "-1"]);
    }
    decoder
        .args(["-i"])
        .arg(path)
        .args(["-an", "-sn", "-dn", "-filter_threads", "2"]);
    let mut filter = format!("scale={width}:{height}:flags=bilinear");
    if still {
        decoder.args(["-frames:v", "1"]);
    } else {
        filter.push_str(&format!(",fps={rate}:eof_action=pass"));
    }
    decoder.args([
        "-vf", &filter, "-threads", "1", "-pix_fmt", "bgra", "-f", "rawvideo", "pipe:1",
    ]);
    let mut child = decoder
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("Cannot start ffmpeg. Install FFmpeg on PATH")?;
    let mut stdout = child.stdout.take().context("Cannot read video frames")?;
    let mut started = false;
    loop {
        let mut pixels = vec![0; width as usize * height as usize * 4];
        match stdout.read_exact(&mut pixels).await {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
                if !child.status().await?.success()
                    || !started
                    || (slot == Slot::Background && !still)
                {
                    bail!("Playback failed for {}", path.display());
                }
                break;
            }
            Err(error) => return Err(error.into()),
        }
        let frame = ImageFrame::from_bgra(width, height, pixels, interval)?;
        let image = Arc::new(RenderImage::from_frames([frame]));
        if frames
            .send(Frame {
                image,
                interval,
                duration,
                sound: sound.take(),
            })
            .await
            .is_err()
            || still
        {
            break;
        }
        started = true;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_decoder_output() -> Result<()> {
        assert_eq!(dimensions(3840, 2160)?, (1600, 900));
        assert_eq!(dimensions(900, 1800)?, (500, 1000));
        assert!(dimensions(0, 720).is_err());
        assert_eq!(frame_rate(Some("0/0")), 30.);
        assert_eq!(frame_rate(Some("24/1")), 24.);
        assert_eq!(frame_rate(Some("120/1")), 30.);
        Ok(())
    }

    #[test]
    fn validates_media_slots() {
        assert!(Slot::Background.accepts(Path::new("night.JPEG")));
        assert!(Slot::Boot.accepts(Path::new("intro.webm")));
        assert!(!Slot::Boot.accepts(Path::new("night.png")));
        assert!(!Slot::Background.accepts(Path::new("playlist.m3u8")));
    }

    #[test]
    fn image_backgrounds_preserve_frames_and_reject_invalid_data() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("sky.gif");
        let header = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff";
        let frame = b"!\xf9\x04\0\x0a\0\0\0,\0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0";
        let load = || -> Result<Frame> {
            let (sender, receiver) = async_channel::bounded(2);
            futures_lite::future::block_on(decode(
                Slot::Background,
                Some(path.clone()),
                Playback::Loop(1.),
                sender,
            ))?;
            Ok(receiver.try_recv()?)
        };
        for count in [1, 2] {
            let mut bytes = header.to_vec();
            bytes.extend(frame.repeat(count));
            bytes.push(b';');
            std::fs::write(&path, bytes)?;
            let image = load()?.image;
            assert_eq!(image.frame_count(), count);
            assert_eq!(image.frame_duration(0), Duration::from_millis(100));
        }
        std::fs::write(&path, b"not an image")?;
        assert!(load().is_err());
        std::fs::remove_file(&path)?;
        assert!(load().is_err());
        Ok(())
    }

    #[test]
    fn bundled_still_works_without_video_tools() -> Result<()> {
        let (sender, receiver) = async_channel::bounded(1);
        futures_lite::future::block_on(decode(Slot::Background, None, Playback::Still, sender))?;
        let frame = receiver.try_recv()?;
        assert_eq!(frame.image.frame_count(), 1);
        assert_eq!(frame.interval, Duration::ZERO);
        assert!(frame.sound.is_none());
        Ok(())
    }

    #[test]
    fn test_focus_intro_timing_does_not_change_background_speed() {
        for milliseconds in [8064, 8014, 15000] {
            let duration = Duration::from_millis(milliseconds);
            let speed = Playback::Intro.speed(Some(duration));
            assert_eq!(duration.div_f64(speed), Duration::from_secs(3));
            assert_eq!(Playback::Loop(2.).speed(Some(duration)), 2.);
        }
        assert_eq!(Playback::Intro.speed(Some(Duration::from_secs(1))), 1.);
    }
}
