//! Resolve one public video on demand. Only bytes from stdout reach the existing
//! download pipeline. The helper never chooses a destination or sees profile data.
use super::accel_download::{finish, AccelControl, Outcome};
use crate::ui::events::AppEvent;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tao::event_loop::EventLoopProxy;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdout, Command};
use tokio::time::{sleep, timeout};

const UNAVAILABLE: &str =
    "No public download was found for this video. It may require sign-in or be unsupported.";
const INSTALL: &str =
    "Stream downloads need yt-dlp on PATH. Install FFmpeg for videos with separate audio tracks.";
const WAIT: Duration = Duration::from_secs(60);

fn program(name: &str) -> Option<PathBuf> {
    // Skip relative PATH entries and don't let Windows search the current directory.
    let name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&name))
        .find(|file| file.is_file())
}

fn extension(header: &[u8]) -> Option<&'static str> {
    if header.get(4..8) == Some(b"ftyp") {
        Some("mp4")
    } else if header.starts_with(b"\x1a\x45\xdf\xa3") {
        if header.windows(4).any(|s| s == b"webm") {
            Some("webm")
        } else {
            Some("mkv")
        }
    } else if header.starts_with(b"OggS") {
        Some("ogg")
    } else if header.starts_with(b"G") && header.get(188) == Some(&0x47) {
        Some("ts")
    } else {
        None
    }
}

pub struct Input {
    child: Child,
    stdout: ChildStdout,
    header: [u8; 256],
    ext: &'static str,
}

fn helper() -> Result<Command, &'static str> {
    let exe = program("yt-dlp").ok_or(INSTALL)?;
    let mut command = Command::new(exe);
    #[cfg(windows)]
    command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    command
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .args([
            "--ignore-config",
            "--no-plugin-dirs",
            "--no-remote-components",
            "--no-cache-dir",
            "--no-playlist",
            "--playlist-items",
            "1",
            "--match-filters",
            "!is_live & !has_drm",
            "--quiet",
            "--no-progress",
            "--abort-on-unavailable-fragments",
            "--socket-timeout",
            "15",
            "--retries",
            "2",
            "--fragment-retries",
            "2",
        ]);
    Ok(command)
}

// A height picked by the user is exact. Never silently substitute another
// resolution or save just the video track when the audio is separate.
fn selector(height: Option<u32>, merge: bool) -> String {
    let h = height.map(|n| format!("[height={n}]")).unwrap_or_default();
    let mut choices = Vec::new();
    for codec in ["[ext=mp4][vcodec^=avc1]", "[ext=mp4]", ""] {
        if merge {
            let audio = if codec.is_empty() {
                "ba"
            } else {
                "ba[ext=m4a]"
            };
            choices.push(format!("bv{h}{codec}+{audio}"));
        }
        choices.push(format!("b{h}{codec}"));
    }
    choices.join("/")
}

fn available_heights(data: &[u8], merge: bool) -> Vec<u32> {
    let Ok(formats) = serde_json::from_slice::<Vec<serde_json::Value>>(data) else {
        return vec![];
    };
    let playable = |f: &&serde_json::Value| !f["has_drm"].as_bool().unwrap_or(false);
    let audio = merge
        && formats
            .iter()
            .filter(playable)
            .any(|f| f["vcodec"] == "none" && f["acodec"].as_str().is_some_and(|a| a != "none"));
    let mut heights: Vec<_> = formats
        .iter()
        .filter(playable)
        .filter(|f| f["vcodec"] != "none" && (audio || f["acodec"] != "none"))
        .filter_map(|f| f["height"].as_u64())
        .filter(|h| (1..=16384).contains(h))
        .map(|h| h as u32)
        .collect();
    heights.sort_unstable_by(|a, b| b.cmp(a));
    heights.dedup();
    heights
}

pub async fn qualities(url: &url::Url) -> Result<Vec<u32>, &'static str> {
    let mut command = helper()?;
    let merge = program("ffmpeg").is_some();
    let output = timeout(
        Duration::from_secs(25),
        command
            .args([
                "--simulate",
                "--print",
                "%(formats.:.{height,vcodec,acodec,has_drm})j",
                "--",
                url.as_str(),
            ])
            .output(),
    )
    .await
    .map_err(|_| UNAVAILABLE)?
    .map_err(|_| INSTALL)?;
    if !output.status.success() {
        return Err(UNAVAILABLE);
    }
    Ok(available_heights(&output.stdout, merge))
}

pub async fn open(url: &url::Url, height: Option<u32>) -> Result<Input, &'static str> {
    timeout(WAIT, async {
        if let Some(input) = open_with_filter(url, height, true).await? {
            return Ok(input);
        }
        // Only retry when FFmpeg explicitly rejected the AAC filter for another codec.
        open_with_filter(url, height, false)
            .await?
            .ok_or(UNAVAILABLE)
    })
    .await
    .map_err(|_| "The video host took too long to respond.")?
}

async fn open_with_filter(
    url: &url::Url,
    height: Option<u32>,
    filter: bool,
) -> Result<Option<Input>, &'static str> {
    let mut command = helper()?;
    command.args(["-o", "-"]);
    if let Some(path) = program("ffmpeg") {
        // yt-dlp otherwise sends MP4 tracks through stdout as MPEG-TS.
        // A fragmented MP4 needs no backwards seeks and preserves the codecs.
        let mut output = String::from(
            "ffmpeg_o:-loglevel error -f mp4 -movflags +frag_keyframe+empty_moov+default_base_moof",
        );
        if filter {
            // HLS transport streams carry ADTS headers that cannot go into MP4.
            output.push_str(" -bsf:a aac_adtstoasc");
            command.stderr(Stdio::piped());
        }
        command
            .arg("--ffmpeg-location")
            .arg(path)
            .args(["--downloader", "m3u8:ffmpeg", "--downloader-args", &output])
            .arg("-f")
            .arg(selector(height, true));
    } else {
        command.arg("-f").arg(selector(height, false));
    }
    let mut child = command
        .arg("--")
        .arg(url.as_str())
        .spawn()
        .map_err(|_| INSTALL)?;
    let mut stdout = child.stdout.take().ok_or(UNAVAILABLE)?;
    let diagnostic = child.stderr.take().map(|mut pipe| {
        tokio::spawn(async move {
            // Drain the pipe so errors cannot block a transfer. Never log URLs.
            let mut prefix = Vec::new();
            let _ = (&mut pipe).take(8192).read_to_end(&mut prefix).await;
            let _ = tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await;
            String::from_utf8_lossy(&prefix)
                .contains("is not supported by the bitstream filter 'aac_adtstoasc'")
        })
    });
    let mut header = [0; 256];
    if stdout.read_exact(&mut header).await.is_err() {
        if let Some(task) = diagnostic {
            if task.await.unwrap_or(false) {
                return Ok(None);
            }
        }
        return Err(UNAVAILABLE);
    }
    let ext = extension(&header).ok_or(UNAVAILABLE)?;
    Ok(Some(Input {
        child,
        stdout,
        header,
        ext,
    }))
}

impl Input {
    pub fn filename(&self) -> String {
        format!("video.{}", self.ext)
    }

    pub async fn save(
        mut self,
        url: url::Url,
        target: PathBuf,
        overwrite: bool,
        id: String,
        ctl: AccelControl,
        proxy: EventLoopProxy<AppEvent>,
    ) {
        let part = super::downloads::part_path(&target, &id);
        let source = url.to_string();
        let _ = proxy.send_event(AppEvent::DownloadStarted {
            id: Some(id.clone()),
            url: source.clone(),
            filename: target
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            path: target.to_string_lossy().into_owned(),
            total: None,
        });
        let transfer = async {
            let mut file = tokio::fs::File::create(&part).await?;
            file.write_all(&self.header).await?;
            let mut received = self.header.len() as u64;
            let mut buffer = vec![0; 64 * 1024];
            let mut last = Instant::now();
            let mut progress = Instant::now();
            let poll = Duration::from_millis(100);
            loop {
                if ctl.cancel.load(Ordering::Relaxed) {
                    return Ok(Outcome::Canceled);
                }
                // Stop reading the pipe to apply backpressure while paused.
                if ctl.paused.load(Ordering::Relaxed) {
                    sleep(poll).await;
                    last = Instant::now();
                    continue;
                }
                anyhow::ensure!(last.elapsed() < WAIT, "stream stalled");
                let count = tokio::select! {
                    _ = sleep(poll) => continue,
                    read = self.stdout.read(&mut buffer) => read?,
                };
                if count == 0 {
                    anyhow::ensure!(
                        timeout(WAIT, self.child.wait()).await??.success(),
                        "stream interrupted"
                    );
                    file.flush().await?;
                    let _ = proxy.send_event(AppEvent::DownloadProgress {
                        id: id.clone(),
                        received,
                        total: Some(received),
                    });
                    return Ok::<_, anyhow::Error>(Outcome::Done);
                }
                file.write_all(&buffer[..count]).await?;
                received += count as u64;
                last = Instant::now();
                if progress.elapsed() >= Duration::from_millis(200) {
                    let _ = proxy.send_event(AppEvent::DownloadProgress {
                        id: id.clone(),
                        received,
                        total: None,
                    });
                    progress = last;
                }
            }
        };
        let outcome = transfer
            .await
            .unwrap_or_else(|_| Outcome::Failed("stream interrupted".into()));
        drop(self);
        finish(outcome, part, source, target, overwrite, id, proxy).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefer_mp4_without_changing_the_selected_height() {
        let selected = selector(Some(2160), true);
        assert!(selected.starts_with("bv[height=2160][ext=mp4][vcodec^=avc1]+ba[ext=m4a]"));
        assert!(selected.split('/').all(|s| s.contains("[height=2160]")));
        assert!(!selector(None, false).contains('+'));
        assert!(selector(None, true).ends_with("/bv+ba/b"));
    }

    #[test]
    fn only_offer_playable_heights() {
        let json = br#"[{"height":144,"vcodec":"none"},{"height":720},{"height":720},
            {"height":1080,"has_drm":true},{"height":2160,"acodec":"none"},
            {"vcodec":"none","acodec":"aac"}]"#;
        assert_eq!(available_heights(json, true), vec![2160, 720]);
        assert_eq!(available_heights(json, false), vec![720]);
    }

    #[test]
    fn stream_extension_is_based_on_bytes() {
        assert_eq!(extension(b"\0\0\0\x20ftypisom"), Some("mp4"));
        assert_eq!(extension(b"\x1a\x45\xdf\xa3xxxwebm"), Some("webm"));
        assert_eq!(extension(b"\x1a\x45\xdf\xa3xxxmatroska"), Some("mkv"));
        assert_eq!(extension(b"<html>sign in"), None);
        assert_eq!(extension(b"G"), None);
        assert_eq!(extension(b"MZ"), None);
    }
}
