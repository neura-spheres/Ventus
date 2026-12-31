use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    Dark,
    Light,
    System,
}

impl Default for Theme {
    fn default() -> Self {
        Theme::System
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarMode {
    Expanded,
    Compact,
    AutoHide,
}

impl Default for SidebarMode {
    fn default() -> Self {
        SidebarMode::AutoHide
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabLayout {
    Vertical,
    Horizontal,
}

impl Default for TabLayout {
    fn default() -> Self {
        TabLayout::Vertical
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupBehavior {
    NewTab,
    LastSession,
    /// Serializes as "home_page" to match the HTML <option value="home_page"> element.
    /// Accepts legacy "specific_pages" values from older saved settings.
    #[serde(alias = "specific_pages")]
    HomePage,
}

impl Default for StartupBehavior {
    fn default() -> Self {
        StartupBehavior::NewTab
    }
}

fn default_zoom_level() -> f64 {
    1.0
}

fn default_font_family() -> String {
    "system".to_string()
}

fn default_transparent_glass_opacity() -> u8 {
    22
}

pub const TOOLBAR_BUTTON_LIMIT: usize = 5;
pub const TOOLBAR_BUTTON_IDS: [&str; 6] = [
    "ai",
    "apps",
    "downloads",
    "history",
    "bookmarks",
    "settings",
];

pub fn default_toolbar_buttons() -> Vec<String> {
    vec!["ai".to_string()]
}

pub fn default_sidebar_apps() -> Vec<CustomApp> {
    [
        ("ChatGPT", "https://chatgpt.com"),
        ("Claude", "https://claude.ai"),
        ("Gemini", "https://gemini.google.com"),
        ("Perplexity", "https://www.perplexity.ai"),
        ("WhatsApp", "https://web.whatsapp.com"),
    ]
    .iter()
    .map(|(name, url)| CustomApp {
        name: name.to_string(),
        url: url.to_string(),
    })
    .collect()
}

pub fn clean_toolbar_buttons(values: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for value in values {
        let id = value.trim();
        if !TOOLBAR_BUTTON_IDS.contains(&id) {
            continue;
        }
        if out.iter().any(|item| item == id) {
            continue;
        }
        out.push(id.to_string());
        if out.len() >= TOOLBAR_BUTTON_LIMIT {
            break;
        }
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceSettings {
    pub theme: Theme,
    pub accent_color: String,
    pub tab_layout: TabLayout,
    pub sidebar_mode: SidebarMode,
    pub compact_toolbar: bool,
    pub show_home_button: bool,
    pub show_bookmarks_button: bool,
    pub show_bookmarks_bar: bool,
    #[serde(default)]
    pub bookmarks_bar_new_tab_only: bool,
    #[serde(default)]
    pub reduce_motion: bool,
    #[serde(default = "default_true")]
    pub workspace_glow: bool,
    #[serde(default)]
    pub transparent_glass: bool,
    #[serde(default = "default_transparent_glass_opacity")]
    pub transparent_glass_opacity: u8,
    pub corner_radius: String,
    pub font_size: String,
    #[serde(default = "default_font_family")]
    pub font_family: String,
    pub new_tab_background: String,
    pub new_tab_bg_color: String,
    #[serde(default = "default_zoom_level")]
    pub zoom_level: f64,
    #[serde(default = "default_toolbar_buttons")]
    pub toolbar_buttons: Vec<String>,
    #[serde(default = "default_sidebar_apps")]
    pub sidebar_apps: Vec<CustomApp>,
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            theme: Theme::default(),
            accent_color: "#8b5cf6".to_string(),
            tab_layout: TabLayout::default(),
            sidebar_mode: SidebarMode::default(),
            compact_toolbar: false,
            show_home_button: true,
            show_bookmarks_button: true,
            show_bookmarks_bar: false,
            bookmarks_bar_new_tab_only: false,
            reduce_motion: false,
            workspace_glow: true,
            transparent_glass: false,
            transparent_glass_opacity: default_transparent_glass_opacity(),
            corner_radius: "soft".to_string(),
            font_size: "medium".to_string(),
            font_family: default_font_family(),
            new_tab_background: "default".to_string(),
            new_tab_bg_color: "#141414".to_string(),
            zoom_level: 1.0,
            toolbar_buttons: default_toolbar_buttons(),
            sidebar_apps: default_sidebar_apps(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchSettings {
    pub default_engine: String,
    pub site_shortcuts_enabled: bool,
    #[serde(default = "default_true")]
    pub suggestions_enabled: bool,
}

impl Default for SearchSettings {
    fn default() -> Self {
        Self {
            default_engine: "google".to_string(),
            site_shortcuts_enabled: true,
            suggestions_enabled: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TabSettings {
    pub new_tab_position: String,
    pub close_tab_behavior: String,
    pub confirm_close_many: bool,
    pub enable_pinned_tabs: bool,
    pub restore_tabs_on_startup: bool,
    pub compact_tabs: bool,
}

impl Default for TabSettings {
    fn default() -> Self {
        Self {
            new_tab_position: "after_current".to_string(),
            close_tab_behavior: "focus_last_active".to_string(),
            confirm_close_many: true,
            enable_pinned_tabs: true,
            restore_tabs_on_startup: true,
            compact_tabs: false,
        }
    }
}

fn default_feed_layout() -> String {
    "cards".to_string()
}

fn default_newtab_theme() -> String {
    "focus".to_string()
}

fn default_clock_style() -> String {
    "serif".to_string()
}

fn default_wallpaper_source() -> String {
    "nature".to_string()
}

fn default_wallpaper_color() -> String {
    "#141414".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuickLink {
    pub name: String,
    pub url: String,
}

fn default_quick_links() -> Vec<QuickLink> {
    [
        ("GitHub", "https://github.com"),
        ("ChatGPT", "https://chatgpt.com"),
        ("YouTube", "https://youtube.com"),
        ("Gmail", "https://mail.google.com"),
        ("Google", "https://www.google.com"),
        ("Perplexity", "https://www.perplexity.ai"),
        ("Brave", "https://search.brave.com"),
    ]
    .iter()
    .map(|(name, url)| QuickLink {
        name: name.to_string(),
        url: url.to_string(),
    })
    .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NewTabSettings {
    #[serde(default = "default_true")]
    pub show_search: bool,
    #[serde(default = "default_true")]
    pub show_quick_links: bool,
    #[serde(default = "default_true")]
    pub show_background: bool,
    #[serde(default = "default_feed_layout")]
    pub feed_layout: String,
    /// Layout preset: "minimal" | "focus" | "horizon" | "informative"
    #[serde(default = "default_newtab_theme")]
    pub theme: String,
    #[serde(default = "default_clock_style")]
    pub clock_style: String,
    /// Wallpaper source: "daily" | "nature" | "url" | "upload" | "color" | "none"
    #[serde(default = "default_wallpaper_source")]
    pub wallpaper_source: String,
    /// Custom wallpaper URL (used when wallpaper_source == "url")
    #[serde(default)]
    pub wallpaper_url: String,
    /// Solid color hex for wallpaper_source == "color"
    #[serde(default = "default_wallpaper_color")]
    pub wallpaper_color: String,
    /// Base64 data URL for uploaded wallpaper (wallpaper_source == "upload")
    #[serde(default)]
    pub wallpaper_data: String,
    /// Custom font color hex override (empty = use theme default)
    #[serde(default)]
    pub font_color: String,
    #[serde(default = "default_quick_links")]
    pub quick_links: Vec<QuickLink>,
}

impl Default for NewTabSettings {
    fn default() -> Self {
        Self {
            show_search: true,
            show_quick_links: true,
            show_background: true,
            feed_layout: default_feed_layout(),
            theme: default_newtab_theme(),
            clock_style: default_clock_style(),
            wallpaper_source: default_wallpaper_source(),
            wallpaper_url: String::new(),
            wallpaper_color: default_wallpaper_color(),
            wallpaper_data: String::new(),
            font_color: String::new(),
            quick_links: default_quick_links(),
        }
    }
}

fn default_true() -> bool {
    true
}

pub const CLOUDFLARE_DOH: &str = "https://cloudflare-dns.com/dns-query";
pub const CLOUDFLARE_MALWARE_DOH: &str = "https://security.cloudflare-dns.com/dns-query";
pub const CLOUDFLARE_FAMILY_DOH: &str = "https://family.cloudflare-dns.com/dns-query";
pub const GOOGLE_DOH: &str = "https://dns.google/dns-query";
pub const OPENDNS_DOH: &str = "https://dns.opendns.com/dns-query";
pub const OPENDNS_FAMILY_DOH: &str = "https://familyshield.opendns.com/dns-query";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SecureDnsProvider {
    System,
    Cloudflare,
    CloudflareMalware,
    CloudflareFamily,
    Google,
    #[serde(rename = "opendns", alias = "open_dns")]
    OpenDns,
    #[serde(rename = "opendns_family", alias = "open_dns_family")]
    OpenDnsFamily,
    Custom,
}

impl Default for SecureDnsProvider {
    fn default() -> Self {
        Self::System
    }
}

impl SecureDnsProvider {
    pub fn from_id(id: &str) -> Self {
        match id {
            "system" => Self::System,
            "cloudflare_malware" => Self::CloudflareMalware,
            "cloudflare_family" => Self::CloudflareFamily,
            "google" => Self::Google,
            "opendns" | "open_dns" => Self::OpenDns,
            "opendns_family" | "open_dns_family" => Self::OpenDnsFamily,
            "custom" => Self::Custom,
            _ => Self::Cloudflare,
        }
    }

    pub fn endpoint(&self, custom: &str) -> Option<String> {
        match self {
            Self::System => None,
            Self::Cloudflare => Some(CLOUDFLARE_DOH.to_string()),
            Self::CloudflareMalware => Some(CLOUDFLARE_MALWARE_DOH.to_string()),
            Self::CloudflareFamily => Some(CLOUDFLARE_FAMILY_DOH.to_string()),
            Self::Google => Some(GOOGLE_DOH.to_string()),
            Self::OpenDns => Some(OPENDNS_DOH.to_string()),
            Self::OpenDnsFamily => Some(OPENDNS_FAMILY_DOH.to_string()),
            Self::Custom => clean_doh_url(custom),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SecureDnsMode {
    Automatic,
    Secure,
}

impl Default for SecureDnsMode {
    fn default() -> Self {
        Self::Secure
    }
}

impl SecureDnsMode {
    pub fn from_id(id: &str) -> Self {
        match id {
            "automatic" => Self::Automatic,
            _ => Self::Secure,
        }
    }

    pub fn as_arg(&self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::Secure => "secure",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SitePermissions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub microphone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub geolocation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notifications: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clipboard: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sensors: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downloads: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_system: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub autoplay: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_fonts: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub midi: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_management: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_pip: Option<String>,
}

impl Default for SitePermissions {
    fn default() -> Self {
        Self {
            camera: None,
            microphone: None,
            geolocation: None,
            notifications: None,
            clipboard: None,
            sensors: None,
            downloads: None,
            file_system: None,
            autoplay: None,
            local_fonts: None,
            midi: None,
            window_management: None,
            auto_pip: None,
        }
    }
}

impl SitePermissions {
    pub fn get_explicit(&self, key: &str) -> Option<&str> {
        match key {
            "camera" => self.camera.as_deref(),
            "microphone" => self.microphone.as_deref(),
            "geolocation" => self.geolocation.as_deref(),
            "notifications" => self.notifications.as_deref(),
            "clipboard" => self.clipboard.as_deref(),
            "sensors" => self.sensors.as_deref(),
            "downloads" => self.downloads.as_deref(),
            "file_system" => self.file_system.as_deref(),
            "autoplay" => self.autoplay.as_deref(),
            "local_fonts" => self.local_fonts.as_deref(),
            "midi" => self.midi.as_deref(),
            "window_management" => self.window_management.as_deref(),
            "auto_pip" => self.auto_pip.as_deref(),
            _ => None,
        }
    }

    pub fn set(&mut self, key: &str, value: &str) -> bool {
        if !valid_site_permission_value(value) {
            return false;
        }
        let value = Some(value.to_string());
        match key {
            "camera" => self.camera = value,
            "microphone" => self.microphone = value,
            "geolocation" => self.geolocation = value,
            "notifications" => self.notifications = value,
            "clipboard" => self.clipboard = value,
            "sensors" => self.sensors = value,
            "downloads" => self.downloads = value,
            "file_system" => self.file_system = value,
            "autoplay" => self.autoplay = value,
            "local_fonts" => self.local_fonts = value,
            "midi" => self.midi = value,
            "window_management" => self.window_management = value,
            "auto_pip" => self.auto_pip = value,
            _ => return false,
        }
        true
    }
}

pub type SitePermissionMap = BTreeMap<String, SitePermissions>;

pub const SITE_PERMISSION_KEYS: [&str; 13] = [
    "camera",
    "microphone",
    "geolocation",
    "notifications",
    "clipboard",
    "sensors",
    "downloads",
    "file_system",
    "autoplay",
    "local_fonts",
    "midi",
    "window_management",
    "auto_pip",
];

pub fn valid_site_permission_key(key: &str) -> bool {
    SITE_PERMISSION_KEYS.contains(&key)
}

pub fn valid_site_permission_value(value: &str) -> bool {
    matches!(value, "ask" | "allow" | "block")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PrivacySettings {
    pub disable_history: bool,
    pub do_not_track: bool,
    #[serde(default = "default_true")]
    pub https_only: bool,
    #[serde(default = "default_true")]
    pub block_third_party_cookies: bool,
    #[serde(default = "default_true")]
    pub storage_partitioning: bool,
    #[serde(default)]
    pub fingerprint_protection: bool,
    #[serde(default = "default_true")]
    pub strict_permissions: bool,
    #[serde(default = "default_true")]
    pub ad_blocker_enabled: bool,
    #[serde(default)]
    pub ad_blocker_exceptions: Vec<String>,
    #[serde(default)]
    pub site_permissions: SitePermissionMap,
    #[serde(default)]
    pub default_permissions: SitePermissions,
    pub secure_dns_enabled: bool,
    pub secure_dns_provider: SecureDnsProvider,
    pub secure_dns_mode: SecureDnsMode,
    pub secure_dns_template: String,
    #[serde(default = "default_true")]
    pub auto_crash_report: bool,
}

impl Default for PrivacySettings {
    fn default() -> Self {
        Self {
            disable_history: false,
            do_not_track: false,
            https_only: true,
            block_third_party_cookies: true,
            storage_partitioning: true,
            fingerprint_protection: false,
            strict_permissions: true,
            ad_blocker_enabled: true,
            ad_blocker_exceptions: Vec::new(),
            site_permissions: BTreeMap::new(),
            default_permissions: SitePermissions::default(),
            secure_dns_enabled: true,
            secure_dns_provider: SecureDnsProvider::default(),
            secure_dns_mode: SecureDnsMode::default(),
            secure_dns_template: CLOUDFLARE_DOH.to_string(),
            auto_crash_report: true,
        }
    }
}

impl PrivacySettings {
    /// `None` = Secure DNS off (plain OS DNS). `Some((Automatic, None))` = Chromium's
    /// "current service provider": OS resolver, upgraded to DoH when the provider supports it.
    pub fn secure_dns_config(&self) -> Option<(SecureDnsMode, Option<String>)> {
        if !self.secure_dns_enabled {
            return None;
        }
        match &self.secure_dns_provider {
            SecureDnsProvider::System => Some((SecureDnsMode::Automatic, None)),
            provider => provider
                .endpoint(&self.secure_dns_template)
                .map(|url| (self.secure_dns_mode.clone(), Some(url))),
        }
    }
}

pub fn clean_doh_url(input: &str) -> Option<String> {
    let url = input.trim();
    if url.is_empty() || !url.starts_with("https://") {
        return None;
    }
    if url.chars().any(|c| c.is_whitespace()) {
        return None;
    }
    Some(url.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DownloadSettings {
    pub default_folder: String,
    pub ask_where_to_save: bool,
    pub media_detection: bool,
    /// The arrow over media. Was `media_download_button`, on by default, so stored copies say
    /// `true` even for people who never chose it.
    pub media_hover_button: bool,
    pub auto_open: bool,
}

impl Default for DownloadSettings {
    fn default() -> Self {
        Self {
            default_folder: String::new(),
            ask_where_to_save: true,
            media_detection: true,
            media_hover_button: false,
            auto_open: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AiSettings {
    pub enabled: bool,
    pub default_provider: String,
    pub default_model: String,
    pub openai_base_url: String,
    pub anthropic_base_url: String,
    pub gemini_base_url: String,
    pub openai_use_responses_api: bool,
    pub reasoning_effort: String,
    pub temperature: f32,
    pub max_tokens: u32,
    pub stream_responses: bool,
    pub save_chat_history: bool,
    pub summarization_style: String,
    pub system_prompt: String,
    pub include_page_context: bool,
    pub max_page_text_length: usize,
    pub warn_before_sending_page: bool,
    pub allow_browser_actions: bool,
    pub require_action_confirmation: bool,
    /// Lets AI apps and `ventus-cli` on this PC use the browser. Never synced.
    pub allow_outside_control: bool,
    pub outside: OutsideRules,
}

/// When Ventus asks before an AI app may act.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutsideAsk {
    #[default]
    Once,
    Step,
    Never,
}

/// What AI apps on this PC may do in the browser. Never synced.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutsideRules {
    pub ask: OutsideAsk,
    pub quiet_minutes: u16,
    /// Show where the app points on the page.
    pub pointer: bool,
    /// History, bookmarks and downloads.
    pub personal: bool,
    /// Uploading files from this PC.
    pub files: bool,
    pub blocked_sites: Vec<String>,
}

impl Default for OutsideRules {
    fn default() -> Self {
        Self {
            ask: OutsideAsk::Once,
            quiet_minutes: 10,
            pointer: true,
            personal: true,
            files: true,
            blocked_sites: Vec::new(),
        }
    }
}

impl OutsideRules {
    pub fn cleaned(mut self) -> Self {
        self.quiet_minutes = self.quiet_minutes.clamp(1, 1440);
        self.blocked_sites = clean_sites(self.blocked_sites.iter().map(String::as_str));
        self
    }

    pub fn blocks(&self, url: &str) -> bool {
        host_matches_keep_active(url, &self.blocked_sites)
    }
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            default_provider: "openai".to_string(),
            default_model: "gpt-6.2-sol".to_string(),
            openai_base_url: "https://api.openai.com/v1".to_string(),
            anthropic_base_url: "https://api.anthropic.com/v1".to_string(),
            gemini_base_url: "https://generativelanguage.googleapis.com/v1beta".to_string(),
            openai_use_responses_api: false,
            reasoning_effort: "default".to_string(),
            temperature: 0.7,
            max_tokens: 2048,
            stream_responses: true,
            save_chat_history: true,
            summarization_style: "bullet_points".to_string(),
            system_prompt: "You are Neura, an intelligent browser assistant. You help users understand and navigate web content. Be concise and helpful.".to_string(),
            include_page_context: true,
            max_page_text_length: 8000,
            warn_before_sending_page: true,
            allow_browser_actions: false,
            require_action_confirmation: true,
            allow_outside_control: false,
            outside: OutsideRules::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomApp {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DevSettings {
    pub enabled: bool,
    pub allow_incognito_screenshot: bool,
    pub verbose_logging: bool,
    #[serde(default)]
    pub opaque_chrome: bool,
}

impl Default for DevSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            allow_incognito_screenshot: false,
            verbose_logging: false,
            opaque_chrome: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    pub enabled: bool,
    pub base_url: Option<String>,
    pub model: String,
    pub temperature: f32,
    pub max_tokens: u32,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemorySaverMode {
    Moderate,
    #[default]
    Balanced,
    Maximum,
}

/// What this device shares with the account. Every device has its own choice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncSettings {
    pub bookmarks: bool,
    pub history: bool,
    pub settings: bool,
    pub tabs: bool,
}

impl Default for SyncSettings {
    fn default() -> Self {
        Self {
            bookmarks: true,
            history: true,
            settings: true,
            tabs: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PerformanceSettings {
    pub memory_saver_enabled: bool,
    pub memory_saver_mode: MemorySaverMode,
    pub always_keep_active_sites: Vec<String>,
}

impl Default for PerformanceSettings {
    fn default() -> Self {
        Self {
            memory_saver_enabled: true,
            memory_saver_mode: MemorySaverMode::Balanced,
            always_keep_active_sites: Vec::new(),
        }
    }
}

/// Normalize a user-supplied hostname or URL for `always_keep_active_sites`.
pub fn normalize_keep_active_site(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() || s.chars().any(char::is_whitespace) {
        return None;
    }
    let u = if s.contains("://") {
        url::Url::parse(s).ok()?
    } else {
        let s = s.trim_start_matches("*.").trim_start_matches('.');
        url::Url::parse(&format!("https://{s}")).ok()?
    };
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    let host = u.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    (!host.is_empty() && !host.contains('*')).then_some(host)
}

/// Normalized, without repeats, 200 at most.
pub fn clean_sites<'a>(sites: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    sites
        .filter_map(normalize_keep_active_site)
        .filter(|host| seen.insert(host.clone()))
        .take(200)
        .collect()
}

/// Return true if `url`'s host matches any normalized site (exact host or subdomain) in `sites`.
pub fn host_matches_keep_active(url: &str, sites: &[String]) -> bool {
    if sites.is_empty() {
        return false;
    }
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed
        .host_str()
        .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
    else {
        return false;
    };
    sites
        .iter()
        .any(|s| host == *s || host.ends_with(&format!(".{s}")))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub homepage: String,
    pub startup_behavior: StartupBehavior,
    pub appearance: AppearanceSettings,
    pub search: SearchSettings,
    pub tabs: TabSettings,
    #[serde(default)]
    pub new_tab: NewTabSettings,
    pub privacy: PrivacySettings,
    pub downloads: DownloadSettings,
    pub ai: AiSettings,
    pub performance: PerformanceSettings,
    pub sync: SyncSettings,
    pub window_width: u32,
    pub window_height: u32,
    pub window_x: Option<i32>,
    pub window_y: Option<i32>,
    pub sidebar_width: u32,
    #[serde(default)]
    pub region: String,
    #[serde(default)]
    pub custom_apps: Vec<CustomApp>,
    #[serde(default)]
    pub settings_rev: i64,
    #[serde(default)]
    pub beta_channel: bool,
    #[serde(default)]
    pub dev: DevSettings,
}

/// Zero-copy borrowed projection of `AppSettings` for `chrome_state_json()`, omitting
/// `new_tab.wallpaper_data` without cloning or building a `serde_json::Value` tree.
#[derive(Serialize)]
pub struct ChromeNewTabSettings<'a> {
    pub show_search: bool,
    pub show_quick_links: bool,
    pub show_background: bool,
    pub feed_layout: &'a str,
    pub theme: &'a str,
    pub clock_style: &'a str,
    pub wallpaper_source: &'a str,
    pub wallpaper_url: &'a str,
    pub wallpaper_color: &'a str,
    pub wallpaper_data: &'static str,
    pub font_color: &'a str,
    pub quick_links: &'a [QuickLink],
}

#[derive(Serialize)]
pub struct ChromeAppSettings<'a> {
    pub homepage: &'a str,
    pub startup_behavior: &'a StartupBehavior,
    pub appearance: &'a AppearanceSettings,
    pub search: &'a SearchSettings,
    pub tabs: &'a TabSettings,
    pub new_tab: ChromeNewTabSettings<'a>,
    pub privacy: &'a PrivacySettings,
    pub downloads: &'a DownloadSettings,
    pub ai: &'a AiSettings,
    pub performance: &'a PerformanceSettings,
    pub sync: &'a SyncSettings,
    pub window_width: u32,
    pub window_height: u32,
    pub window_x: Option<i32>,
    pub window_y: Option<i32>,
    pub sidebar_width: u32,
    pub region: &'a str,
    pub custom_apps: &'a [CustomApp],
    pub settings_rev: i64,
    pub beta_channel: bool,
    pub dev: &'a DevSettings,
}

impl AppSettings {
    /// Reads a stored copy. A value this version cannot read falls back to its default alone,
    /// never the whole copy: some settings exist only on this device and nothing restores them.
    pub fn from_stored(stored: &serde_json::Value) -> Self {
        let mut readable = serde_json::to_value(Self::default()).unwrap_or_default();
        keep_readable(&mut readable, "", stored);
        // Until the separate detection setting existed the old button was also the master switch.
        if stored["downloads"].get("media_detection").is_none()
            && stored["downloads"]["media_download_button"] == false
        {
            readable["downloads"]["media_detection"] = false.into();
        }
        Self::deserialize(&readable).unwrap_or_default()
    }

    pub fn for_chrome(&self) -> ChromeAppSettings<'_> {
        let nt = &self.new_tab;
        ChromeAppSettings {
            homepage: &self.homepage,
            startup_behavior: &self.startup_behavior,
            appearance: &self.appearance,
            search: &self.search,
            tabs: &self.tabs,
            new_tab: ChromeNewTabSettings {
                show_search: nt.show_search,
                show_quick_links: nt.show_quick_links,
                show_background: nt.show_background,
                feed_layout: &nt.feed_layout,
                theme: &nt.theme,
                clock_style: &nt.clock_style,
                wallpaper_source: &nt.wallpaper_source,
                wallpaper_url: &nt.wallpaper_url,
                wallpaper_color: &nt.wallpaper_color,
                wallpaper_data: "",
                font_color: &nt.font_color,
                quick_links: &nt.quick_links,
            },
            privacy: &self.privacy,
            downloads: &self.downloads,
            ai: &self.ai,
            performance: &self.performance,
            sync: &self.sync,
            window_width: self.window_width,
            window_height: self.window_height,
            window_x: self.window_x,
            window_y: self.window_y,
            sidebar_width: self.sidebar_width,
            region: &self.region,
            custom_apps: &self.custom_apps,
            settings_rev: self.settings_rev,
            beta_channel: self.beta_channel,
            dev: &self.dev,
        }
    }
}

/// Copies `stored` into `settings` at `path`, leaving out only what cannot be read.
fn keep_readable(settings: &mut serde_json::Value, path: &str, stored: &serde_json::Value) {
    let Some(slot) = settings.pointer_mut(path) else {
        return;
    };
    let default = std::mem::replace(slot, stored.clone());
    if AppSettings::deserialize(&*settings).is_ok() {
        return;
    }
    let same_kind =
        (default.is_object() && stored.is_object()) || (default.is_array() && stored.is_array());
    if let Some(slot) = settings.pointer_mut(path) {
        *slot = default;
    }
    if !same_kind {
        tracing::warn!("settings: {path} unreadable, using its default");
        return;
    }
    for (key, value) in stored.as_object().into_iter().flatten() {
        // A key without a default, such as a site in a list of permissions, stays only if readable.
        let slot = settings.pointer_mut(path).and_then(|v| v.as_object_mut());
        let Some(group) = slot else { return };
        if group.contains_key(key) {
            keep_readable(settings, &format!("{path}/{key}"), value);
            continue;
        }
        group.insert(key.clone(), value.clone());
        if AppSettings::deserialize(&*settings).is_err() {
            let slot = settings.pointer_mut(path).and_then(|v| v.as_object_mut());
            slot.and_then(|group| group.remove(key));
        }
    }
    if let Some(items) = stored.as_array() {
        let mut kept = Vec::new();
        for item in items {
            kept.push(item.clone());
            if let Some(slot) = settings.pointer_mut(path) {
                *slot = kept.clone().into();
            }
            if AppSettings::deserialize(&*settings).is_err() {
                kept.pop();
            }
        }
        if let Some(slot) = settings.pointer_mut(path) {
            *slot = kept.into();
        }
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            homepage: "neura://newtab".to_string(),
            startup_behavior: StartupBehavior::default(),
            appearance: AppearanceSettings::default(),
            search: SearchSettings::default(),
            tabs: TabSettings::default(),
            new_tab: NewTabSettings::default(),
            privacy: PrivacySettings::default(),
            downloads: DownloadSettings::default(),
            ai: AiSettings::default(),
            performance: PerformanceSettings::default(),
            sync: SyncSettings::default(),
            window_width: 1400,
            window_height: 900,
            window_x: None,
            window_y: None,
            sidebar_width: 240,
            region: String::new(),
            custom_apps: Vec::new(),
            settings_rev: 0,
            beta_channel: false,
            dev: DevSettings::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AppSettings, OutsideAsk, OutsideRules};

    #[test]
    fn outside_rules_are_cleaned_and_cover_subdomains() {
        let rules: OutsideRules = serde_json::from_str(
            r#"{"quiet_minutes":0,"blocked_sites":["https://Bank.test/login","bank.test","  "]}"#,
        )
        .unwrap();
        let rules = rules.cleaned();
        assert_eq!(rules.quiet_minutes, 1);
        assert_eq!(rules.ask, OutsideAsk::Once);
        assert_eq!(rules.blocked_sites, ["bank.test"]);
        assert!(rules.blocks("http://my.bank.test:8080/x"));
        assert!(!rules.blocks("https://notbank.test/?u=bank.test"));
    }

    #[test]
    fn for_chrome_matches_app_settings_without_wallpaper_data() {
        let mut settings = AppSettings::default();
        settings.new_tab.wallpaper_data = "data:image/png;base64,HUGE".to_string();
        let mut expected = serde_json::to_value(&settings).unwrap();
        expected["new_tab"]["wallpaper_data"] = serde_json::Value::String(String::new());
        let actual = serde_json::to_value(settings.for_chrome()).unwrap();
        assert_eq!(actual, expected);
    }

    #[test]
    fn old_settings_keep_defaults() {
        let settings: AppSettings =
            serde_json::from_str(r#"{"homepage":"https://google.com"}"#).expect("settings parse");
        assert_eq!(settings.homepage, "https://google.com");
        assert_eq!(settings.downloads.default_folder, "");
        assert!(settings.downloads.ask_where_to_save);
        assert!(!settings.downloads.media_hover_button);
        assert!(settings.downloads.media_detection);
        let old = serde_json::json!({"downloads":{"media_download_button":false}});
        assert!(!AppSettings::from_stored(&old).downloads.media_detection);
        let old =
            serde_json::json!({"downloads":{"media_detection":true,"media_download_button":true}});
        let hidden = AppSettings::from_stored(&old).downloads;
        assert!(hidden.media_detection && !hidden.media_hover_button);
        assert!(settings.search.suggestions_enabled);
        assert!(settings.privacy.https_only);
        assert!(settings.privacy.block_third_party_cookies);
        assert!(settings.privacy.storage_partitioning);
        assert!(!settings.privacy.fingerprint_protection);
        assert!(settings.privacy.strict_permissions);
        assert!(!settings.appearance.show_bookmarks_bar);
        assert!(!settings.appearance.bookmarks_bar_new_tab_only);
        assert!(settings.appearance.workspace_glow);
        assert_eq!(settings.appearance.toolbar_buttons, vec!["ai".to_string()]);
        assert!(matches!(
            settings.appearance.tab_layout,
            super::TabLayout::Vertical
        ));
        assert!(settings.privacy.secure_dns_enabled);
        assert_eq!(
            settings.privacy.secure_dns_provider,
            super::SecureDnsProvider::System
        );
        assert_eq!(
            settings.privacy.secure_dns_mode,
            super::SecureDnsMode::Secure
        );
        assert!(settings.performance.memory_saver_enabled);
        assert_eq!(
            settings.performance.memory_saver_mode,
            super::MemorySaverMode::Balanced
        );
        assert!(settings.performance.always_keep_active_sites.is_empty());
    }

    #[test]
    fn normalize_keep_active_site_handles_urls_wildcards_and_invalid_inputs() {
        assert_eq!(
            super::normalize_keep_active_site("Example.COM"),
            Some("example.com".to_string())
        );
        assert_eq!(
            super::normalize_keep_active_site("https://App.Example.com:8443/path?x=1#top"),
            Some("app.example.com".to_string())
        );
        assert_eq!(
            super::normalize_keep_active_site("*.Example.com/foo"),
            Some("example.com".to_string())
        );
        assert_eq!(
            super::normalize_keep_active_site("http://localhost:3000"),
            Some("localhost".to_string())
        );
        assert_eq!(
            super::normalize_keep_active_site("localhost:3000"),
            Some("localhost".to_string())
        );
        for invalid in [
            "",
            "   ",
            "bad host.com",
            "https://",
            "*.",
            "foo.*.bar",
            "neura://settings",
        ] {
            assert_eq!(
                super::normalize_keep_active_site(invalid),
                None,
                "expected None for {invalid:?}"
            );
        }
    }

    #[test]
    fn host_matches_keep_active_checks_exact_subdomain_and_scheme() {
        let sites = vec!["example.com".to_string(), "localhost".to_string()];
        assert!(super::host_matches_keep_active(
            "https://example.com/page",
            &sites
        ));
        assert!(super::host_matches_keep_active(
            "https://docs.example.com/edit",
            &sites
        ));
        assert!(super::host_matches_keep_active(
            "http://localhost:5173/",
            &sites
        ));
        assert!(!super::host_matches_keep_active(
            "https://notexample.com",
            &sites
        ));
        assert!(!super::host_matches_keep_active("neura://newtab", &sites));
        assert!(!super::host_matches_keep_active(
            "neura://example.com",
            &sites
        ));
    }

    #[test]
    fn built_in_providers_use_expected_doh_templates() {
        assert_eq!(
            super::SecureDnsProvider::Cloudflare.endpoint(""),
            Some(super::CLOUDFLARE_DOH.to_string())
        );
        assert_eq!(
            super::SecureDnsProvider::CloudflareMalware.endpoint(""),
            Some(super::CLOUDFLARE_MALWARE_DOH.to_string())
        );
        assert_eq!(
            super::SecureDnsProvider::CloudflareFamily.endpoint(""),
            Some(super::CLOUDFLARE_FAMILY_DOH.to_string())
        );
        assert_eq!(
            super::SecureDnsProvider::Google.endpoint(""),
            Some(super::GOOGLE_DOH.to_string())
        );
        assert_eq!(
            super::SecureDnsProvider::OpenDns.endpoint(""),
            Some(super::OPENDNS_DOH.to_string())
        );
        assert_eq!(
            super::SecureDnsProvider::OpenDnsFamily.endpoint(""),
            Some(super::OPENDNS_FAMILY_DOH.to_string())
        );
    }

    #[test]
    fn opendns_provider_ids_match_settings_ui() {
        assert_eq!(
            serde_json::to_string(&super::SecureDnsProvider::OpenDns).unwrap(),
            r#""opendns""#
        );
        assert_eq!(
            serde_json::to_string(&super::SecureDnsProvider::OpenDnsFamily).unwrap(),
            r#""opendns_family""#
        );
        assert_eq!(
            serde_json::from_str::<super::SecureDnsProvider>(r#""open_dns""#).unwrap(),
            super::SecureDnsProvider::OpenDns
        );
        assert_eq!(
            serde_json::from_str::<super::SecureDnsProvider>(r#""open_dns_family""#).unwrap(),
            super::SecureDnsProvider::OpenDnsFamily
        );
    }

    #[test]
    fn provider_ids_accept_all_settings_ui_values() {
        let cases = [
            ("system", super::SecureDnsProvider::System),
            ("cloudflare", super::SecureDnsProvider::Cloudflare),
            (
                "cloudflare_malware",
                super::SecureDnsProvider::CloudflareMalware,
            ),
            (
                "cloudflare_family",
                super::SecureDnsProvider::CloudflareFamily,
            ),
            ("google", super::SecureDnsProvider::Google),
            ("opendns", super::SecureDnsProvider::OpenDns),
            ("open_dns", super::SecureDnsProvider::OpenDns),
            ("opendns_family", super::SecureDnsProvider::OpenDnsFamily),
            ("open_dns_family", super::SecureDnsProvider::OpenDnsFamily),
            ("custom", super::SecureDnsProvider::Custom),
            ("unknown", super::SecureDnsProvider::Cloudflare),
        ];

        for (id, provider) in cases {
            assert_eq!(super::SecureDnsProvider::from_id(id), provider);
        }
    }

    #[test]
    fn system_provider_serializes_and_resolves_automatic_without_template() {
        assert_eq!(super::SecureDnsProvider::System.endpoint(""), None);
        assert_eq!(
            serde_json::to_string(&super::SecureDnsProvider::System).unwrap(),
            r#""system""#
        );
        assert_eq!(
            serde_json::from_str::<super::SecureDnsProvider>(r#""system""#).unwrap(),
            super::SecureDnsProvider::System
        );

        let mut privacy = super::PrivacySettings::default();
        assert_eq!(
            privacy.secure_dns_config(),
            Some((super::SecureDnsMode::Automatic, None))
        );

        privacy.secure_dns_enabled = false;
        assert_eq!(privacy.secure_dns_config(), None);

        privacy.secure_dns_enabled = true;
        privacy.secure_dns_provider = super::SecureDnsProvider::Cloudflare;
        assert_eq!(
            privacy.secure_dns_config(),
            Some((
                super::SecureDnsMode::Secure,
                Some(super::CLOUDFLARE_DOH.to_string())
            ))
        );

        privacy.secure_dns_provider = super::SecureDnsProvider::Custom;
        privacy.secure_dns_template = " https://dns.example/dns-query ".to_string();
        assert_eq!(
            privacy.secure_dns_config(),
            Some((
                super::SecureDnsMode::Secure,
                Some("https://dns.example/dns-query".to_string())
            ))
        );

        for invalid in [
            "",
            "http://dns.example/dns-query",
            "https://dns.example/dns query",
            "https://dns.example/\tdns-query",
        ] {
            privacy.secure_dns_template = invalid.to_string();
            assert_eq!(privacy.secure_dns_config(), None);
        }
    }

    #[test]
    fn toolbar_buttons_are_sanitized() {
        let values = vec![
            "ai".to_string(),
            "history".to_string(),
            "bogus".to_string(),
            "ai".to_string(),
            "downloads".to_string(),
            "bookmarks".to_string(),
            "settings".to_string(),
        ];
        assert_eq!(
            super::clean_toolbar_buttons(&values),
            vec![
                "ai".to_string(),
                "history".to_string(),
                "downloads".to_string(),
                "bookmarks".to_string(),
                "settings".to_string()
            ]
        );
    }

    #[test]
    fn transparent_glass_defaults_off_and_roundtrips() {
        let legacy: AppSettings = serde_json::from_str("{}").expect("legacy settings parse");
        assert!(!legacy.appearance.transparent_glass);
        assert_eq!(legacy.appearance.transparent_glass_opacity, 22);

        let mut settings = AppSettings::default();
        assert!(!settings.appearance.transparent_glass);
        assert_eq!(settings.appearance.transparent_glass_opacity, 22);
        settings.appearance.transparent_glass = true;
        settings.appearance.transparent_glass_opacity = 72;
        let json = serde_json::to_string(&settings).expect("serialize settings");
        let parsed: AppSettings = serde_json::from_str(&json).expect("deserialize settings");
        assert!(parsed.appearance.transparent_glass);
        assert_eq!(parsed.appearance.transparent_glass_opacity, 72);
    }
}
