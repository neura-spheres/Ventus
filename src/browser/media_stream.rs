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
const INSTALL: &str = "Media tools are missing or damaged. Run Ventus Setup again to restore them.";
const WAIT: Duration = Duration::from_secs(60);

// The result of evaluating a page function is still untrusted. Only send
// bounded display fields and opaque references to the privileged WebView.
pub fn catalog(reply: &str) -> serde_json::Value {
    #[derive(serde::Deserialize, serde::Serialize)]
    struct Entry {
        // The WebView2 DevTools bridge can serialize a large JS integer as a double.
        token: f64,
        name: String,
        host: String,
        kind: String,
    }
    if reply.len() > 128 * 1024 {
        return serde_json::json!([]);
    }
    let entries = serde_json::from_str::<Vec<serde_json::Value>>(reply).unwrap_or_default();
    let entries: Vec<_> = entries
        .into_iter()
        .take(100)
        .filter_map(|value| serde_json::from_value::<Entry>(value).ok())
        .filter(|item| {
            item.token.fract() == 0.0
                && (1.0..=u32::MAX as f64).contains(&item.token)
                && item.name.len() <= 640
                && item.host.len() <= 260
                && matches!(item.kind.as_str(), "Image" | "Video" | "Audio" | "Stream")
                && !item
                    .name
                    .chars()
                    .chain(item.host.chars())
                    .any(char::is_control)
        })
        .collect();
    serde_json::json!(entries)
}

// Don't let a web page redirect a native media action to a local address.
// This checks the initial URL, before handing it to any external program.
pub fn source_url(page: &str, raw: &str) -> Option<url::Url> {
    if raw.len() > 16384 {
        return None;
    }
    let page = super::trust::web_url(page)?;
    let mut source = super::trust::web_url(raw)?;
    source.set_fragment(None);
    if source.host() != page.host() {
        let local = match source.host()? {
            url::Host::Domain(name) => {
                let host = name.trim_end_matches('.');
                !host.contains('.') || host.ends_with(".localhost") || host.ends_with(".local")
            }
            url::Host::Ipv4(ip) => local_ipv4(ip),
            url::Host::Ipv6(ip) => ip.to_ipv4().map_or_else(
                || {
                    ip.is_loopback()
                        || ip.is_unspecified()
                        || ip.is_multicast()
                        || ip.is_unique_local()
                        || ip.is_unicast_link_local()
                },
                local_ipv4,
            ),
        };
        if local {
            return None;
        }
    }
    Some(source)
}

fn local_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || a == 0
        || a >= 224
        || (a == 100 && (64..=127).contains(&b))
}

fn system_program(name: &str) -> Option<PathBuf> {
    // Skip relative PATH entries and don't let Windows search the current directory.
    let name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&name))
        .find(|file| file.is_file())
}

// Installed copies always use their own verified pair. Only standalone
// binaries without a media-tools directory fall back to the developer's PATH.
fn tools(dir: &std::path::Path) -> Result<(PathBuf, Option<PathBuf>), &'static str> {
    if !dir.try_exists().map_err(|_| INSTALL)? {
        return Ok((
            system_program("yt-dlp").ok_or(INSTALL)?,
            system_program("ffmpeg"),
        ));
    }
    let manifest: serde_json::Value =
        serde_json::from_str(include_str!("../../installer/media-tools.json"))
            .map_err(|_| INSTALL)?;
    let checked = |name: &str| {
        let path = dir.join(format!("{name}.exe"));
        let digest = manifest[name]["sha256"].as_str().ok_or(INSTALL)?;
        verify_tool(&path, digest)?;
        Ok::<_, &'static str>(path)
    };
    Ok((checked("yt-dlp")?, Some(checked("ffmpeg")?)))
}

fn verify_tool(path: &std::path::Path, digest: &str) -> Result<(), &'static str> {
    use sha2::{Digest, Sha256};
    use std::sync::{Mutex, OnceLock};
    // Hash on first stream use, off the UI thread. Recheck after file changes.
    type Stamp = (PathBuf, u64, std::time::SystemTime, String);
    static VERIFIED: OnceLock<Mutex<Vec<Stamp>>> = OnceLock::new();
    let mut file = std::fs::File::open(path).map_err(|_| INSTALL)?;
    let meta = file.metadata().map_err(|_| INSTALL)?;
    let stamp = (
        path.to_owned(),
        meta.len(),
        meta.modified().map_err(|_| INSTALL)?,
        digest.to_owned(),
    );
    let mut cache = VERIFIED
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| INSTALL)?;
    if !cache.contains(&stamp) {
        let mut hash = Sha256::new();
        std::io::copy(&mut file, &mut hash).map_err(|_| INSTALL)?;
        if format!("{:x}", hash.finalize()) != digest {
            return Err(INSTALL);
        }
        cache.retain(|old| old.0 != path);
        cache.push(stamp);
    }
    Ok(())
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

async fn helper() -> Result<(Command, bool), &'static str> {
    let (exe, ffmpeg) = tokio::task::spawn_blocking(|| {
        let exe = std::env::current_exe().map_err(|_| INSTALL)?;
        tools(&exe.parent().ok_or(INSTALL)?.join("media-tools"))
    })
    .await
    .map_err(|_| INSTALL)??;
    let mut command = Command::new(&exe);
    if let Some(path) = &ffmpeg {
        command.arg("--ffmpeg-location").arg(path);
    }
    if let Some(dir) = exe.parent() {
        command.current_dir(dir);
    }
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
    Ok((command, ffmpeg.is_some()))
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
    let (mut command, merge) = helper().await?;
    // Only a handful of fields per format. Cap memory even on a huge playlist.
    const LIMIT: u64 = 512 * 1024;
    let output = timeout(Duration::from_secs(25), async {
        let mut child = command
            .args([
                "--simulate",
                "--print",
                "%(formats.:.{height,vcodec,acodec,has_drm})j",
                "--",
                url.as_str(),
            ])
            .spawn()
            .map_err(|_| INSTALL)?;
        let mut data = Vec::new();
        let mut stdout = child.stdout.take().ok_or(UNAVAILABLE)?.take(LIMIT + 1);
        stdout
            .read_to_end(&mut data)
            .await
            .map_err(|_| UNAVAILABLE)?;
        if data.len() as u64 > LIMIT || !child.wait().await.map_err(|_| UNAVAILABLE)?.success() {
            return Err(UNAVAILABLE);
        }
        Ok(data)
    })
    .await
    .map_err(|_| UNAVAILABLE)??;
    Ok(available_heights(&output, merge))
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
    let (mut command, merge) = helper().await?;
    command.args(["-o", "-"]);
    if merge {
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
            .args([
                "--downloader",
                "m3u8:ffmpeg",
                // Apply to each input, including nested playlist segments.
                "--downloader-args",
                "ffmpeg_i:-protocol_whitelist http,https,tcp,tls,crypto,httpproxy",
                "--downloader-args",
                &output,
            ])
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
        let source = super::accel_download::media_history_url(url);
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
    fn incomplete_or_changed_install_does_not_fall_back_to_path() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(tools(&dir), Err(INSTALL));
        let file = dir.join("yt-dlp.exe");
        std::fs::write(&file, b"abc").unwrap();
        let digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(verify_tool(&file, digest).is_ok());
        std::fs::write(&file, b"changed").unwrap();
        assert_eq!(verify_tool(&file, digest), Err(INSTALL));
        assert_eq!(tools(&dir), Err(INSTALL));
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn media_targets_require_web_pages_and_reject_other_local_hosts() {
        let page = "https://example.org/watch";
        for target in [
            "file:///video",
            "https://user@example.org/a",
            "http://localhost/a",
            "http://192.168.0.1/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
        ] {
            assert!(source_url(page, target).is_none());
        }
        assert!(source_url("neura://newtab", page).is_none());
        assert!(source_url("http://127.0.0.1:8080", "http://127.0.0.1:9000/file").is_some());
        assert_eq!(
            source_url(page, "https://cdn.example.org/v?key=1#part")
                .unwrap()
                .as_str(),
            "https://cdn.example.org/v?key=1"
        );
    }

    #[test]
    fn catalog_only_forwards_bounded_display_fields() {
        let entry = serde_json::json!({"token":42,"name":"clip","host":"cdn.example","kind":"Video","extra":"discard"});
        let list = catalog(&serde_json::json!(vec![entry; 110]).to_string());
        assert_eq!(list.as_array().unwrap().len(), 100);
        assert!(list[0].get("extra").is_none());
        assert_eq!(catalog("invalid"), serde_json::json!([]));
        let mixed = catalog(
            r#"[null,{},{"name":"bad","kind":"Image","host":"a","token":42.5},
            {"name":"clip","kind":"Video","host":"cdn.example","token":2956453709.0}]"#,
        );
        assert_eq!(mixed.as_array().unwrap().len(), 1);
        assert_eq!(mixed[0]["token"].as_f64(), Some(2956453709.0));
        assert_eq!(catalog(&" ".repeat(130_000)), serde_json::json!([]));
    }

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
