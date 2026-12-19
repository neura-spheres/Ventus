use std::collections::HashMap;
use std::io::Cursor;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use crate::ui::events::AppEvent;

const MAX_TEXT_CHARS: usize = 256;
const MAX_URL_CHARS: usize = 2048;
const MAX_ARTWORK_BYTES: usize = 1_500_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaPlaybackState {
    None,
    Playing,
    Paused,
}

impl MediaPlaybackState {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "none" => Some(Self::None),
            "playing" => Some(Self::Playing),
            "paused" => Some(Self::Paused),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaSessionUpdate {
    pub tab_id: String,
    pub state: MediaPlaybackState,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub artwork: String,
    pub can_next: bool,
    pub can_prev: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SmtcSnapshot {
    tab_id: String,
    playing: bool,
    title: String,
    artist: String,
    album: String,
    artwork: String,
    can_next: bool,
    can_prev: bool,
}

#[derive(Default)]
struct SmtcState {
    sessions: HashMap<String, SmtcSnapshot>,
    order: Vec<String>,
    active: Option<SmtcSnapshot>,
}

enum StateDecision {
    Ignore,
    Clear,
    Apply {
        snapshot: SmtcSnapshot,
        artwork_changed: bool,
    },
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    match trimmed.char_indices().nth(max_chars) {
        Some((idx, _)) => trimmed[..idx].to_string(),
        None => trimmed.to_string(),
    }
}

impl SmtcState {
    fn decide(&mut self, update: MediaSessionUpdate) -> StateDecision {
        if update.state == MediaPlaybackState::None {
            return self.remove_tab(&update.tab_id);
        }
        let playing = update.state == MediaPlaybackState::Playing;
        let raw_title = truncate_chars(&update.title, MAX_TEXT_CHARS);
        let snapshot = SmtcSnapshot {
            tab_id: update.tab_id.clone(),
            playing,
            title: if raw_title.is_empty() {
                "Ventus".to_string()
            } else {
                raw_title
            },
            artist: truncate_chars(&update.artist, MAX_TEXT_CHARS),
            album: truncate_chars(&update.album, MAX_TEXT_CHARS),
            artwork: truncate_chars(&update.artwork, MAX_URL_CHARS),
            can_next: update.can_next,
            can_prev: update.can_prev,
        };
        self.sessions.insert(update.tab_id.clone(), snapshot);
        if playing || !self.order.iter().any(|id| id == &update.tab_id) {
            self.order.retain(|id| id != &update.tab_id);
            self.order.push(update.tab_id);
        }
        self.reconcile()
    }

    fn remove_tab(&mut self, tab_id: &str) -> StateDecision {
        self.sessions.remove(tab_id);
        self.order.retain(|id| id != tab_id);
        self.reconcile()
    }

    fn pick_active(&self) -> Option<SmtcSnapshot> {
        if let Some(id) = self
            .order
            .iter()
            .rev()
            .find(|id| self.sessions.get(*id).is_some_and(|s| s.playing))
        {
            return self.sessions.get(id).cloned();
        }
        if let Some(prev) = &self.active {
            if let Some(cur) = self.sessions.get(&prev.tab_id) {
                return Some(cur.clone());
            }
        }
        self.order
            .iter()
            .rev()
            .find_map(|id| self.sessions.get(id).cloned())
    }

    fn reconcile(&mut self) -> StateDecision {
        let next = self.pick_active();
        if next == self.active {
            return StateDecision::Ignore;
        }
        match next {
            None => {
                self.active = None;
                StateDecision::Clear
            }
            Some(snapshot) => {
                let artwork_changed = self
                    .active
                    .as_ref()
                    .map(|prev| prev.artwork != snapshot.artwork)
                    .unwrap_or(true);
                self.active = Some(snapshot.clone());
                StateDecision::Apply {
                    snapshot,
                    artwork_changed,
                }
            }
        }
    }

    fn reset(&mut self) {
        self.sessions.clear();
        self.order.clear();
        self.active = None;
    }
}

pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            let cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
            let this_net = octets[0] == 0;
            !v4.is_private()
                && !v4.is_loopback()
                && !v4.is_link_local()
                && !v4.is_broadcast()
                && !v4.is_documentation()
                && !v4.is_unspecified()
                && !v4.is_multicast()
                && !cgnat
                && !this_net
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_ip(IpAddr::V4(v4));
            }
            let seg = v6.segments();
            let unique_local = (seg[0] & 0xfe00) == 0xfc00;
            let link_local = (seg[0] & 0xffc0) == 0xfe80;
            let site_local = (seg[0] & 0xffc0) == 0xfec0;
            let documentation = seg[0] == 0x2001 && seg[1] == 0x0db8;
            !v6.is_loopback()
                && !v6.is_unspecified()
                && !v6.is_multicast()
                && !unique_local
                && !link_local
                && !site_local
                && !documentation
        }
    }
}

/// Fetch and sanitize SMTC artwork in Rust so Windows Shell/WinINet never hits
/// untrusted remote or local URLs outside Ventus's network guardrails.
pub async fn fetch_artwork_png(url: &str, https_only: bool, user_agent: &str) -> Option<Vec<u8>> {
    let parsed = url::Url::parse(url).ok()?;
    let scheme_ok = if https_only {
        parsed.scheme() == "https"
    } else {
        matches!(parsed.scheme(), "http" | "https")
    };
    if !scheme_ok || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str()?;
    let port = parsed.port_or_known_default()?;
    let host_unbracketed = host.trim_matches(['[', ']']);
    let resolved_addr = if let Ok(ip) = host_unbracketed.parse::<IpAddr>() {
        if !is_public_ip(ip) {
            return None;
        }
        SocketAddr::new(ip, port)
    } else {
        let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host_unbracketed, port))
            .await
            .ok()?
            .collect();
        if addrs.is_empty() || addrs.iter().any(|addr| !is_public_ip(addr.ip())) {
            return None;
        }
        addrs[0]
    };

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(user_agent)
        .resolve(host_unbracketed, resolved_addr)
        .build()
        .ok()?;
    let mut resp = client.get(parsed).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    if resp
        .content_length()
        .is_some_and(|len| len > MAX_ARTWORK_BYTES as u64)
    {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        if bytes.len().saturating_add(chunk.len()) > MAX_ARTWORK_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        return None;
    }
    let img = image::load_from_memory(&bytes).ok()?.thumbnail(256, 256);
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .ok()?;
    Some(out)
}

#[cfg(windows)]
mod imp {
    use super::SmtcSnapshot;
    use crate::ui::events::AppEvent;
    use tao::event_loop::EventLoopProxy;
    use windows::core::{HSTRING, PROPVARIANT};
    use windows::Foundation::{EventRegistrationToken, TypedEventHandler};
    use windows::Media::{
        MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControls,
        SystemMediaTransportControlsButton, SystemMediaTransportControlsButtonPressedEventArgs,
    };
    use windows::Storage::Streams::{
        DataWriter, InMemoryRandomAccessStream, RandomAccessStreamReference,
    };
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
    use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;
    use windows::Win32::UI::Shell::PropertiesSystem::{
        IPropertyStore, SHGetPropertyStoreForWindow,
    };

    /// Bind the top-level Ventus HWND to the registered AUMID so Windows SMTC
    /// resolves the app name ("Ventus") and icon instead of showing "Unknown app".
    pub fn set_window_aumid(hwnd: isize, aumid: &str) {
        if hwnd == 0 || aumid.is_empty() {
            return;
        }
        unsafe {
            let Ok(store) = SHGetPropertyStoreForWindow::<_, IPropertyStore>(HWND(hwnd)) else {
                tracing::debug!(target: "ventus::media", "SHGetPropertyStoreForWindow failed");
                return;
            };
            let val = PROPVARIANT::from(aumid);
            if let Err(e) = store.SetValue(&PKEY_AppUserModel_ID, &val) {
                tracing::debug!(target: "ventus::media", error = %e, "SetValue PKEY_AppUserModel_ID failed");
            }
        }
    }

    pub struct SmtcBackend {
        smtc: SystemMediaTransportControls,
        button_token: EventRegistrationToken,
    }

    impl Drop for SmtcBackend {
        fn drop(&mut self) {
            let _ = self.smtc.RemoveButtonPressed(self.button_token);
            self.clear();
        }
    }

    impl SmtcBackend {
        pub fn new(hwnd: isize, proxy: EventLoopProxy<AppEvent>) -> Option<Self> {
            if hwnd == 0 {
                return None;
            }
            let interop = windows::core::factory::<
                SystemMediaTransportControls,
                ISystemMediaTransportControlsInterop,
            >()
            .map_err(|e| {
                tracing::warn!(target: "ventus::media", error = %e, "SMTC interop factory failed");
                e
            })
            .ok()?;
            let smtc: SystemMediaTransportControls = unsafe { interop.GetForWindow(HWND(hwnd)) }
                .map_err(|e| {
                    tracing::warn!(target: "ventus::media", error = %e, "SMTC GetForWindow failed");
                    e
                })
                .ok()?;

            let _ = smtc.SetIsEnabled(false);
            let button_token = smtc
                .ButtonPressed(&TypedEventHandler::<
                    SystemMediaTransportControls,
                    SystemMediaTransportControlsButtonPressedEventArgs,
                >::new(move |_, args| {
                    let Some(args) = args.as_ref() else {
                        return Ok(());
                    };
                    let Ok(btn) = args.Button() else {
                        return Ok(());
                    };
                    let action = match btn {
                        SystemMediaTransportControlsButton::Play => Some("play"),
                        SystemMediaTransportControlsButton::Pause => Some("pause"),
                        SystemMediaTransportControlsButton::Next => Some("nexttrack"),
                        SystemMediaTransportControlsButton::Previous => Some("previoustrack"),
                        SystemMediaTransportControlsButton::Stop => Some("stop"),
                        _ => None,
                    };
                    if let Some(action) = action {
                        let _ = proxy.send_event(AppEvent::MediaKeyAction {
                            action: action.to_string(),
                        });
                    }
                    Ok(())
                }))
                .unwrap_or_default();

            Some(Self { smtc, button_token })
        }

        pub fn clear(&self) {
            let _ = self.smtc.SetPlaybackStatus(MediaPlaybackStatus::Closed);
            let _ = self.smtc.SetIsEnabled(false);
            if let Ok(updater) = self.smtc.DisplayUpdater() {
                let _ = updater.ClearAll();
                let _ = updater.Update();
            }
        }

        pub fn apply(&self, snap: &SmtcSnapshot, clear_thumbnail: bool) {
            let _ = self.smtc.SetIsEnabled(true);
            let _ = self.smtc.SetIsPlayEnabled(true);
            let _ = self.smtc.SetIsPauseEnabled(true);
            let _ = self.smtc.SetIsStopEnabled(true);
            let _ = self.smtc.SetIsNextEnabled(snap.can_next);
            let _ = self.smtc.SetIsPreviousEnabled(snap.can_prev);
            let _ = self.smtc.SetPlaybackStatus(if snap.playing {
                MediaPlaybackStatus::Playing
            } else {
                MediaPlaybackStatus::Paused
            });

            if let Ok(updater) = self.smtc.DisplayUpdater() {
                let _ = updater.SetType(MediaPlaybackType::Music);
                if let Ok(music) = updater.MusicProperties() {
                    let _ = music.SetTitle(&HSTRING::from(&snap.title));
                    let _ = music.SetArtist(&HSTRING::from(&snap.artist));
                    let _ = music.SetAlbumTitle(&HSTRING::from(&snap.album));
                }
                if clear_thumbnail {
                    let _ = updater.SetThumbnail(None);
                }
                let _ = updater.Update();
            }
        }

        pub fn apply_artwork_png(&self, png: Option<&[u8]>) {
            let Ok(updater) = self.smtc.DisplayUpdater() else {
                return;
            };
            let set_stream = png.and_then(|bytes| {
                let stream = InMemoryRandomAccessStream::new().ok()?;
                let out = stream.GetOutputStreamAt(0).ok()?;
                let writer = DataWriter::CreateDataWriter(&out).ok()?;
                writer.WriteBytes(bytes).ok()?;
                writer.StoreAsync().ok()?.get().ok()?;
                let _ = writer.DetachStream();
                stream.Seek(0).ok()?;
                RandomAccessStreamReference::CreateFromStream(&stream).ok()
            });
            match set_stream {
                Some(ref_stream) => {
                    let _ = updater.SetThumbnail(&ref_stream);
                }
                None => {
                    let _ = updater.SetThumbnail(None);
                }
            }
            let _ = updater.Update();
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::SmtcSnapshot;
    use crate::ui::events::AppEvent;
    use tao::event_loop::EventLoopProxy;

    pub fn set_window_aumid(_hwnd: isize, _aumid: &str) {}

    pub struct SmtcBackend;

    impl SmtcBackend {
        pub fn new(_hwnd: isize, _proxy: EventLoopProxy<AppEvent>) -> Option<Self> {
            Some(Self)
        }

        pub fn clear(&self) {}

        pub fn apply(&self, _snap: &SmtcSnapshot, _clear_thumbnail: bool) {}

        pub fn apply_artwork_png(&self, _png: Option<&[u8]>) {}
    }
}

pub use imp::set_window_aumid;

pub struct MediaControls {
    state: SmtcState,
    backend: imp::SmtcBackend,
}

impl MediaControls {
    pub fn new(hwnd: isize, proxy: tao::event_loop::EventLoopProxy<AppEvent>) -> Option<Self> {
        Some(Self {
            state: SmtcState::default(),
            backend: imp::SmtcBackend::new(hwnd, proxy)?,
        })
    }

    pub fn active_tab(&self) -> Option<&str> {
        self.state.active.as_ref().map(|s| s.tab_id.as_str())
    }

    /// Update SMTC state from a validated tab session update. Returns `Some((tab_id, url))`
    /// when artwork needs to be fetched and sanitized asynchronously.
    pub fn update(&mut self, update: MediaSessionUpdate) -> Option<(String, String)> {
        let decision = self.state.decide(update);
        self.apply_decision(decision)
    }

    pub fn apply_artwork(&mut self, tab_id: &str, url: &str, png: Option<&[u8]>) {
        if self
            .state
            .active
            .as_ref()
            .is_some_and(|s| s.tab_id == tab_id && s.artwork == url)
        {
            self.backend.apply_artwork_png(png);
        }
    }

    pub fn clear_tab(&mut self, tab_id: &str) -> Option<(String, String)> {
        let decision = self.state.remove_tab(tab_id);
        self.apply_decision(decision)
    }

    pub fn clear(&mut self) {
        if self.state.sessions.is_empty() && self.state.active.is_none() {
            return;
        }
        self.state.reset();
        self.backend.clear();
    }

    fn apply_decision(&self, decision: StateDecision) -> Option<(String, String)> {
        match decision {
            StateDecision::Ignore => None,
            StateDecision::Clear => {
                self.backend.clear();
                None
            }
            StateDecision::Apply {
                snapshot,
                artwork_changed,
            } => {
                let needs_fetch = artwork_changed
                    && (snapshot.artwork.starts_with("http://")
                        || snapshot.artwork.starts_with("https://"));
                self.backend.apply(&snapshot, artwork_changed);
                if needs_fetch {
                    Some((snapshot.tab_id, snapshot.artwork))
                } else {
                    None
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{is_public_ip, MediaPlaybackState, MediaSessionUpdate, SmtcState, StateDecision};
    use std::net::IpAddr;

    fn msg(
        tab_id: &str,
        state: MediaPlaybackState,
        title: &str,
        artwork: &str,
    ) -> MediaSessionUpdate {
        MediaSessionUpdate {
            tab_id: tab_id.to_string(),
            state,
            title: title.to_string(),
            artist: "Artist".to_string(),
            album: String::new(),
            artwork: artwork.to_string(),
            can_next: true,
            can_prev: false,
        }
    }

    #[test]
    fn paused_background_tab_does_not_steal_playing_or_paused_session() {
        let mut state = SmtcState::default();
        assert!(matches!(
            state.decide(msg("tab-1", MediaPlaybackState::Playing, "Song A", "")),
            StateDecision::Apply { .. }
        ));
        assert!(matches!(
            state.decide(msg("tab-2", MediaPlaybackState::Paused, "Song B", "")),
            StateDecision::Ignore
        ));
        assert_eq!(
            state.active.as_ref().map(|s| s.tab_id.as_str()),
            Some("tab-1")
        );

        assert!(matches!(
            state.decide(msg("tab-1", MediaPlaybackState::Paused, "Song A", "")),
            StateDecision::Apply { .. }
        ));
        assert!(matches!(
            state.decide(msg("tab-2", MediaPlaybackState::Paused, "Song B", "")),
            StateDecision::Ignore
        ));
        assert_eq!(
            state.active.as_ref().map(|s| s.tab_id.as_str()),
            Some("tab-1")
        );
    }

    #[test]
    fn closing_active_tab_falls_back_to_other_playing_tab() {
        let mut state = SmtcState::default();
        assert!(matches!(
            state.decide(msg(
                "tab-1",
                MediaPlaybackState::Playing,
                "Song A",
                "https://a.test/a.jpg"
            )),
            StateDecision::Apply { .. }
        ));
        assert!(matches!(
            state.decide(msg(
                "tab-2",
                MediaPlaybackState::Playing,
                "Song B",
                "https://b.test/b.jpg"
            )),
            StateDecision::Apply { .. }
        ));
        assert_eq!(
            state.active.as_ref().map(|s| s.tab_id.as_str()),
            Some("tab-2")
        );

        match state.remove_tab("tab-2") {
            StateDecision::Apply {
                snapshot,
                artwork_changed,
            } => {
                assert_eq!(snapshot.tab_id, "tab-1");
                assert_eq!(snapshot.title, "Song A");
                assert!(artwork_changed);
            }
            _ => panic!("expected fallback to tab-1"),
        }
        assert!(matches!(state.remove_tab("tab-1"), StateDecision::Clear));
    }

    #[test]
    fn empty_title_falls_back_to_ventus_and_deduplicates() {
        let mut state = SmtcState::default();
        match state.decide(msg(
            "tab-1",
            MediaPlaybackState::Playing,
            "   ",
            "https://a.test/1.jpg",
        )) {
            StateDecision::Apply {
                snapshot,
                artwork_changed,
            } => {
                assert_eq!(snapshot.title, "Ventus");
                assert!(artwork_changed);
            }
            _ => panic!("expected Apply"),
        }
        assert!(matches!(
            state.decide(msg(
                "tab-1",
                MediaPlaybackState::Playing,
                "",
                "https://a.test/1.jpg"
            )),
            StateDecision::Ignore
        ));
        assert!(matches!(
            state.remove_tab("tab-nonexistent"),
            StateDecision::Ignore
        ));
    }

    #[test]
    fn invalid_playback_state_is_rejected() {
        assert_eq!(
            MediaPlaybackState::parse("playing"),
            Some(MediaPlaybackState::Playing)
        );
        assert_eq!(
            MediaPlaybackState::parse("paused"),
            Some(MediaPlaybackState::Paused)
        );
        assert_eq!(
            MediaPlaybackState::parse("none"),
            Some(MediaPlaybackState::None)
        );
        assert_eq!(MediaPlaybackState::parse("bogus"), None);
        assert_eq!(MediaPlaybackState::parse(""), None);
    }

    #[test]
    fn public_ip_filter_blocks_loopback_private_link_local_and_ipv4_mapped() {
        for blocked in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.5.4",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fe80::1",
            "fc00::1",
            "::ffff:127.0.0.1",
            "::ffff:192.168.1.10",
        ] {
            let ip: IpAddr = blocked.parse().unwrap();
            assert!(!is_public_ip(ip), "expected {blocked} to be blocked");
        }
        for allowed in ["93.184.216.34", "1.1.1.1", "2606:4700:4700::1111"] {
            let ip: IpAddr = allowed.parse().unwrap();
            assert!(is_public_ip(ip), "expected {allowed} to be allowed");
        }
    }
}
