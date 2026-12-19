//! Resolve one public video on demand. Only bytes from stdout reach the existing
//! download pipeline. The helper never chooses a destination or sees profile data.
use super::accel_download::{finish, media_history_url, stream_to_part, AccelControl, ChunkSource};
use crate::ui::events::AppEvent;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;
use tao::event_loop::EventLoopProxy;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, ChildStdout, Command};
use tokio::time::timeout;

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
    if source.host() != page.host() && is_local_url(&source) {
        return None;
    }
    Some(source)
}

pub fn is_local_url(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(name)) => {
            let host = name.trim_end_matches('.');
            !host.contains('.') || host.ends_with(".localhost") || host.ends_with(".local")
        }
        Some(url::Host::Ipv4(ip)) => local_ipv4(ip),
        Some(url::Host::Ipv6(ip)) => is_local_ip(IpAddr::V6(ip)),
        None => true,
    }
}

pub(super) fn is_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => local_ipv4(v4),
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or_else(
            || {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || v6.is_unique_local()
                    || v6.is_unicast_link_local()
            },
            local_ipv4,
        ),
    }
}

fn local_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || a == 0
        || a >= 224
        || (a == 100 && (64..=127).contains(&b))
}

#[cfg(windows)]
struct ProcessTree(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
unsafe impl Send for ProcessTree {}

#[cfg(windows)]
impl ProcessTree {
    fn attach(child: &Child) -> Option<Self> {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        let raw = child.raw_handle()?;
        unsafe {
            let job = CreateJobObjectW(None, PCWSTR::null()).ok()?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::addr_of!(info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .is_ok()
                && AssignProcessToJobObject(job, HANDLE(raw as isize)).is_ok();
            if !ok {
                let _ = CloseHandle(job);
                return None;
            }
            Some(Self(job))
        }
    }
}

#[cfg(windows)]
impl Drop for ProcessTree {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(not(windows))]
struct ProcessTree;

#[cfg(not(windows))]
impl ProcessTree {
    fn attach(_: &Child) -> Option<Self> {
        None
    }
}

/// Ephemeral local HTTP/CONNECT proxy that enforces resolved-IP and HTTPS-only checks
/// across redirects and HLS/DASH sub-requests issued by yt-dlp and FFmpeg.
struct GuardProxy {
    url: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for GuardProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl GuardProxy {
    async fn start(allow_local: bool, https_only: bool) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(handle_proxy_conn(stream, allow_local, https_only));
            }
        });
        Ok(Self { url, task })
    }
}

async fn handle_proxy_conn(mut client: TcpStream, allow_local: bool, https_only: bool) {
    const FORBIDDEN: &[u8] =
        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 2048];
    let head_end = loop {
        let Ok(Ok(n)) = timeout(Duration::from_secs(15), client.read(&mut tmp)).await else {
            return;
        };
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > 16 * 1024 {
            return;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]);
    let mut lines = head.split("\r\n");
    let Some(req_line) = lines.next() else {
        return;
    };
    let mut parts = req_line.split_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return;
    };
    let trailing = &buf[head_end..];
    if method.eq_ignore_ascii_case("CONNECT") {
        let Ok(parsed) = url::Url::parse(&format!("https://{target}")) else {
            let _ = client.write_all(FORBIDDEN).await;
            return;
        };
        let (Some(host), Some(port)) = (parsed.host_str(), parsed.port_or_known_default()) else {
            let _ = client.write_all(FORBIDDEN).await;
            return;
        };
        let Some(mut upstream) = dial_checked(host, port, allow_local).await else {
            let _ = client.write_all(FORBIDDEN).await;
            return;
        };
        if client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .is_err()
        {
            return;
        }
        if !trailing.is_empty() && upstream.write_all(trailing).await.is_err() {
            return;
        }
        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
        return;
    }
    if https_only {
        let _ = client.write_all(FORBIDDEN).await;
        return;
    }
    let Ok(parsed) = url::Url::parse(target) else {
        let _ = client.write_all(FORBIDDEN).await;
        return;
    };
    if parsed.scheme() != "http" {
        let _ = client.write_all(FORBIDDEN).await;
        return;
    }
    let (Some(host), Some(port)) = (parsed.host_str(), parsed.port_or_known_default()) else {
        let _ = client.write_all(FORBIDDEN).await;
        return;
    };
    let Some(mut upstream) = dial_checked(host, port, allow_local).await else {
        let _ = client.write_all(FORBIDDEN).await;
        return;
    };
    let mut origin_target = parsed.path().to_owned();
    if let Some(q) = parsed.query() {
        origin_target.push('?');
        origin_target.push_str(q);
    }
    let mut forwarded = format!("{method} {origin_target} {version}\r\n");
    for line in lines {
        if line.is_empty() {
            break;
        }
        let name = line.split(':').next().unwrap_or_default().trim();
        if name.eq_ignore_ascii_case("proxy-connection")
            || name.eq_ignore_ascii_case("proxy-authorization")
            || name.eq_ignore_ascii_case("connection")
        {
            continue;
        }
        forwarded.push_str(line);
        forwarded.push_str("\r\n");
    }
    forwarded.push_str("Connection: close\r\n\r\n");
    if upstream.write_all(forwarded.as_bytes()).await.is_err() {
        return;
    }
    if !trailing.is_empty() && upstream.write_all(trailing).await.is_err() {
        return;
    }
    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
}

async fn dial_checked(host: &str, port: u16, allow_local: bool) -> Option<TcpStream> {
    let addrs: Vec<_> = timeout(
        Duration::from_secs(10),
        tokio::net::lookup_host((host, port)),
    )
    .await
    .ok()?
    .ok()?
    .collect();
    if addrs.is_empty() || (!allow_local && addrs.iter().any(|a| is_local_ip(a.ip()))) {
        return None;
    }
    timeout(Duration::from_secs(15), TcpStream::connect(&addrs[..]))
        .await
        .ok()?
        .ok()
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
    // Hash on first stream use, off the UI thread. Recheck after file changes.
    type Stamp = (PathBuf, u64, std::time::SystemTime, String);
    static VERIFIED: Mutex<Vec<Stamp>> = Mutex::new(Vec::new());
    let mut file = std::fs::File::open(path).map_err(|_| INSTALL)?;
    let meta = file.metadata().map_err(|_| INSTALL)?;
    let stamp = (
        path.to_owned(),
        meta.len(),
        meta.modified().map_err(|_| INSTALL)?,
        digest.to_owned(),
    );
    let mut cache = VERIFIED.lock().map_err(|_| INSTALL)?;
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
    _tree: Option<ProcessTree>,
    _proxy: Option<GuardProxy>,
    stdout: ChildStdout,
    header: [u8; 256],
    ext: &'static str,
}

async fn helper(
    allow_local: bool,
    https_only: bool,
) -> Result<(Command, bool, Option<GuardProxy>), &'static str> {
    let (exe, ffmpeg) = tokio::task::spawn_blocking(|| {
        let exe = std::env::current_exe().map_err(|_| INSTALL)?;
        tools(&exe.parent().ok_or(INSTALL)?.join("media-tools"))
    })
    .await
    .map_err(|_| INSTALL)??;
    let proxy = if allow_local {
        None
    } else {
        Some(
            GuardProxy::start(false, https_only)
                .await
                .map_err(|_| UNAVAILABLE)?,
        )
    };
    let mut command = Command::new(&exe);
    if let Some(path) = &ffmpeg {
        command.arg("--ffmpeg-location").arg(path);
    }
    if let Some(guard) = &proxy {
        command
            .arg("--proxy")
            .arg(&guard.url)
            .env("http_proxy", &guard.url)
            .env("https_proxy", &guard.url)
            .env("HTTP_PROXY", &guard.url)
            .env("HTTPS_PROXY", &guard.url);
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
    Ok((command, ffmpeg.is_some(), proxy))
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

pub async fn qualities(
    url: &url::Url,
    allow_local: bool,
    https_only: bool,
) -> Result<Vec<u32>, &'static str> {
    let (mut command, merge, _proxy) = helper(allow_local, https_only).await?;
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
        let _tree = ProcessTree::attach(&child);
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

pub async fn open(
    url: &url::Url,
    height: Option<u32>,
    allow_local: bool,
    https_only: bool,
) -> Result<Input, &'static str> {
    timeout(WAIT, async {
        if let Some(input) = open_with_filter(url, height, true, allow_local, https_only).await? {
            return Ok(input);
        }
        // Only retry when FFmpeg explicitly rejected the AAC filter for another codec.
        open_with_filter(url, height, false, allow_local, https_only)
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
    allow_local: bool,
    https_only: bool,
) -> Result<Option<Input>, &'static str> {
    let (mut command, merge, proxy) = helper(allow_local, https_only).await?;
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
        command.args([
            "--downloader",
            "m3u8:ffmpeg",
            // Apply to each input, including nested playlist segments.
            "--downloader-args",
            "ffmpeg_i:-protocol_whitelist http,https,tcp,tls,crypto,httpproxy",
            "--downloader-args",
            &output,
        ]);
    }
    let mut child = command
        .arg("-f")
        .arg(selector(height, merge))
        .arg("--")
        .arg(url.as_str())
        .spawn()
        .map_err(|_| INSTALL)?;
    let _tree = ProcessTree::attach(&child);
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
        _tree,
        _proxy: proxy,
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
        let source = media_history_url(url);
        let outcome = {
            let stdout = &mut self.stdout;
            let child = &mut self.child;
            stream_to_part(
                &part,
                &source,
                &target,
                &id,
                None,
                &self.header,
                Some(WAIT),
                "stream interrupted",
                &ctl,
                &proxy,
                ChunkSource::Pipe(stdout, vec![0u8; 64 * 1024]),
                |_| async move {
                    anyhow::ensure!(
                        timeout(WAIT, child.wait()).await??.success(),
                        "stream interrupted"
                    );
                    Ok(())
                },
            )
            .await
        };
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

    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread")]
    async fn process_tree_kills_child_and_grandchild_on_drop() {
        let mut child = Command::new("cmd.exe")
            .args(["/C", "ping -n 30 127.0.0.1"])
            .stdout(Stdio::piped())
            .creation_flags(0x08000000)
            .spawn()
            .unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let tree = ProcessTree::attach(&child).expect("job object attached");
        // Let cmd.exe spawn the grandchild ping.exe before dropping the job object.
        tokio::time::sleep(Duration::from_millis(250)).await;
        let started = std::time::Instant::now();
        drop(tree);
        let mut out = Vec::new();
        // Inherited stdout only reaches EOF once the grandchild ping.exe is also dead.
        timeout(Duration::from_secs(3), stdout.read_to_end(&mut out))
            .await
            .expect("grandchild terminated promptly")
            .unwrap();
        timeout(Duration::from_secs(3), child.wait())
            .await
            .expect("child terminated promptly")
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn guard_proxy_blocks_local_targets_and_http_downgrades() {
        let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin_addr = origin.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = origin.accept().await {
                let mut b = [0u8; 512];
                let _ = s.read(&mut b).await;
                let _ = s
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
            }
        });
        async fn send_raw(proxy_url: &str, req: &str) -> String {
            let addr = proxy_url.strip_prefix("http://").unwrap();
            let mut conn = TcpStream::connect(addr).await.unwrap();
            conn.write_all(req.as_bytes()).await.unwrap();
            let mut resp = Vec::new();
            let _ = conn.read_to_end(&mut resp).await;
            String::from_utf8_lossy(&resp).into_owned()
        }

        // Public-page guard with https_only=false still blocks loopback HTTP and CONNECT.
        let strict = GuardProxy::start(false, false).await.unwrap();
        let r1 = send_raw(
            &strict.url,
            &format!("GET http://{origin_addr}/a HTTP/1.1\r\nHost: {origin_addr}\r\n\r\n"),
        )
        .await;
        assert!(r1.starts_with("HTTP/1.1 403"), "{r1}");
        let r2 = send_raw(
            &strict.url,
            &format!("CONNECT {origin_addr} HTTP/1.1\r\nHost: {origin_addr}\r\n\r\n"),
        )
        .await;
        assert!(r2.starts_with("HTTP/1.1 403"), "{r2}");

        // https_only=true blocks plain HTTP requests regardless of host.
        let https_only = GuardProxy::start(true, true).await.unwrap();
        let r3 = send_raw(
            &https_only.url,
            &format!("GET http://{origin_addr}/a HTTP/1.1\r\nHost: {origin_addr}\r\n\r\n"),
        )
        .await;
        assert!(r3.starts_with("HTTP/1.1 403"), "{r3}");

        // Allowed local HTTP succeeds end-to-end.
        let allowed = GuardProxy::start(true, false).await.unwrap();
        let r4 = send_raw(
            &allowed.url,
            &format!("GET http://{origin_addr}/a HTTP/1.1\r\nHost: {origin_addr}\r\n\r\n"),
        )
        .await;
        assert!(
            r4.starts_with("HTTP/1.1 200") && r4.ends_with("\r\n\r\nok"),
            "{r4}"
        );
    }
}
