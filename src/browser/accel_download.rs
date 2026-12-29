use crate::ui::events::AppEvent;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use tao::event_loop::EventLoopProxy;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

const MAX_WORKERS: usize = 8;
const MIN_PARALLEL_BYTES: u64 = 4 * 1024 * 1024;
const MIN_PIECE: u64 = 1024 * 1024;
const MAX_PIECE: u64 = 64 * 1024 * 1024;
#[cfg(not(test))]
const READ_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(test)]
const READ_TIMEOUT: Duration = Duration::from_secs(1);
#[cfg(not(test))]
const GIVE_UP_AFTER: Duration = Duration::from_secs(120);
#[cfg(test)]
const GIVE_UP_AFTER: Duration = Duration::from_secs(3);
const PROGRESS_EVERY: Duration = Duration::from_millis(200);
const CONTROL_POLL: Duration = Duration::from_millis(100);

#[derive(Clone)]
pub struct AccelControl {
    pub cancel: Arc<AtomicBool>,
    pub paused: Arc<AtomicBool>,
    pub incognito: bool,
}

impl AccelControl {
    pub fn new() -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            paused: Arc::new(AtomicBool::new(false)),
            incognito: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Validator {
    Etag(String),
    LastModified(String),
}

#[derive(Debug, Clone)]
pub struct ProbeResult {
    pub final_url: String,
    pub total: u64,
    validator: Validator,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Done,
    Canceled,
    Failed(String),
}

fn redirect_blocked(previous: &[url::Url], next: &url::Url) -> bool {
    if !matches!(next.scheme(), "http" | "https") {
        return true;
    }
    if next.scheme() == "http" && previous.iter().any(|u| u.scheme() == "https") {
        return true;
    }
    if super::media_stream::is_local_url(next)
        && !previous.iter().any(super::media_stream::is_local_url)
    {
        return true;
    }
    false
}

fn safe_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        if redirect_blocked(attempt.previous(), attempt.url()) {
            return attempt.error("blocked redirect");
        }
        attempt.follow()
    })
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .pool_idle_timeout(Duration::from_secs(30))
            .redirect(safe_redirect_policy())
            // One TCP connection per worker. Sharing an h2 connection defeats the split.
            .http1_only()
            .build()
            .expect("build accel_download HTTP client")
    })
}

/// `expected` is the size WebView2 reported. A probe without the page's cookies can land on a
/// login or error page that also supports ranges, so a different size means a different file.
pub async fn probe(url: &str, ua: &str, referer: &str, expected: u64) -> Option<ProbeResult> {
    if expected < MIN_PARALLEL_BYTES {
        return None;
    }
    let mut req = client()
        .get(url)
        .timeout(Duration::from_secs(5))
        .header("User-Agent", ua)
        .header("Accept-Encoding", "identity")
        .header("Range", "bytes=0-0");
    if !referer.is_empty() {
        req = req.header("Referer", referer);
    }
    let resp = req.send().await.ok()?;
    if resp.status().as_u16() != 206 || is_encoded(&resp) {
        return None;
    }
    let (start, _, total) = content_range(&resp)?;
    if start != 0 || total != expected {
        return None;
    }
    let text = |name: reqwest::header::HeaderName| {
        let value = resp.headers().get(name)?.to_str().ok()?.trim();
        (!value.is_empty()).then(|| value.to_string())
    };
    let validator = text(reqwest::header::ETAG)
        .filter(|tag| tag.len() >= 2 && tag.starts_with('"') && tag.ends_with('"'))
        .map(Validator::Etag)
        .or_else(|| text(reqwest::header::LAST_MODIFIED).map(Validator::LastModified))?;
    Some(ProbeResult {
        final_url: resp.url().to_string(),
        total,
        validator,
    })
}

fn is_encoded(resp: &reqwest::Response) -> bool {
    resp.headers()
        .get(reqwest::header::CONTENT_ENCODING)
        .is_some_and(|v| v != "identity")
}

fn content_range(resp: &reqwest::Response) -> Option<(u64, u64, u64)> {
    let value = resp.headers().get(reqwest::header::CONTENT_RANGE)?;
    parse_content_range(value.to_str().ok()?)
}

fn parse_content_range(value: &str) -> Option<(u64, u64, u64)> {
    let (range, total) = value.trim().strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    Some((
        start.trim().parse().ok()?,
        end.trim().parse().ok()?,
        total.trim().parse().ok()?,
    ))
}

/// Pieces are handed out front to back. Writing far ahead in one huge file makes NTFS zero
/// everything before the write first, which froze multi-gigabyte downloads near the start.
fn split(total: u64) -> VecDeque<(u64, u64)> {
    let piece = (total / 64).clamp(MIN_PIECE, MAX_PIECE);
    let mut out = VecDeque::new();
    let mut start = 0;
    while start < total {
        let end = (start + piece).min(total);
        out.push_back((start, end));
        start = end;
    }
    out
}

/// Pieces left to fetch and workers alive. One lock covers both, so a piece can never be handed
/// back after the last worker has left.
struct Queue {
    pieces: VecDeque<(u64, u64)>,
    workers: usize,
}

struct Job {
    url: String,
    resolved: Mutex<String>,
    probe: ProbeResult,
    ua: String,
    referer: String,
    path: PathBuf,
    queue: Mutex<Queue>,
    received: AtomicU64,
    last_progress: Mutex<Instant>,
    ctl: AccelControl,
}

impl Job {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn last_progress(&self) -> MutexGuard<'_, Instant> {
        self.last_progress.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn resolved_url(&self) -> String {
        self.resolved
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn update_url(&self, expected: &str, new_url: String) {
        let mut cur = self.resolved.lock().unwrap_or_else(|e| e.into_inner());
        if *cur == expected {
            *cur = new_url;
        }
    }

    fn touch(&self) {
        *self.last_progress() = Instant::now();
    }

    fn stalled(&self) -> bool {
        self.last_progress().elapsed() >= GIVE_UP_AFTER
    }

    fn paused(&self) -> bool {
        self.ctl.paused.load(Ordering::Relaxed)
    }

    fn next(&self) -> Option<(u64, u64)> {
        let mut queue = self.queue();
        let piece = queue.pieces.pop_front();
        if piece.is_none() {
            queue.workers -= 1;
        }
        piece
    }

    /// Drops this worker and returns its piece, unless it is the last one.
    fn retire(&self, piece: (u64, u64)) -> bool {
        let mut queue = self.queue();
        if queue.workers <= 1 {
            return false;
        }
        queue.workers -= 1;
        queue.pieces.push_front(piece);
        true
    }
}

pub struct Request {
    pub url: String,
    pub probe: ProbeResult,
    pub ua: String,
    pub referer: String,
    pub part: PathBuf,
}

pub async fn run(
    request: Request,
    target: PathBuf,
    overwrite: bool,
    id: String,
    ctl: AccelControl,
    proxy: EventLoopProxy<AppEvent>,
) {
    let part = request.part.clone();
    let source = request.url.clone();
    let progress = {
        let (proxy, id) = (proxy.clone(), id.clone());
        move |received, total| {
            let _ = proxy.send_event(AppEvent::DownloadProgress {
                id: id.clone(),
                received,
                total: Some(total),
            });
        }
    };
    let outcome = fetch(request, ctl, progress).await;
    finish(outcome, part, source, target, overwrite, id, proxy).await;
}

// Use a recognized response type for the extension. Neither the page nor
// Content-Disposition gets to choose a path or executable suffix.
pub fn media_extension(mime: &str) -> Option<&'static str> {
    Some(
        match mime.split(';').next()?.trim().to_ascii_lowercase().as_str() {
            "video/mp4" | "video/x-m4v" => "mp4",
            "video/webm" | "audio/webm" => "webm",
            "video/ogg" | "audio/ogg" => "ogg",
            "video/quicktime" => "mov",
            "video/x-matroska" => "mkv",
            "audio/mp4" | "audio/x-m4a" => "m4a",
            "audio/mpeg" => "mp3",
            "audio/aac" => "aac",
            "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
            "audio/flac" | "audio/x-flac" => "flac",
            "audio/opus" => "opus",
            "image/jpeg" => "jpg",
            "image/png" => "png",
            "image/gif" => "gif",
            "image/avif" => "avif",
            "image/webp" => "webp",
            "image/bmp" => "bmp",
            "image/x-icon" | "image/vnd.microsoft.icon" => "ico",
            _ => return None,
        },
    )
}

fn media_filename(url: &url::Url, mime: &str) -> Option<String> {
    let ext = media_extension(mime)?;
    let file = url.path_segments()?.next_back()?;
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    let stem: String = stem
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
        .take(80)
        .collect();
    let name = match stem.to_ascii_uppercase().as_str() {
        "" | "CON" | "NUL" | "AUX" | "PRN" => "media",
        s if s
            .strip_prefix("COM")
            .or_else(|| s.strip_prefix("LPT"))
            .is_some_and(|suffix| suffix.len() == 1 && suffix.as_bytes()[0].is_ascii_digit()) =>
        {
            "media"
        }
        _ => &stem,
    };
    Some(format!("{name}.{ext}"))
}

pub struct MediaResponse {
    response: reqwest::Response,
    request: reqwest::RequestBuilder,
    total: Option<u64>,
    offset: u64,
    end: Option<u64>,
    validator: Option<reqwest::header::HeaderValue>,
}

impl MediaResponse {
    async fn next(&mut self) -> anyhow::Result<Option<bytes::Bytes>> {
        loop {
            if let Some(bytes) = self.response.chunk().await? {
                self.offset += bytes.len() as u64;
                anyhow::ensure!(
                    self.end.is_none_or(|end| self.offset <= end),
                    "invalid media range"
                );
                return Ok(Some(bytes));
            }
            anyhow::ensure!(
                self.end.is_none_or(|end| self.offset == end),
                "short media range"
            );
            let Some(total) = self.total.filter(|n| *n > self.offset) else {
                return Ok(None);
            };
            let validator = self
                .validator
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("no range validator"))?;
            let next = self
                .request
                .try_clone()
                .ok_or_else(|| anyhow::anyhow!("cannot repeat media request"))?
                .header("Range", format!("bytes={}-", self.offset))
                .header("If-Range", validator.clone())
                .send()
                .await?;
            let (start, end, size) =
                content_range(&next).ok_or_else(|| anyhow::anyhow!("missing range"))?;
            anyhow::ensure!(
                next.status() == 206
                    && !is_encoded(&next)
                    && start == self.offset
                    && size == total
                    && end >= start
                    && end < total
                    && range_validator(&next) == Some(validator),
                "media changed"
            );
            self.end = Some(end + 1);
            self.response = next;
        }
    }
}

fn range_validator(response: &reqwest::Response) -> Option<&reqwest::header::HeaderValue> {
    response
        .headers()
        .get("etag")
        .filter(|v| v.as_bytes().starts_with(b"\""))
        .or_else(|| response.headers().get("last-modified"))
}

pub async fn open_media_with_origin(
    mut url: url::Url,
    allow_local: bool,
    ua: &str,
    origin: Option<String>,
) -> Option<(MediaResponse, String)> {
    let first_host = url.host_str()?.to_owned();
    for _ in 0..6 {
        // Re-check and pin every hop. Never forward cookies, authentication or a
        // previous URL's signed query as the referrer on a redirect.
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(READ_TIMEOUT);
        let host = url.host_str()?;
        if !allow_local || host != first_host {
            if super::media_stream::is_local_url(&url) {
                return None;
            }
            let port = url.port_or_known_default()?;
            let addrs: Vec<_> = tokio::net::lookup_host((host, port)).await.ok()?.collect();
            if addrs.is_empty()
                || addrs
                    .iter()
                    .any(|a| super::media_stream::is_local_ip(a.ip()))
            {
                return None;
            }
            builder = builder.resolve_to_addrs(host, &addrs);
        }
        let mut request = builder
            .build()
            .ok()?
            .get(url.clone())
            .header("User-Agent", ua)
            .header("Accept-Encoding", "identity");
        let mut response = request.try_clone()?.send().await.ok()?;
        if matches!(response.status().as_u16(), 403 | 401) && url.scheme() == "https" {
            if let Some(site) = origin.as_ref() {
                request = request.header("Referer", format!("{site}/"));
                response = request.try_clone()?.send().await.ok()?;
            }
        }
        if matches!(response.status().as_u16(), 400 | 416) {
            response = request
                .try_clone()?
                .header("Range", "bytes=0-")
                .send()
                .await
                .ok()?;
        }
        if response.status().is_redirection() {
            let next = url
                .join(response.headers().get("location")?.to_str().ok()?)
                .ok()?;
            if redirect_blocked(std::slice::from_ref(&url), &next)
                || !next.username().is_empty()
                || next.password().is_some()
            {
                return None;
            }
            url = next;
            continue;
        }
        if is_encoded(&response) || response.content_length() == Some(0) {
            return None;
        }
        let validator = range_validator(&response).cloned();
        let (total, end) = match response.status().as_u16() {
            200 if !response.headers().contains_key("content-range") => {
                (response.content_length(), response.content_length())
            }
            206 => {
                let (start, end, total) = content_range(&response)?;
                if start != 0 || end >= total || (end + 1 < total && validator.is_none()) {
                    return None;
                }
                (Some(total), Some(end + 1))
            }
            _ => return None,
        };
        let mime = response.headers().get("content-type")?.to_str().ok()?;
        let name = media_filename(response.url(), mime)?;
        return Some((
            MediaResponse {
                response,
                request,
                total,
                offset: 0,
                end,
                validator,
            },
            name,
        ));
    }
    None
}

// Credentials and signed queries are needed for the transfer, not for download history or
// the Windows Zone.Identifier stream written by finish().
pub(crate) fn media_history_url(mut url: url::Url) -> String {
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    url.into()
}

pub(super) enum ChunkSource<'a> {
    Response(&'a mut MediaResponse),
    Pipe(&'a mut tokio::process::ChildStdout, Vec<u8>),
}

impl ChunkSource<'_> {
    async fn next(&mut self) -> anyhow::Result<Option<bytes::Bytes>> {
        use tokio::io::AsyncReadExt;
        match self {
            Self::Response(resp) => resp.next().await,
            Self::Pipe(pipe, buf) => {
                let count = pipe.read(buf).await?;
                Ok((count > 0).then(|| bytes::Bytes::copy_from_slice(&buf[..count])))
            }
        }
    }
}

pub(super) async fn stream_to_part<E, EFut>(
    part: &Path,
    source: &str,
    target: &Path,
    id: &str,
    total: Option<u64>,
    initial: &[u8],
    stall: Option<Duration>,
    fail_reason: &'static str,
    ctl: &AccelControl,
    proxy: &EventLoopProxy<AppEvent>,
    mut chunks: ChunkSource<'_>,
    on_eof: E,
) -> Outcome
where
    E: FnOnce(u64) -> EFut,
    EFut: std::future::Future<Output = anyhow::Result<()>>,
{
    let _ = proxy.send_event(AppEvent::DownloadStarted {
        id: Some(id.to_owned()),
        url: source.to_owned(),
        filename: target
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        path: target.to_string_lossy().into_owned(),
        total,
        incognito: ctl.incognito,
    });
    let transfer = async {
        let mut file = tokio::fs::File::create(part).await?;
        if !initial.is_empty() {
            file.write_all(initial).await?;
        }
        let mut received = initial.len() as u64;
        let mut last_activity = Instant::now();
        let mut last_progress = Instant::now();
        loop {
            if ctl.cancel.load(Ordering::Relaxed) {
                return Ok(Outcome::Canceled);
            }
            if ctl.paused.load(Ordering::Relaxed) {
                tokio::time::sleep(CONTROL_POLL).await;
                last_activity = Instant::now();
                continue;
            }
            if let Some(limit) = stall {
                anyhow::ensure!(last_activity.elapsed() < limit, "stream stalled");
            }
            let chunk = {
                let next = chunks.next();
                tokio::pin!(next);
                loop {
                    tokio::select! {
                        _ = tokio::time::sleep(CONTROL_POLL) => {
                            if ctl.cancel.load(Ordering::Relaxed) { return Ok(Outcome::Canceled); }
                            while ctl.paused.load(Ordering::Relaxed) {
                                if ctl.cancel.load(Ordering::Relaxed) { return Ok(Outcome::Canceled); }
                                tokio::time::sleep(CONTROL_POLL).await;
                                last_activity = Instant::now();
                            }
                            if let Some(limit) = stall {
                                anyhow::ensure!(last_activity.elapsed() < limit, "stream stalled");
                            }
                        },
                        chunk = &mut next => break chunk?,
                    }
                }
            };
            if let Some(bytes) = chunk {
                file.write_all(&bytes).await?;
                received += bytes.len() as u64;
                last_activity = Instant::now();
                if last_progress.elapsed() >= PROGRESS_EVERY {
                    let _ = proxy.send_event(AppEvent::DownloadProgress {
                        id: id.to_owned(),
                        received,
                        total,
                    });
                    last_progress = last_activity;
                }
            } else {
                on_eof(received).await?;
                file.flush().await?;
                let _ = proxy.send_event(AppEvent::DownloadProgress {
                    id: id.to_owned(),
                    received,
                    total: Some(received),
                });
                return Ok::<_, anyhow::Error>(Outcome::Done);
            }
        }
    };
    transfer
        .await
        .unwrap_or_else(|_| Outcome::Failed(fail_reason.into()))
}

pub async fn run_media(
    mut response: MediaResponse,
    target: PathBuf,
    overwrite: bool,
    id: String,
    ctl: AccelControl,
    proxy: EventLoopProxy<AppEvent>,
) {
    let part = super::downloads::part_path(&target, &id);
    let total = response.total;
    let source = media_history_url(response.response.url().clone());
    let outcome = stream_to_part(
        &part,
        &source,
        &target,
        &id,
        total,
        &[],
        None,
        "media transfer interrupted",
        &ctl,
        &proxy,
        ChunkSource::Response(&mut response),
        |received| async move {
            anyhow::ensure!(
                received > 0 && total.is_none_or(|n| n == received),
                "incomplete media"
            );
            Ok(())
        },
    )
    .await;
    drop(response);
    finish(outcome, part, source, target, overwrite, id, proxy).await;
}

pub(super) async fn finish(
    outcome: Outcome,
    part: PathBuf,
    source: String,
    target: PathBuf,
    overwrite: bool,
    id: String,
    proxy: EventLoopProxy<AppEvent>,
) {
    let mut path = None;
    let mut review = None;
    let mut canceled = false;
    let outcome = match outcome {
        Outcome::Done => {
            mark_from_web(&part, &source);
            let from = part.clone();
            let moved = tokio::task::spawn_blocking(move || {
                super::downloads::settle(&from, &target, overwrite)
            })
            .await;
            match moved {
                Ok(Ok(super::downloads::Settled::Saved(done))) => {
                    path = Some(done.to_string_lossy().to_string());
                    Ok(())
                }
                Ok(Ok(super::downloads::Settled::Review)) => {
                    review = Some(overwrite);
                    Ok(())
                }
                Ok(Err(e)) => Err(e.to_string()),
                Err(e) => Err(e.to_string()),
            }
        }
        Outcome::Canceled => {
            canceled = true;
            Err("canceled".to_string())
        }
        Outcome::Failed(reason) => Err(reason),
    };
    if let Err(reason) = &outcome {
        if !canceled {
            tracing::warn!(target: "ventus::dl", id = %id, reason = %reason, "accelerated download failed");
        }
        let _ = tokio::fs::remove_file(&part).await;
    }
    let _ = proxy.send_event(AppEvent::DownloadDone {
        id,
        success: outcome.is_ok(),
        canceled,
        path,
        review,
    });
}

#[cfg(any(windows, test))]
fn zone_identifier_body(raw: &str) -> String {
    let host: String = url::Url::parse(raw)
        .map(media_history_url)
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    if host.is_empty() {
        "[ZoneTransfer]\r\nZoneId=3\r\n".to_string()
    } else {
        format!("[ZoneTransfer]\r\nZoneId=3\r\nHostUrl={host}\r\n")
    }
}

/// Chromium tags its downloads so Windows warns before running them. Files written here need
/// the same tag.
fn mark_from_web(path: &Path, url: &str) {
    #[cfg(windows)]
    {
        let mut stream = path.as_os_str().to_os_string();
        stream.push(":Zone.Identifier");
        let _ = std::fs::write(stream, zone_identifier_body(url));
    }
    #[cfg(not(windows))]
    let _ = (path, url);
}

async fn fetch(request: Request, ctl: AccelControl, progress: impl Fn(u64, u64)) -> Outcome {
    let total = request.probe.total;
    let file = match tokio::fs::File::create(&request.part).await {
        Ok(f) => f,
        Err(e) => return Outcome::Failed(e.to_string()),
    };
    // Reserves the space now, so a full disk fails at the start instead of at the end.
    if let Err(e) = file.set_len(total).await {
        return Outcome::Failed(e.to_string());
    }

    let pieces = split(total);
    let workers = pieces.len().min(MAX_WORKERS);
    let initial_url = request.probe.final_url.clone();
    let job = Arc::new(Job {
        url: request.url,
        resolved: Mutex::new(initial_url),
        probe: request.probe,
        ua: request.ua,
        referer: request.referer,
        path: request.part,
        queue: Mutex::new(Queue { pieces, workers }),
        received: AtomicU64::new(0),
        last_progress: Mutex::new(Instant::now()),
        ctl,
    });
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..workers {
        tasks.spawn(worker(Arc::clone(&job)));
    }

    let mut tick = tokio::time::interval(CONTROL_POLL);
    let mut reported = Instant::now();
    loop {
        tokio::select! {
            done = tasks.join_next() => {
                let failure = match done {
                    None => break,
                    Some(Ok(Ok(()))) => continue,
                    Some(Ok(Err(reason))) => reason,
                    Some(Err(e)) => e.to_string(),
                };
                tasks.shutdown().await;
                return Outcome::Failed(failure);
            }
            _ = tick.tick() => {
                // Checked here, not in the workers, so a silent server cannot block Cancel.
                if job.ctl.cancel.load(Ordering::Relaxed) {
                    tasks.shutdown().await;
                    return Outcome::Canceled;
                }
                if job.paused() {
                    job.touch();
                } else if reported.elapsed() >= PROGRESS_EVERY {
                    reported = Instant::now();
                    progress(job.received.load(Ordering::Relaxed), total);
                }
            }
        }
    }
    if job.ctl.cancel.load(Ordering::Relaxed) {
        return Outcome::Canceled;
    }
    let received = job.received.load(Ordering::Relaxed);
    if received != total {
        return Outcome::Failed(format!("incomplete: {received} of {total}"));
    }
    progress(total, total);
    // Commit written bytes before mark_from_web() and the rename into the final path.
    if let Err(e) = file.sync_data().await {
        return Outcome::Failed(e.to_string());
    }
    Outcome::Done
}

async fn worker(job: Arc<Job>) -> Result<(), String> {
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .open(&job.path)
        .await
        .map_err(|e| e.to_string())?;
    let mut fails = 0u32;
    while let Some((mut pos, end)) = job.next() {
        let mut refreshes = 0u32;
        let mut refresh_for: Option<String> = None;
        while pos < end {
            if job.paused() {
                tokio::time::sleep(CONTROL_POLL).await;
                continue;
            }
            let before = pos;
            let result = read_piece(&job, &mut file, &mut pos, end, refresh_for.as_deref()).await;
            if pos > before {
                fails = 0;
                refreshes = 0;
                refresh_for = None;
            }
            let reason = match result {
                Ok(()) => {
                    refresh_for = None;
                    continue;
                }
                Err(Fault::Fatal(reason)) => return Err(reason),
                Err(Fault::UrlExpired { expired, reason }) => {
                    if job.stalled() {
                        return Err(reason);
                    }
                    // Another worker already refreshed the signed redirect URL.
                    if job.resolved_url() != expired {
                        refresh_for = None;
                        continue;
                    }
                    if refreshes < 3 {
                        refreshes += 1;
                        refresh_for = Some(expired);
                        if refreshes > 1 {
                            tokio::time::sleep(Duration::from_millis(250 << (refreshes - 1))).await;
                        }
                        continue;
                    }
                    refresh_for = None;
                    if job.retire((pos, end)) {
                        tracing::debug!(target: "ventus::dl", reason = %reason, "download worker retired after url refresh limit");
                        return Ok(());
                    }
                    reason
                }
                Err(Fault::Refused(reason)) => {
                    let was_refreshing = refresh_for.take().is_some();
                    // Hosts often cap connections per visitor. Carry on with fewer.
                    if job.retire((pos, end)) {
                        tracing::debug!(target: "ventus::dl", reason = %reason, "download worker retired");
                        return Ok(());
                    }
                    if was_refreshing {
                        if refreshes >= 3 {
                            return Err(reason);
                        }
                        continue;
                    }
                    reason
                }
                Err(Fault::Dropped(reason)) => {
                    let cur = job.resolved_url();
                    refresh_for = if refresh_for.is_none() && cur != job.url {
                        Some(cur)
                    } else {
                        None
                    };
                    reason
                }
            };
            if pos >= end {
                break;
            }
            if job.stalled() {
                return Err(reason);
            }
            fails += 1;
            tokio::time::sleep(Duration::from_millis(250 << fails.min(5))).await;
        }
    }
    Ok(())
}

enum Fault {
    Refused(String),
    Dropped(String),
    Fatal(String),
    UrlExpired { expired: String, reason: String },
}

fn response_validator_matches(resp: &reqwest::Response, expected: &Validator) -> bool {
    let (name, want) = match expected {
        Validator::Etag(tag) => (reqwest::header::ETAG, tag),
        Validator::LastModified(date) => (reqwest::header::LAST_MODIFIED, date),
    };
    resp.headers()
        .get(name)
        .is_none_or(|v| v.as_bytes().trim_ascii() == want.as_bytes())
}

async fn read_piece(
    job: &Job,
    file: &mut tokio::fs::File,
    pos: &mut u64,
    end: u64,
    refresh_for: Option<&str>,
) -> Result<(), Fault> {
    use futures_util::StreamExt;

    let disk = |e: std::io::Error| Fault::Fatal(e.to_string());
    // Signed redirect targets expire, so a failing one is refreshed from the original link and
    // persisted for every worker once a new redirect succeeds.
    let current = job.resolved_url();
    let refreshing = refresh_for.is_some_and(|expired| current == expired && expired != job.url);
    let url = if refreshing { &job.url } else { &current };
    let mut req = client()
        .get(url)
        .header("User-Agent", &job.ua)
        .header("Accept-Encoding", "identity")
        .header("Range", format!("bytes={}-{}", *pos, end - 1));
    match &job.probe.validator {
        Validator::Etag(tag) => req = req.header("If-Match", tag),
        Validator::LastModified(date) => req = req.header("If-Unmodified-Since", date),
    }
    if !job.referer.is_empty() {
        req = req.header("Referer", &job.referer);
    }
    let resp = match tokio::time::timeout(READ_TIMEOUT, req.send()).await {
        Err(_) => return Err(Fault::Refused("server did not answer".into())),
        Ok(Err(e)) if e.is_redirect() => return Err(Fault::Fatal(e.to_string())),
        Ok(Err(e)) => return Err(Fault::Dropped(e.to_string())),
        Ok(Ok(resp)) => resp,
    };
    let status = resp.status().as_u16();
    if matches!(status, 200 | 412) {
        return Err(Fault::Fatal(format!(
            "file changed (server answered {status})"
        )));
    }
    if matches!(status, 301 | 302 | 303 | 307 | 308) {
        return Err(Fault::Fatal(format!(
            "redirect rejected (server answered {status})"
        )));
    }
    if matches!(status, 401 | 403 | 410) && !refreshing && current != job.url {
        return Err(Fault::UrlExpired {
            expired: current,
            reason: format!("server answered {status}"),
        });
    }
    if status != 206 || is_encoded(&resp) {
        return Err(Fault::Refused(format!("server answered {status}")));
    }
    if !response_validator_matches(&resp, &job.probe.validator) {
        return Err(Fault::Fatal("file changed (validator mismatch)".into()));
    }
    match content_range(&resp) {
        Some((_, _, total)) if total != job.probe.total => {
            return Err(Fault::Fatal("file changed (size mismatch)".into()));
        }
        Some((start, _, _)) if start == *pos => {}
        _ => return Err(Fault::Refused("server returned the wrong range".into())),
    }
    if refreshing {
        if let Some(expired) = refresh_for {
            job.update_url(expired, resp.url().to_string());
        }
    }
    file.seek(std::io::SeekFrom::Start(*pos))
        .await
        .map_err(disk)?;
    let mut stream = resp.bytes_stream();
    let mut dropped = None;
    while *pos < end && !job.paused() {
        match tokio::time::timeout(READ_TIMEOUT, stream.next()).await {
            Ok(Some(Ok(bytes))) => {
                let want = (end - *pos).min(bytes.len() as u64) as usize;
                file.write_all(&bytes[..want]).await.map_err(disk)?;
                *pos += want as u64;
                job.received.fetch_add(want as u64, Ordering::Relaxed);
                job.touch();
            }
            Ok(Some(Err(e))) => dropped = Some(e.to_string()),
            Ok(None) => dropped = Some("connection closed early".into()),
            Err(_) => dropped = Some("connection stalled".into()),
        }
        if dropped.is_some() {
            break;
        }
    }
    // tokio reports a failed write on the next call, so the flush decides whether it is safe.
    file.flush().await.map_err(disk)?;
    match dropped {
        Some(reason) => Err(Fault::Dropped(reason)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const SIZE: usize = 6 * 1024 * 1024 + 123;

    #[test]
    fn media_names_use_response_types_and_ignore_query_strings() {
        let url = url::Url::parse("https://example.test/videos/clip.exe?key=private").unwrap();
        assert_eq!(
            media_history_url(url.clone()),
            "https://example.test/videos/clip.exe"
        );
        assert_eq!(
            media_filename(&url, "Video/MP4; codecs=avc1").as_deref(),
            Some("clip.mp4")
        );
        for mime in [
            "text/html",
            "application/octet-stream",
            "application/dash+xml",
            "audio/x-mpegurl",
        ] {
            assert!(media_filename(&url, mime).is_none());
        }
        let url = url::Url::parse("https://example.test/NUL.mp3").unwrap();
        assert_eq!(
            media_filename(&url, "audio/mpeg").as_deref(),
            Some("media.mp3")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn open_media_rejects_local_ips_unless_allowed() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = url::Url::parse(&format!(
            "http://{}/clip.mp4",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: 4\r\nConnection: close\r\n\r\nTEST",
                    )
                    .await;
            }
        });
        assert!(open_media_with_origin(url.clone(), false, "ua", None)
            .await
            .is_none());
        let (_, name) = open_media_with_origin(url, true, "ua", None)
            .await
            .expect("same-host local allowed");
        assert_eq!(name, "clip.mp4");
    }

    #[tokio::test]
    async fn media_follows_redirect_and_checks_every_range() {
        for changed in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = url::Url::parse(&format!(
                "http://{}/redirect",
                listener.local_addr().unwrap()
            ))
            .unwrap();
            let server = tokio::spawn(async move {
                for i in 0..3 {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut buf = [0; 2048];
                    let n = socket.read(&mut buf).await.unwrap();
                    let request = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                    let message = if i == 0 {
                        "HTTP/1.1 302 Found\r\nLocation: /video\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    } else {
                        assert!(request.starts_with("get /video "));
                        if i == 2 {
                            assert!(request.contains("range: bytes=4-"));
                            assert!(request.contains("if-range: \"original\""));
                        }
                        let (range, data) = if i == 1 {
                            ("0-3", "ABCD")
                        } else {
                            ("4-7", "EFGH")
                        };
                        let tag = if i == 2 && changed { "new" } else { "original" };
                        format!("HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nETag: \"{tag}\"\r\nContent-Length: 4\r\nContent-Range: bytes {range}/8\r\nConnection: close\r\n\r\n{data}")
                    };
                    socket.write_all(message.as_bytes()).await.unwrap();
                }
            });
            let (mut body, _) = open_media_with_origin(url, true, "ua", None).await.unwrap();
            assert_eq!(body.total, Some(8));
            let mut bytes = vec![];
            let result = loop {
                match body.next().await {
                    Ok(Some(data)) => bytes.extend_from_slice(&data),
                    end => break end,
                }
            };
            assert_eq!(result.is_err(), changed);
            assert_eq!(
                bytes,
                if changed {
                    &b"ABCD"[..]
                } else {
                    &b"ABCDEFGH"[..]
                }
            );
            server.await.unwrap();
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Server {
        Good,
        OneConnection,
        SilentAfterOne,
        DropsMidway,
        IgnoresRange,
        WrongRange,
        Slow,
        Dead,
    }

    fn byte(i: usize) -> u8 {
        (i.wrapping_mul(2_654_435_761) >> 11) as u8
    }

    async fn serve(kind: Server) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/file.bin", listener.local_addr().unwrap());
        let live = Arc::new(AtomicUsize::new(0));
        let hits = Arc::new(AtomicUsize::new(0));
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (live, hits) = (Arc::clone(&live), Arc::clone(&hits));
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).to_lowercase();
                    let Some(range) = head.split("range: bytes=").nth(1) else {
                        return;
                    };
                    let (a, b) = range.lines().next().unwrap().split_once('-').unwrap();
                    let (mut a, b): (usize, usize) = (a.parse().unwrap(), b.parse().unwrap());
                    let probe = b == 0;
                    let busy = !probe && live.fetch_add(1, Ordering::SeqCst) > 0;
                    let hit = hits.fetch_add(1, Ordering::SeqCst);
                    let refuse = match kind {
                        Server::OneConnection => busy,
                        Server::Dead => !probe,
                        _ => false,
                    };
                    if kind == Server::SilentAfterOne && busy {
                        live.fetch_sub(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        return;
                    } else if refuse {
                        let _ = sock
                            .write_all(b"HTTP/1.1 503 Busy\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                    } else if kind == Server::IgnoresRange && !probe {
                        let _ = sock
                            .write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {SIZE}\r\nConnection: close\r\n\r\n").as_bytes())
                            .await;
                    } else {
                        let len = b - a + 1;
                        if kind == Server::WrongRange && !probe {
                            a = 7;
                        }
                        let _ = sock
                            .write_all(format!("HTTP/1.1 206 Partial\r\nContent-Range: bytes {a}-{}/{SIZE}\r\nContent-Length: {len}\r\nETag: \"x\"\r\nConnection: close\r\n\r\n", a + len - 1).as_bytes())
                            .await;
                        let cut = kind == Server::DropsMidway && hit % 2 == 1;
                        let body: Vec<u8> =
                            (a..a + if cut { len / 3 } else { len }).map(byte).collect();
                        for chunk in body.chunks(64 * 1024) {
                            if sock.write_all(chunk).await.is_err() {
                                break;
                            }
                            if kind == Server::Slow {
                                tokio::time::sleep(Duration::from_millis(100)).await;
                            }
                        }
                    }
                    if !probe {
                        live.fetch_sub(1, Ordering::SeqCst);
                    }
                });
            }
        });
        url
    }

    async fn request(kind: Server) -> Request {
        let url = serve(kind).await;
        let probe = probe(&url, "ua", "", SIZE as u64).await.expect("probe");
        let part = std::env::temp_dir().join(format!("ventus-dl-{}.part", uuid::Uuid::new_v4()));
        Request {
            url,
            probe,
            ua: "ua".into(),
            referer: String::new(),
            part,
        }
    }

    async fn download_url(url: String) -> (Outcome, Duration) {
        let probe = probe(&url, "ua", "", SIZE as u64).await.expect("probe");
        let part = std::env::temp_dir().join(format!("ventus-dl-{}.part", uuid::Uuid::new_v4()));
        let t0 = Instant::now();
        let outcome = fetch(
            Request {
                url,
                probe,
                ua: "ua".into(),
                referer: String::new(),
                part: part.clone(),
            },
            AccelControl::new(),
            |_, _| {},
        )
        .await;
        let elapsed = t0.elapsed();
        if outcome == Outcome::Done {
            let data = std::fs::read(&part).unwrap();
            assert_eq!(data.len(), SIZE);
            assert!(data.iter().enumerate().all(|(i, b)| *b == byte(i)));
        }
        let _ = std::fs::remove_file(&part);
        (outcome, elapsed)
    }

    async fn download(kind: Server) -> Outcome {
        let url = serve(kind).await;
        download_url(url).await.0
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn normal_server_is_byte_exact() {
        assert_eq!(download(Server::Good).await, Outcome::Done);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn one_connection_host_finishes_with_fewer_workers() {
        assert_eq!(download(Server::OneConnection).await, Outcome::Done);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn silent_connections_do_not_hang_the_download() {
        assert_eq!(download(Server::SilentAfterOne).await, Outcome::Done);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn dropped_connections_resume_where_they_stopped() {
        assert_eq!(download(Server::DropsMidway).await, Outcome::Done);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn bad_ranges_fail_instead_of_corrupting() {
        for kind in [Server::IgnoresRange, Server::WrongRange, Server::Dead] {
            assert!(matches!(download(kind).await, Outcome::Failed(_)));
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cancel_works_while_the_server_is_silent() {
        let request = request(Server::SilentAfterOne).await;
        let part = request.part.clone();
        let ctl = AccelControl::new();
        let cancel = Arc::clone(&ctl.cancel);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            cancel.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let outcome = fetch(request, ctl, |_, _| {}).await;
        assert!(outcome == Outcome::Canceled || outcome == Outcome::Done);
        assert!(started.elapsed() < Duration::from_secs(1));
        let _ = std::fs::remove_file(part);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pause_stops_bytes_and_resume_finishes() {
        let request = request(Server::Slow).await;
        let part = request.part.clone();
        let ctl = AccelControl::new();
        let seen = Arc::new(AtomicU64::new(0));
        let (seen_cb, paused) = (Arc::clone(&seen), Arc::clone(&ctl.paused));
        let task = tokio::spawn(fetch(request, ctl, move |n, _| {
            seen_cb.store(n, Ordering::Relaxed)
        }));
        tokio::time::sleep(Duration::from_millis(600)).await;
        paused.store(true, Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let at_pause = seen.load(Ordering::Relaxed);
        // Longer than GIVE_UP_AFTER: waiting on the user is not a stall.
        tokio::time::sleep(Duration::from_millis(3500)).await;
        assert_eq!(seen.load(Ordering::Relaxed), at_pause);
        paused.store(false, Ordering::Relaxed);
        assert_eq!(task.await.unwrap(), Outcome::Done);
        let data = std::fs::read(&part).unwrap();
        assert!(data.iter().enumerate().all(|(i, b)| *b == byte(i)));
        let _ = std::fs::remove_file(part);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn probe_rejects_a_different_file() {
        let url = serve(Server::Good).await;
        assert!(probe(&url, "ua", "", SIZE as u64 + 1).await.is_none());
    }

    #[test]
    fn pieces_cover_the_file_once_in_order() {
        for total in [1, MIN_PIECE, SIZE as u64, 30 << 30] {
            let pieces = split(total);
            let mut next = 0;
            for (start, end) in &pieces {
                assert_eq!(*start, next);
                assert!(end > start);
                next = *end;
            }
            assert_eq!(next, total);
        }
    }

    async fn serve_custom(
        handler: impl Fn(String, usize, usize, String) -> (String, Vec<u8>) + Send + Sync + 'static,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}/file.bin");
        let handler = Arc::new(handler);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let head = String::from_utf8_lossy(&buf[..n]).to_string();
                    let lower = head.to_lowercase();
                    let path = head
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/")
                        .to_string();
                    let (a, b) = lower
                        .split("range: bytes=")
                        .nth(1)
                        .and_then(|r| r.lines().next())
                        .and_then(|r| r.split_once('-'))
                        .map(|(a, b)| {
                            (a.trim().parse().unwrap_or(0), b.trim().parse().unwrap_or(0))
                        })
                        .unwrap_or((0, 0));
                    let (headers, body) = handler(path, a, b, lower);
                    let _ = sock.write_all(headers.as_bytes()).await;
                    for chunk in body.chunks(64 * 1024) {
                        if sock.write_all(chunk).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        url
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn probe_requires_strong_etag_or_last_modified() {
        let cases = [
            ("", false),
            ("ETag: W/\"weak\"\r\n", false),
            ("ETag: *\r\n", false),
            ("ETag: unquoted\r\n", false),
            ("Last-Modified: Wed, 21 Oct 2015 07:28:00 GMT\r\n", true),
            ("ETag: \"strong\"\r\n", true),
        ];
        for (extra_header, expected_some) in cases {
            let url = serve_custom(move |_, a, b, _| {
                let len = b - a + 1;
                (
                    format!(
                        "HTTP/1.1 206 Partial\r\nContent-Range: bytes {a}-{b}/{SIZE}\r\nContent-Length: {len}\r\n{extra_header}Connection: close\r\n\r\n"
                    ),
                    vec![0u8; len],
                )
            })
            .await;
            assert_eq!(
                probe(&url, "ua", "", SIZE as u64).await.is_some(),
                expected_some,
                "header: {extra_header:?}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn changed_file_and_200_fail_fast_with_conditional_headers() {
        let lm = "Wed, 21 Oct 2015 07:28:00 GMT";
        let lm2 = "Thu, 22 Oct 2015 07:28:00 GMT";

        // 1. 412 Precondition Failed when worker sends If-Match
        let saw_if_match = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&saw_if_match);
        let url_412 = serve_custom(move |_, _a, b, lower| {
            if b == 0 {
                return (
                    format!("HTTP/1.1 206 Partial\r\nContent-Range: bytes 0-0/{SIZE}\r\nContent-Length: 1\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n"),
                    vec![0],
                );
            }
            if lower.contains("if-match: \"v1\"") {
                flag.store(true, Ordering::SeqCst);
            }
            (
                "HTTP/1.1 412 Precondition Failed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
                vec![],
            )
        })
        .await;
        let (outcome, elapsed) = download_url(url_412).await;
        assert!(matches!(outcome, Outcome::Failed(_)));
        assert!(saw_if_match.load(Ordering::SeqCst), "must send If-Match");
        assert!(elapsed < Duration::from_secs(2), "412 must fail fast");

        // 2. 206 with mismatched ETag, mismatched Last-Modified, or changed total size
        let lm_p = format!("Last-Modified: {lm}");
        let lm_w = format!("Last-Modified: {lm2}");
        for (probe_hdr, worker_hdr, total) in [
            ("ETag: \"v1\"", "ETag: \"v2\"", SIZE),
            (lm_p.as_str(), lm_w.as_str(), SIZE),
            ("ETag: \"v1\"", "ETag: \"v1\"", SIZE + 10),
        ] {
            let (p_hdr, w_hdr) = (probe_hdr.to_string(), worker_hdr.to_string());
            let url = serve_custom(move |_, a, b, _| {
                let len = b - a + 1;
                let (hdr, tot) = if b == 0 { (&p_hdr, SIZE) } else { (&w_hdr, total) };
                (
                    format!("HTTP/1.1 206 Partial\r\nContent-Range: bytes {a}-{b}/{tot}\r\nContent-Length: {len}\r\n{hdr}\r\nConnection: close\r\n\r\n"),
                    (a..a + len).map(byte).collect(),
                )
            })
            .await;
            let (outcome, elapsed) = download_url(url).await;
            assert!(
                matches!(outcome, Outcome::Failed(_)),
                "{worker_hdr} / {total}"
            );
            assert!(
                elapsed < Duration::from_secs(2),
                "mismatch must fail fast: {worker_hdr}"
            );
        }

        // 3. 200 OK fails fast (does not wait GIVE_UP_AFTER)
        let (outcome, elapsed) = download_url(serve(Server::IgnoresRange).await).await;
        assert!(matches!(outcome, Outcome::Failed(_)));
        assert!(elapsed < Duration::from_secs(2), "200 OK must fail fast");

        // 4. Last-Modified sends If-Unmodified-Since
        let saw_ius = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&saw_ius);
        let url_lm = serve_custom(move |_, a, b, lower| {
            let len = b - a + 1;
            if b > 0 && lower.contains(&format!("if-unmodified-since: {}", lm.to_lowercase())) {
                flag.store(true, Ordering::SeqCst);
            }
            (
                format!("HTTP/1.1 206 Partial\r\nContent-Range: bytes {a}-{b}/{SIZE}\r\nContent-Length: {len}\r\nLast-Modified: {lm}\r\nConnection: close\r\n\r\n"),
                (a..a + len).map(byte).collect(),
            )
        })
        .await;
        let (outcome, _) = download_url(url_lm).await;
        assert_eq!(outcome, Outcome::Done);
        assert!(
            saw_ius.load(Ordering::SeqCst),
            "must send If-Unmodified-Since"
        );

        // 5. Unfollowable non-HTTP redirect and policy-rejected redirect loop both fail fast
        let url_file_redir = serve_custom(|_, _a, b, _| {
            if b == 0 {
                return (
                    format!("HTTP/1.1 206 Partial\r\nContent-Range: bytes 0-0/{SIZE}\r\nContent-Length: 1\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n"),
                    vec![0],
                );
            }
            (
                "HTTP/1.1 302 Found\r\nLocation: file:///C:/Windows/win.ini\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
                vec![],
            )
        })
        .await;
        let (outcome, elapsed) = download_url(url_file_redir).await;
        assert!(matches!(outcome, Outcome::Failed(_)));
        assert!(
            elapsed < Duration::from_secs(2),
            "file redirect must fail fast: {outcome:?} in {elapsed:?}"
        );

        let url_loop = serve_custom(|path, _a, b, _| {
            if b == 0 {
                return (
                    format!("HTTP/1.1 206 Partial\r\nContent-Range: bytes 0-0/{SIZE}\r\nContent-Length: 1\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n"),
                    vec![0],
                );
            }
            (
                format!("HTTP/1.1 302 Found\r\nLocation: {path}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
                vec![],
            )
        })
        .await;
        let (outcome, elapsed) = download_url(url_loop).await;
        assert!(matches!(outcome, Outcome::Failed(_)));
        assert!(
            elapsed < Duration::from_secs(2),
            "redirect loop must fail fast: {outcome:?} in {elapsed:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn expired_signed_url_refreshes_and_caps_dead_origin() {
        for expired_status in [401, 403, 410] {
            let probed = Arc::new(AtomicBool::new(false));
            let origin_hits = Arc::new(AtomicUsize::new(0));
            let v1_hits = Arc::new(AtomicUsize::new(0));
            let v2_hits = Arc::new(AtomicUsize::new(0));
            let (probed_c, orig_c, v1_c, v2_c) = (
                Arc::clone(&probed),
                Arc::clone(&origin_hits),
                Arc::clone(&v1_hits),
                Arc::clone(&v2_hits),
            );
            let origin = serve_custom(move |path, a, b, _| {
                if path == "/file.bin" {
                    orig_c.fetch_add(1, Ordering::SeqCst);
                    let target = if !probed_c.swap(true, Ordering::SeqCst) {
                        "/v1"
                    } else {
                        "/v2"
                    };
                    return (
                        format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
                        vec![],
                    );
                }
                if path == "/v1" {
                    if b == 0 {
                        return (
                            format!("HTTP/1.1 206 Partial\r\nContent-Range: bytes 0-0/{SIZE}\r\nContent-Length: 1\r\nETag: \"same\"\r\nConnection: close\r\n\r\n"),
                            vec![0],
                        );
                    }
                    v1_c.fetch_add(1, Ordering::SeqCst);
                    return (
                        format!("HTTP/1.1 {expired_status} Expired\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
                        vec![],
                    );
                }
                let len = b - a + 1;
                v2_c.fetch_add(1, Ordering::SeqCst);
                (
                    format!("HTTP/1.1 206 Partial\r\nContent-Range: bytes {a}-{b}/{SIZE}\r\nContent-Length: {len}\r\nETag: \"same\"\r\nConnection: close\r\n\r\n"),
                    (a..a + len).map(byte).collect(),
                )
            })
            .await;
            let (outcome, _) = download_url(origin).await;
            assert_eq!(outcome, Outcome::Done, "status {expired_status}");
            assert!(v2_hits.load(Ordering::SeqCst) >= 2);
            assert!(v1_hits.load(Ordering::SeqCst) <= MAX_WORKERS);
            // 1 probe hit + at most MAX_WORKERS concurrent first-wave refreshes (never per piece).
            assert!(
                origin_hits.load(Ordering::SeqCst) <= 1 + MAX_WORKERS,
                "origin refreshed too many times for {expired_status}: {}",
                origin_hits.load(Ordering::SeqCst)
            );
        }

        // CAS check: a stale loser must not overwrite the winning worker's refreshed URL.
        let job = Job {
            url: "https://example.com/file".into(),
            resolved: Mutex::new("https://cdn.example.com/v1".into()),
            probe: ProbeResult {
                final_url: "https://cdn.example.com/v1".into(),
                total: SIZE as u64,
                validator: Validator::Etag("\"x\"".into()),
            },
            ua: "ua".into(),
            referer: String::new(),
            path: PathBuf::new(),
            queue: Mutex::new(Queue {
                pieces: VecDeque::new(),
                workers: 1,
            }),
            received: AtomicU64::new(0),
            last_progress: Mutex::new(Instant::now()),
            ctl: AccelControl::new(),
        };
        job.update_url(
            "https://cdn.example.com/v1",
            "https://cdn.example.com/v2".into(),
        );
        job.update_url(
            "https://cdn.example.com/v1",
            "https://cdn.example.com/v3".into(),
        );
        assert_eq!(job.resolved_url(), "https://cdn.example.com/v2");

        // Dead origin after initial probe hits the refresh cap and fails without stalling.
        let probed = Arc::new(AtomicBool::new(false));
        let origin_hits = Arc::new(AtomicUsize::new(0));
        let (probed_c, orig_c) = (Arc::clone(&probed), Arc::clone(&origin_hits));
        let dead_origin = serve_custom(move |path, _a, b, _| {
            if path == "/file.bin" {
                if !probed_c.swap(true, Ordering::SeqCst) {
                    return (
                        "HTTP/1.1 302 Found\r\nLocation: /v1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
                        vec![],
                    );
                }
                orig_c.fetch_add(1, Ordering::SeqCst);
                return (
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
                    vec![],
                );
            }
            if b == 0 {
                return (
                    format!("HTTP/1.1 206 Partial\r\nContent-Range: bytes 0-0/{SIZE}\r\nContent-Length: 1\r\nETag: \"same\"\r\nConnection: close\r\n\r\n"),
                    vec![0],
                );
            }
            (
                "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
                vec![],
            )
        })
        .await;
        let (outcome, elapsed) = download_url(dead_origin).await;
        assert!(matches!(outcome, Outcome::Failed(_)));
        assert!(
            elapsed < GIVE_UP_AFTER,
            "dead origin should fail via refresh cap: {outcome:?} in {elapsed:?}"
        );
        assert!(origin_hits.load(Ordering::SeqCst) >= 3);
    }

    #[test]
    fn zone_identifier_and_redirect_guard() {
        assert_eq!(
            zone_identifier_body("https://user:pass@example.com/a.exe?token=secret#frag"),
            "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://example.com/a.exe\r\n"
        );
        assert_eq!(
            zone_identifier_body("not a url?secret=1"),
            "[ZoneTransfer]\r\nZoneId=3\r\n"
        );
        let https = url::Url::parse("https://example.com/file.bin").unwrap();
        let http = url::Url::parse("http://example.com/file.bin").unwrap();
        let local_ip = url::Url::parse("http://127.0.0.1:8080/secret").unwrap();
        let localhost = url::Url::parse("https://localhost:8080/secret").unwrap();
        let sub_local = url::Url::parse("https://app.localhost/secret").unwrap();
        let intranet = url::Url::parse("https://intranet/secret").unwrap();
        let file_url = url::Url::parse("file:///C:/Windows/win.ini").unwrap();
        let https_other = url::Url::parse("https://cdn.example.net/file.bin").unwrap();
        let local_origin = url::Url::parse("http://127.0.0.1:9000/start").unwrap();
        let local_next = url::Url::parse("http://127.0.0.1:9000/v2").unwrap();
        for blocked in [
            &http, &local_ip, &localhost, &sub_local, &intranet, &file_url,
        ] {
            assert!(redirect_blocked(&[https.clone()], blocked), "{blocked}");
        }
        assert!(!redirect_blocked(&[https], &https_other));
        assert!(!redirect_blocked(&[local_origin], &local_next));
    }
}
