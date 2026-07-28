//! In-app video playback, by driving the `ffmpeg` CLI.
//!
//! egui cannot decode video, and this machine ships libavcodec 62 — far ahead of what the
//! `ffmpeg-next` bindings support — so linking against libav is not an option. Driving the
//! command-line tool instead has no build-time dependency at all: `ffprobe` reports the
//! stream's shape, then two `ffmpeg` processes stream raw frames and raw PCM into pipes.
//!
//! Video frames carry no timestamps in `rawvideo`, so presentation time is derived from
//! the frame index and the stream's frame rate, measured against a wall clock started at
//! playback. Audio runs as an independent rodio stream fed from the same source position.

use anyhow::{bail, Context, Result};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Longest edge the decoder scales to. Full-resolution phone video is far more pixels
/// than the stage needs and the copy cost shows up as dropped frames.
const MAX_EDGE: u32 = 1280;

/// Frames buffered ahead of the UI. Deep enough to absorb decode jitter, shallow enough
/// that seeking stays responsive and memory stays bounded.
const PREFETCH: usize = 4;

const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: u16 = 2;

#[derive(Debug, Clone, Copy)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration: f64,
    pub has_audio: bool,
}

/// Locate `ffmpeg`/`ffprobe`, preferring a copy shipped next to the executable.
///
/// Release archives bundle static builds so video works on a machine with nothing
/// installed; falling back to the bare name lets a system install take over when the
/// sidecar is absent.
fn tool(name: &str) -> std::ffi::OsString {
    let exe_name = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf))
    {
        let sidecar = dir.join(&exe_name);
        if sidecar.is_file() {
            return sidecar.into_os_string();
        }
    }
    exe_name.into()
}

/// True when a decoder is reachable at all, so the UI can say so plainly.
pub fn available() -> bool {
    Command::new(tool("ffprobe"))
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

/// Ask ffprobe for the shape of a file.
pub fn probe(path: &Path) -> Result<VideoInfo> {
    let out = Command::new(tool("ffprobe"))
        .args(["-v", "quiet", "-print_format", "json", "-show_streams", "-show_format"])
        .arg(path)
        .output()
        .context("running ffprobe (is ffmpeg installed?)")?;
    if !out.status.success() {
        bail!("ffprobe failed for {}", path.display());
    }
    let v: serde_json::Value =
        serde_json::from_slice(&out.stdout).context("parsing ffprobe json")?;
    let streams = v["streams"].as_array().cloned().unwrap_or_default();

    let video = streams
        .iter()
        .find(|s| s["codec_type"] == "video")
        .with_context(|| format!("no video stream in {}", path.display()))?;
    let has_audio = streams.iter().any(|s| s["codec_type"] == "audio");

    let width = video["width"].as_u64().unwrap_or(0) as u32;
    let height = video["height"].as_u64().unwrap_or(0) as u32;
    if width == 0 || height == 0 {
        bail!("ffprobe reported no dimensions for {}", path.display());
    }

    // `avg_frame_rate` is a rational string such as "30000/1001".
    let fps = video["avg_frame_rate"]
        .as_str()
        .or_else(|| video["r_frame_rate"].as_str())
        .and_then(parse_rational)
        .filter(|f| *f > 0.1 && *f < 1000.0)
        .unwrap_or(30.0);

    let duration = video["duration"]
        .as_str()
        .or_else(|| v["format"]["duration"].as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);

    Ok(VideoInfo { width, height, fps, duration, has_audio })
}

fn parse_rational(s: &str) -> Option<f64> {
    let (a, b) = s.split_once('/')?;
    let (a, b) = (a.parse::<f64>().ok()?, b.parse::<f64>().ok()?);
    (b != 0.0).then(|| a / b)
}

/// Decoded frame: tightly packed RGBA at `size`.
pub struct Frame {
    pub index: u64,
    pub rgba: Vec<u8>,
    pub size: [usize; 2],
}

/// A running decode of one file, from one start offset.
struct Decode {
    rx: Receiver<Frame>,
    video: Child,
    audio: Option<Child>,
    stop: Arc<AtomicBool>,
    /// Sink kept alive for the lifetime of the decode; dropping it stops audio.
    _audio_sink: Option<rodio::Sink>,
}

impl Drop for Decode {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Killing the child closes the pipe, which unblocks the reader thread's `read`.
        let _ = self.video.kill();
        if let Some(a) = &mut self.audio {
            let _ = a.kill();
        }
    }
}

pub struct Player {
    pub path: PathBuf,
    pub info: VideoInfo,
    /// Decoder output size after scaling.
    pub size: [usize; 2],
    pub playing: bool,
    /// Where playback resumes from, in seconds.
    position: f64,
    /// Wall clock reference for the current run, and the source offset it started at.
    started: Option<Instant>,
    start_offset: f64,
    decode: Option<Decode>,
    /// Most recent frame handed to the UI, kept so a paused player still has something
    /// to draw.
    pub current: Option<Frame>,
    /// Never read, but must not be dropped: the output stream owns the device, and
    /// dropping it silences every sink playing through it.
    _audio_out: Option<rodio::OutputStream>,
    audio_handle: Option<rodio::OutputStreamHandle>,
    pub muted: bool,
}

impl Player {
    pub fn open(path: &Path) -> Result<Self> {
        let info = probe(path)?;
        let scale = (MAX_EDGE as f64 / info.width.max(info.height) as f64).min(1.0);
        // ffmpeg's scaler requires even dimensions for most pixel formats.
        let w = (((info.width as f64 * scale) as u32) & !1).max(2);
        let h = (((info.height as f64 * scale) as u32) & !1).max(2);

        // A machine with no working audio device must not stop video from playing.
        let (audio_out, audio_handle) = match rodio::OutputStream::try_default() {
            Ok((s, h)) => (Some(s), Some(h)),
            Err(_) => (None, None),
        };

        let mut p = Player {
            path: path.to_path_buf(),
            info,
            size: [w as usize, h as usize],
            playing: true,
            position: 0.0,
            started: None,
            start_offset: 0.0,
            decode: None,
            current: None,
            _audio_out: audio_out,
            audio_handle,
            muted: false,
        };
        p.spawn(0.0)?;
        Ok(p)
    }

    /// Start decoding from `offset` seconds, replacing any decode in flight.
    fn spawn(&mut self, offset: f64) -> Result<()> {
        // Dropping first kills the previous processes, so two decodes never race.
        self.decode = None;

        let [w, h] = self.size;
        let mut video = Command::new(tool("ffmpeg"))
            .args(["-v", "quiet", "-ss", &format!("{offset:.3}"), "-i"])
            .arg(&self.path)
            .args([
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "-vf",
                &format!("scale={w}:{h}"),
                "-an",
                "-",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("spawning ffmpeg (is it installed?)")?;
        let stdout = video.stdout.take().context("ffmpeg produced no stdout")?;

        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = sync_channel(PREFETCH);
        std::thread::spawn({
            let stop = stop.clone();
            move || read_frames(stdout, w, h, tx, stop)
        });

        // Audio is a second process so the two streams can be dropped independently, and
        // so a file without audio simply yields nothing here.
        let mut audio = None;
        let mut sink = None;
        if self.info.has_audio && !self.muted {
            if let Some(handle) = &self.audio_handle {
                let mut child = Command::new(tool("ffmpeg"))
                    .args(["-v", "quiet", "-ss", &format!("{offset:.3}"), "-i"])
                    .arg(&self.path)
                    .args([
                        "-f",
                        "s16le",
                        "-acodec",
                        "pcm_s16le",
                        "-ar",
                        &SAMPLE_RATE.to_string(),
                        "-ac",
                        &CHANNELS.to_string(),
                        "-vn",
                        "-",
                    ])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                    .context("spawning ffmpeg for audio")?;
                if let Some(out) = child.stdout.take() {
                    if let Ok(s) = rodio::Sink::try_new(handle) {
                        s.append(PcmStream::new(out));
                        sink = Some(s);
                    }
                }
                audio = Some(child);
            }
        }

        self.decode = Some(Decode { rx, video, audio, stop, _audio_sink: sink });
        self.start_offset = offset;
        self.started = self.playing.then(Instant::now);
        Ok(())
    }

    /// Seconds into the file that should currently be on screen.
    pub fn position(&self) -> f64 {
        match self.started {
            Some(t) => {
                (self.start_offset + t.elapsed().as_secs_f64()).min(self.info.duration.max(0.0))
            }
            None => self.position,
        }
    }

    pub fn toggle_play(&mut self) {
        if self.playing {
            self.position = self.position();
            self.playing = false;
            self.started = None;
            // Killing the decode is what silences audio; it restarts on resume.
            self.decode = None;
        } else {
            self.playing = true;
            let at = self.position;
            let _ = self.spawn(at);
        }
    }

    pub fn seek(&mut self, to: f64) {
        let to = to.clamp(0.0, self.info.duration.max(0.0));
        self.position = to;
        self.current = None;
        if self.playing {
            let _ = self.spawn(to);
        } else {
            self.decode = None;
            // Decode a single frame so a paused seek still updates the picture.
            if self.spawn(to).is_ok() {
                self.started = None;
                self.pump();
            }
        }
    }

    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        if self.playing {
            let at = self.position();
            let _ = self.spawn(at);
        }
    }

    /// Take whatever frames are due, keeping the newest. Returns true if the picture
    /// changed and the texture needs re-uploading.
    pub fn pump(&mut self) -> bool {
        let Some(decode) = &self.decode else { return false };

        let due = if self.started.is_some() {
            // Frame index that should be showing now, relative to this decode's start.
            ((self.position() - self.start_offset) * self.info.fps).floor().max(0.0) as u64
        } else {
            // Paused: accept the first frame so there is something to display.
            u64::MAX
        };

        let mut changed = false;
        loop {
            let keep = match self.current.as_ref() {
                Some(f) if self.started.is_some() && f.index >= due => break,
                _ => true,
            };
            match decode.rx.try_recv() {
                Ok(frame) => {
                    if keep {
                        self.current = Some(frame);
                        changed = true;
                    }
                    if self.started.is_none() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }

        // Reaching the end pauses on the final frame rather than looping.
        if self.playing && self.info.duration > 0.0 && self.position() >= self.info.duration - 0.05
        {
            self.playing = false;
            self.position = self.info.duration;
            self.started = None;
            self.decode = None;
        }
        changed
    }
}

/// Read fixed-size RGBA frames off ffmpeg's stdout until the pipe closes.
fn read_frames(
    mut out: ChildStdout,
    w: usize,
    h: usize,
    tx: SyncSender<Frame>,
    stop: Arc<AtomicBool>,
) {
    let bytes = w * h * 4;
    let mut index = 0u64;
    let mut buf = vec![0u8; bytes];
    while !stop.load(Ordering::Relaxed) {
        if out.read_exact(&mut buf).is_err() {
            break; // End of stream, or the process was killed.
        }
        let frame = Frame { index, rgba: buf.clone(), size: [w, h] };
        index += 1;
        // A full channel means the UI is behind; block rather than buffer without bound,
        // but stay responsive to the stop flag.
        let mut pending = frame;
        loop {
            match tx.try_send(pending) {
                Ok(()) => break,
                Err(TrySendError::Full(f)) => {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    pending = f;
                    std::thread::sleep(Duration::from_millis(4));
                }
                Err(TrySendError::Disconnected(_)) => return,
            }
        }
    }
}

/// Adapts ffmpeg's raw little-endian PCM pipe to a rodio source.
struct PcmStream {
    out: std::io::BufReader<ChildStdout>,
    done: bool,
}

impl PcmStream {
    fn new(out: ChildStdout) -> Self {
        PcmStream { out: std::io::BufReader::with_capacity(64 * 1024, out), done: false }
    }
}

impl Iterator for PcmStream {
    type Item = i16;
    fn next(&mut self) -> Option<i16> {
        if self.done {
            return None;
        }
        let mut b = [0u8; 2];
        match self.out.read_exact(&mut b) {
            Ok(()) => Some(i16::from_le_bytes(b)),
            Err(_) => {
                self.done = true;
                None
            }
        }
    }
}

impl rodio::Source for PcmStream {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> u16 {
        CHANNELS
    }
    fn sample_rate(&self) -> u32 {
        SAMPLE_RATE
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ffmpeg_rational_frame_rates() {
        assert_eq!(parse_rational("30/1"), Some(30.0));
        // NTSC 29.97.
        let f = parse_rational("30000/1001").unwrap();
        assert!((f - 29.97).abs() < 0.01, "{f}");
        // A still image reports 0/0; the caller must not divide by zero.
        assert_eq!(parse_rational("0/0"), None);
        assert_eq!(parse_rational("notarational"), None);
    }
}
