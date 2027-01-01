use serde::{Deserialize, Serialize};

use crate::cloud::{AuthSession, UserProfile};
use crate::storage::repositories::{HistoryQuery, HistoryView};

fn default_corner_alpha() -> u8 {
    255
}

/// One prior turn of the spotlight Quick-AI conversation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpotlightTurn {
    pub role: String,
    pub content: String,
}

/// One entry in the bookmark-bar order. `folder` distinguishes a folder id from a
/// bookmark id (both are UUIDs, so the flag is what tells them apart).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BarOrderRef {
    pub id: String,
    #[serde(default)]
    pub folder: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextEditContext {
    pub id: String,
    pub writable: bool,
    pub can_copy: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageTextEdit {
    Cut,
    Copy,
    Paste,
    SelectAll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaAction {
    Save,
    Idm,
    List,
    Qualities,
    Height(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebShortcutAction {
    Check,
    Create,
    Remove,
}

fn default_true() -> bool {
    true
}

/// A form field's box in the page's own CSS pixels, so a password offer can hang under it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct FieldRect {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

impl FieldRect {
    /// Page-supplied, so only sane boxes are kept; the chrome still clamps it to the content.
    pub fn from_page(value: &serde_json::Value) -> Option<Self> {
        let rect: Self = serde_json::from_value(value.clone()).ok()?;
        let coord = |v: f64| v.is_finite() && v.abs() <= 1e5;
        let width = |v: f64| v.is_finite() && (1.0..=1e4).contains(&v);
        let height = |v: f64| v.is_finite() && (1.0..=300.0).contains(&v);
        (coord(rect.left) && coord(rect.top) && width(rect.width) && height(rect.height))
            .then_some(rect)
    }
}

/// Page coordinates only. A content message cannot authorize a download.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaHover {
    pub token: u32,
    pub right: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
    pub audio: bool,
    #[serde(default)]
    pub image: bool,
    #[serde(default)]
    pub local: bool,
    #[serde(default = "default_true")]
    pub audio_above: bool,
    pub stream: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum ChromeCommand {
    MediaButtonHover {
        tab_id: String,
        token: u32,
        active: bool,
    },
    DownloadMedia {
        tab_id: String,
        token: u32,
        action: MediaAction,
    },
    Navigate {
        url: String,
    },
    NavigateFromOverlay {
        url: String,
    },
    EditTrust {
        #[serde(default)]
        validate_only: bool,
        kind: String,
        value: String,
        #[serde(default)]
        remove: bool,
    },
    LegacyMode {
        tab_id: String,
        url: String,
        enabled: bool,
    },
    OpenCompatibility {
        target: String,
    },
    ContinueHttp {
        url: String,
    },
    ProceedBlockedSite {
        url: String,
    },
    Back,
    Forward,
    Reload,
    HardReload,
    Stop,
    OmniboxPaste,
    WriteClipboard {
        text: String,
    },
    EditPageText {
        tab_id: String,
        editor_id: String,
        action: PageTextEdit,
    },
    NewTab,
    CloseTab {
        id: String,
    },
    SwitchTab {
        id: String,
    },
    SwitchTabOffset {
        delta: i32,
    },
    PinTab {
        id: String,
    },
    UnpinTab {
        id: String,
    },
    /// Reorder a tab in the sidebar list. `before` is the id of the tab to insert ahead of,
    /// or None to move it to the end of its group.
    MoveTab {
        id: String,
        #[serde(default)]
        before: Option<String>,
    },
    NewWorkspace {
        name: String,
        #[serde(default)]
        is_incognito: bool,
        #[serde(default)]
        icon: Option<String>,
        #[serde(default)]
        accent_color: Option<String>,
    },
    RenameWorkspace {
        id: String,
        name: String,
        #[serde(default)]
        icon: Option<String>,
        #[serde(default)]
        accent_color: Option<String>,
    },
    DeleteWorkspace {
        id: String,
    },
    SwitchWorkspace {
        id: String,
    },
    ToggleAiSidebar,
    ToggleAppSidebar,
    AppPanelSelect {
        url: String,
    },
    AppPanelReload,
    AppPanelOpenInTab {
        url: String,
    },
    AppPanelClose,
    PickAiAttachments,
    RemoveAiAttachment {
        id: String,
    },
    AiMessage {
        text: String,
        #[serde(default)]
        browse: bool,
    },
    AiProviderChange {
        provider: String,
    },
    AiModelChange {
        model: String,
        #[serde(default)]
        provider: Option<String>,
    },
    AiQuickAction {
        action: String,
    },
    AiStop,
    AiPause {
        paused: bool,
    },
    /// The AI Apps settings page: list, connect or disconnect apps, copy a text, make a new key.
    OutsideControl {
        action: String,
        /// Id from `utils::ai_apps`, or empty for every app found on this PC.
        #[serde(default)]
        app: String,
    },
    AiDecision {
        id: String,
        allow: bool,
        /// "Allow everything" for an outside app: later actions of this session do not ask.
        #[serde(default)]
        all: bool,
    },
    AiClearChat,
    GetAiSessions,
    LoadAiSession {
        id: String,
    },
    DeleteAiSession {
        id: String,
    },
    SaveSpotlightChat {
        session_id: String,
        title: String,
        query: String,
        answer: String,
    },
    BookmarkAdd,
    /// Save a bookmark from a dropped link (drag-to-bookmark). `before_id` positions the new
    /// bar entry ahead of an existing one (None = append). `folder_id` files it inside a folder
    /// instead of placing it on the bar.
    BookmarkAddUrl {
        url: String,
        #[serde(default)]
        title: String,
        #[serde(default)]
        before_id: Option<String>,
        #[serde(default)]
        folder_id: Option<String>,
    },
    /// Put bookmarks and folders into a folder, or on the bar without one, ahead of `before` or at
    /// the end. In the folder they are already in, this only changes the order.
    BookmarkMoveItems {
        items: Vec<BarOrderRef>,
        #[serde(default)]
        folder_id: Option<String>,
        #[serde(default)]
        before: Option<String>,
    },
    BookmarkRemove {
        url: String,
    },
    /// Delete bookmarks, and folders with everything in them.
    BookmarkRemoveItems {
        items: Vec<BarOrderRef>,
    },
    /// Take back the last move or deletion.
    BookmarkUndo,
    /// `folder` is where it goes: "" is the bar, and without one it stays.
    BookmarkEdit {
        id: String,
        title: String,
        url: String,
        #[serde(default)]
        folder: Option<String>,
    },
    BookmarkSetIconOnly {
        id: String,
        icon_only: bool,
    },
    BookmarkFolderRename {
        folder_id: String,
        name: String,
    },
    /// Make a folder in `folder_id`, or on the bar without one, and put `items` in it.
    BookmarkNewFolder {
        name: String,
        #[serde(default)]
        folder_id: Option<String>,
        #[serde(default)]
        before: Option<String>,
        #[serde(default)]
        items: Vec<BarOrderRef>,
    },
    /// List the browsers on this computer that have bookmarks.
    BookmarkImportSources,
    /// Import from a profile folder that `BookmarkImportSources` listed. Without one, ask for an
    /// exported HTML file. `name` is what to call it in messages.
    BookmarkImport {
        #[serde(default)]
        path: Option<std::path::PathBuf>,
        name: String,
    },
    /// Save all bookmarks to an HTML file that other browsers can import.
    BookmarkExport,
    OpenSettings,
    CloseSettings,
    CaptureBlurBackdrop,
    BrowseDownloadFolder,
    SaveSettings {
        key: String,
        value: serde_json::Value,
    },
    SetSitePermission {
        origin: String,
        permission: String,
        value: String,
    },
    SetDefaultPermission {
        permission: String,
        value: String,
    },
    ReopenTab,
    WindowDragStart,
    WindowClose,
    WindowMinimize,
    WindowMaximize,
    ThemeToggle,
    SidebarToggle {
        #[serde(default)]
        from_width: Option<f64>,
    },
    SearchTabs {
        q: String,
    },
    FocusAddressBar,
    OpenTabSearch,
    OpenFindBar,
    FindInPage {
        query: String,
        forward: bool,
        #[serde(default)]
        tab_id: Option<String>,
    },
    GetPageText,
    TranslatePage {
        lang: String,
    },
    SplitView {
        mode: String,
    },
    CloseSplit,
    OpenDevtools,
    CloseDevtools,
    ResizeDevtools {
        height: f64,
    },
    InspectElement {
        tab_id: String,
    },
    InspectPicker,
    RestartForWebSecurity,
    DevRestart,
    DevOpenDataFolder,
    DevCopyDiagnostics,
    DevResetOnboarding,
    DevTestReport,
    DevTestCrash,
    HistoryClear,
    ExportSettings,
    ImportSettings {
        path: String,
    },
    GetHistory {
        q: String,
    },
    GetHistoryPage {
        query: HistoryQuery,
        offset: i64,
        /// Comes back with the answer, so the page can tell which question it belongs to.
        reply: String,
        /// Also send the devices and sites to choose from.
        #[serde(default)]
        choices: bool,
    },
    SaveHistoryView {
        view: HistoryView,
    },
    OmniboxSuggest {
        q: String,
    },
    FetchSearchSuggestions {
        q: String,
        id: u64,
    },
    /// Ask for the Windows shell icons of download rows. A key is either a file type
    /// (".pdf") or the full path of a file whose icon is its own (an .exe or a shortcut).
    GetFileIcons {
        keys: Vec<String>,
    },
    OmniboxPick {
        q: String,
        url: String,
        #[serde(default)]
        shown: Vec<String>,
    },
    /// Pin / unpin / block a recommendation site. `pinned`/`blocked` are tri-state:
    /// None leaves that flag untouched. `q` is the current query so the refreshed
    /// suggestions match what the user is looking at.
    OmniboxSetPref {
        url: String,
        #[serde(default)]
        pinned: Option<bool>,
        #[serde(default)]
        blocked: Option<bool>,
        #[serde(default)]
        q: String,
    },
    RefreshTrends,
    DeleteMatchingHistory {
        query: HistoryQuery,
    },
    PwdSaveConfirm,
    PwdSaveDismiss,
    PwdList,
    PwdReveal {
        id: String,
    },
    /// The user picked a saved account in the fill bar.
    PwdFill {
        tab_id: String,
        id: String,
    },
    /// The user accepted the suggested strong password.
    PwdUseGenerated {
        tab_id: String,
    },
    /// Import saved logins from another browser's or password manager's CSV export.
    PwdImportCsv,
    /// Delete what the active tab's site stored (not cookies) and hard reload it.
    ClearSiteData,
    PwdDelete {
        id: String,
    },
    /// "setup", "unlock", "reset", "pause" or "remove". The first three need the passphrase.
    PasswordSync {
        action: String,
        #[serde(default)]
        passphrase: String,
    },
    OpenFile {
        path: String,
    },
    RevealFile {
        path: String,
    },
    SidebarPeek {
        visible: bool,
        pinned: bool,
    },
    SidebarAutoClose,
    /// Blur the website under the floating sidebar, or stop.
    SidebarFrost {
        show: bool,
        light: bool,
    },
    /// Cursor dwelled at the left window edge during a drag — open the auto-hide sidebar so
    /// the user can drop onto it.
    DragEdgePeek,
    /// The animated sidebar edge in CSS pixels. A negative width ends the override.
    SidebarClipWidth {
        w: f64,
    },
    SuggestionOverlay {
        owner: String,
        visible: bool,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        #[serde(default)]
        radius: f64,
        #[serde(default)]
        flat_top: bool,
        #[serde(default)]
        border_rgb: Option<u32>,
        #[serde(default = "default_corner_alpha")]
        corner_alpha: u8,
    },
    CheckForUpdate,
    LoadNeuraFeed,
    InstallUpdate,
    /// Install the update that already finished downloading (restarts Ventus).
    RestartToUpdate,
    ZoomSet {
        level: f64,
    },
    // `from_tab` is the content tab that asked; Rust overwrites whatever the page sent.
    ZoomReset {
        #[serde(default)]
        from_tab: Option<String>,
    },
    ZoomDelta {
        delta: f64,
        #[serde(default)]
        from_tab: Option<String>,
    },
    ZoomGlobal {
        level: f64,
    },
    ToggleFullscreen,
    ContentFullscreenChange {
        active: bool,
    },
    PeekSidebar,
    ClearDownloads,
    DeleteDownload {
        id: String,
    },
    PauseDownload {
        id: String,
    },
    ResumeDownload {
        id: String,
    },
    KeepDownload {
        id: String,
    },
    CancelDownload {
        id: String,
    },
    OpenInNewTab {
        url: String,
    },
    OpenLinkInNewTab {
        url: String,
        #[serde(default)]
        foreground: bool,
    },
    ContextMenuSaveImage {
        url: String,
    },
    CloseContextMenu,
    CopyImage {
        url: String,
    },
    ToggleVideoPip {
        tab_id: String,
    },
    OpenInNewWindow {
        url: String,
    },
    DismissUpdate {
        version: String,
    },
    BeginSpotlight,
    EndSpotlight,
    OpenHistoryPanel,
    OpenBookmarks,
    OpenDownloadsPanel,
    SpotlightAiQuery {
        text: String,
        /// Prior turns of the spotlight conversation (oldest first) so follow-ups have
        /// context. Each entry is `{role: "user"|"assistant", content}`.
        #[serde(default)]
        history: Vec<SpotlightTurn>,
    },
    /// Content WebView reports audio/video playback state change for a tab.
    TabAudioState {
        tab_id: String,
        playing: bool,
        #[serde(default)]
        active: bool,
    },
    /// Chrome UI requests mute/unmute toggle for a specific tab.
    MuteTab {
        tab_id: String,
    },
    /// Look for, create or remove the desktop shortcut to a tab's website.
    WebShortcut {
        tab_id: String,
        action: WebShortcutAction,
    },
    /// JS resize-handle mousedown → Rust initiates native Win32 resize.
    /// `edge` is one of: left, right, top, bottom, topleft, topright, bottomleft, bottomright.
    BeginResize {
        edge: String,
    },
    /// Toggle the ad blocker exception for the currently active tab's site.
    /// Rust adds/removes the host from exceptions and reloads the tab.
    AdBlockToggleSite,
    /// Read how many requests were blocked in the active tab: a few times per page load, on a
    /// tab switch, and when the shield popup opens.
    GetBlockedCount,
    FetchCurrencyRates,
    OpenIncognito,
    /// A pointer/mouse press landed inside the page content (not the chrome overlay).
    /// Used to dismiss chrome popovers that are clipped to their own rect (e.g. the
    /// download panel) when the user clicks out into the live web page.
    ContentPointerDown,
    AuthSignUp {
        email: String,
        password: String,
    },
    AuthSignIn {
        email: String,
        password: String,
    },
    AuthSignInGoogle,
    AuthSignOut,
    AccountUpdateProfile {
        username: String,
        full_name: String,
        birthdate: String,
        bio: String,
    },
    AccountSetPhoto {
        data_uri: String,
    },
    AccountChangePassword {
        current: String,
        new_password: String,
    },
    GetAccountState,
    GetOllamaModels,
    ChatGptAccount {
        action: crate::ai::chatgpt::AccountAction,
        #[serde(default)]
        profile: Option<String>,
    },
    PermissionDecision {
        id: String,
        origin: String,
        permission: String,
        decision: String,
    },
    ExternalProtocolDecision {
        id: String,
        open: bool,
        #[serde(default)]
        always_allow: bool,
    },
    ScriptDialogDecision {
        id: String,
        accept: bool,
        #[serde(default)]
        result_text: String,
        #[serde(default)]
        suppress: bool,
    },
    BasicAuthDecision {
        id: String,
        submit: bool,
        #[serde(default)]
        username: String,
        #[serde(default)]
        password: String,
    },
    SendReport {
        message: String,
    },
    NewtabPainted {
        id: u64,
    },
    ChromeReady,
}

impl ChromeCommand {
    pub fn report_name(&self) -> Option<&'static str> {
        match self {
            ChromeCommand::GetHistory { .. }
            | ChromeCommand::OmniboxSuggest { .. }
            | ChromeCommand::FetchSearchSuggestions { .. }
            | ChromeCommand::GetFileIcons { .. }
            | ChromeCommand::SearchTabs { .. }
            | ChromeCommand::FindInPage { .. }
            | ChromeCommand::SidebarPeek { .. }
            | ChromeCommand::SidebarAutoClose
            | ChromeCommand::SidebarClipWidth { .. }
            | ChromeCommand::SidebarFrost { .. }
            | ChromeCommand::SuggestionOverlay { .. }
            | ChromeCommand::MediaButtonHover { .. }
            | ChromeCommand::ChromeReady
            | ChromeCommand::ContentPointerDown
            | ChromeCommand::CloseContextMenu
            | ChromeCommand::GetBlockedCount
            | ChromeCommand::NewtabPainted { .. } => None,
            ChromeCommand::Navigate { .. } => Some("navigate"),
            ChromeCommand::DownloadMedia { .. } => Some("download_media"),
            ChromeCommand::NavigateFromOverlay { .. } => Some("navigate_overlay"),
            ChromeCommand::EditTrust { .. } => Some("edit_trust"),
            ChromeCommand::LegacyMode { .. } => Some("legacy_mode"),
            ChromeCommand::OpenCompatibility { .. } => Some("open_compatibility"),
            ChromeCommand::ContinueHttp { .. } => Some("continue_http"),
            ChromeCommand::ProceedBlockedSite { .. } => Some("proceed_blocked_site"),
            ChromeCommand::Back => Some("back"),
            ChromeCommand::Forward => Some("forward"),
            ChromeCommand::Reload => Some("reload"),
            ChromeCommand::HardReload => Some("hard_reload"),
            ChromeCommand::Stop => Some("stop"),
            ChromeCommand::OmniboxPaste => Some("omnibox_paste"),
            ChromeCommand::WriteClipboard { .. } => Some("write_clipboard"),
            ChromeCommand::EditPageText { .. } => Some("edit_page_text"),
            ChromeCommand::NewTab => Some("new_tab"),
            ChromeCommand::CloseTab { .. } => Some("close_tab"),
            ChromeCommand::SwitchTab { .. } => Some("switch_tab"),
            ChromeCommand::SwitchTabOffset { .. } => Some("switch_tab_offset"),
            ChromeCommand::PinTab { .. } => Some("pin_tab"),
            ChromeCommand::UnpinTab { .. } => Some("unpin_tab"),
            ChromeCommand::MoveTab { .. } => Some("move_tab"),
            ChromeCommand::NewWorkspace { .. } => Some("new_workspace"),
            ChromeCommand::RenameWorkspace { .. } => Some("rename_workspace"),
            ChromeCommand::DeleteWorkspace { .. } => Some("delete_workspace"),
            ChromeCommand::SwitchWorkspace { .. } => Some("switch_workspace"),
            ChromeCommand::ToggleAiSidebar => Some("toggle_ai_sidebar"),
            ChromeCommand::ToggleAppSidebar => Some("toggle_app_sidebar"),
            ChromeCommand::AppPanelSelect { .. } => Some("app_panel_select"),
            ChromeCommand::AppPanelReload => Some("app_panel_reload"),
            ChromeCommand::AppPanelOpenInTab { .. } => Some("app_panel_open_in_tab"),
            ChromeCommand::AppPanelClose => Some("app_panel_close"),
            ChromeCommand::PickAiAttachments => Some("pick_ai_attachments"),
            ChromeCommand::RemoveAiAttachment { .. } => Some("remove_ai_attachment"),
            ChromeCommand::AiMessage { .. } => Some("ai_message"),
            ChromeCommand::AiProviderChange { .. } => Some("ai_provider_change"),
            ChromeCommand::AiModelChange { .. } => Some("ai_model_change"),
            ChromeCommand::AiQuickAction { .. } => Some("ai_quick_action"),
            ChromeCommand::AiPause { .. } => Some("ai_pause"),
            ChromeCommand::OutsideControl { .. } => Some("outside_control"),
            ChromeCommand::AiDecision { .. } => Some("ai_decision"),
            ChromeCommand::AiStop => Some("ai_stop"),
            ChromeCommand::AiClearChat => Some("ai_clear_chat"),
            ChromeCommand::GetAiSessions => Some("get_ai_sessions"),
            ChromeCommand::LoadAiSession { .. } => Some("load_ai_session"),
            ChromeCommand::DeleteAiSession { .. } => Some("delete_ai_session"),
            ChromeCommand::SaveSpotlightChat { .. } => Some("save_spotlight_chat"),
            ChromeCommand::BookmarkAdd => Some("bookmark_add"),
            ChromeCommand::BookmarkAddUrl { .. } => Some("bookmark_add_url"),
            ChromeCommand::BookmarkMoveItems { .. } => Some("bookmark_move_items"),
            ChromeCommand::BookmarkRemove { .. } => Some("bookmark_remove"),
            ChromeCommand::BookmarkRemoveItems { .. } => Some("bookmark_remove_items"),
            ChromeCommand::BookmarkUndo => Some("bookmark_undo"),
            ChromeCommand::BookmarkEdit { .. } => Some("bookmark_edit"),
            ChromeCommand::BookmarkSetIconOnly { .. } => Some("bookmark_icon_only"),
            ChromeCommand::BookmarkFolderRename { .. } => Some("bookmark_folder_rename"),
            ChromeCommand::BookmarkNewFolder { .. } => Some("bookmark_new_folder"),
            ChromeCommand::BookmarkImportSources => Some("bookmark_import_sources"),
            ChromeCommand::BookmarkImport { .. } => Some("bookmark_import"),
            ChromeCommand::BookmarkExport => Some("bookmark_export"),
            ChromeCommand::OpenSettings => Some("open_settings"),
            ChromeCommand::CloseSettings => Some("close_settings"),
            ChromeCommand::CaptureBlurBackdrop => Some("capture_blur_backdrop"),
            ChromeCommand::BrowseDownloadFolder => Some("browse_download_folder"),
            ChromeCommand::SaveSettings { .. } => Some("save_settings"),
            ChromeCommand::SetSitePermission { .. } => Some("set_site_permission"),
            ChromeCommand::SetDefaultPermission { .. } => Some("set_default_permission"),
            ChromeCommand::ReopenTab => Some("reopen_tab"),
            ChromeCommand::WindowDragStart => Some("window_drag"),
            ChromeCommand::WindowClose => Some("window_close"),
            ChromeCommand::WindowMinimize => Some("window_minimize"),
            ChromeCommand::WindowMaximize => Some("window_maximize"),
            ChromeCommand::ThemeToggle => Some("theme_toggle"),
            ChromeCommand::SidebarToggle { .. } => Some("sidebar_toggle"),
            ChromeCommand::FocusAddressBar => Some("focus_address_bar"),
            ChromeCommand::OpenTabSearch => Some("open_tab_search"),
            ChromeCommand::OpenFindBar => Some("open_find_bar"),
            ChromeCommand::GetPageText => Some("get_page_text"),
            ChromeCommand::TranslatePage { .. } => Some("translate_page"),
            ChromeCommand::SplitView { .. } => Some("split_view"),
            ChromeCommand::CloseSplit => Some("close_split"),
            ChromeCommand::OpenDevtools => Some("open_devtools"),
            ChromeCommand::CloseDevtools => Some("close_devtools"),
            ChromeCommand::ResizeDevtools { .. } => None,
            ChromeCommand::InspectElement { .. } => Some("inspect_element"),
            ChromeCommand::InspectPicker => Some("inspect_picker"),
            ChromeCommand::RestartForWebSecurity => Some("restart_for_web_security"),
            ChromeCommand::DevRestart => Some("dev_restart"),
            ChromeCommand::DevOpenDataFolder => Some("dev_open_data_folder"),
            ChromeCommand::DevCopyDiagnostics => Some("dev_copy_diagnostics"),
            ChromeCommand::DevResetOnboarding => Some("dev_reset_onboarding"),
            ChromeCommand::DevTestReport => Some("dev_test_report"),
            ChromeCommand::DevTestCrash => Some("dev_test_crash"),
            ChromeCommand::HistoryClear => Some("history_clear"),
            ChromeCommand::ExportSettings => Some("export_settings"),
            ChromeCommand::ImportSettings { .. } => Some("import_settings"),
            ChromeCommand::OmniboxPick { .. } => Some("omnibox_pick"),
            ChromeCommand::OmniboxSetPref { .. } => Some("omnibox_set_pref"),
            ChromeCommand::RefreshTrends => Some("refresh_trends"),
            ChromeCommand::GetHistoryPage { .. } => Some("get_history_page"),
            ChromeCommand::SaveHistoryView { .. } => Some("save_history_view"),
            ChromeCommand::DeleteMatchingHistory { .. } => Some("delete_matching_history"),
            ChromeCommand::PwdSaveConfirm => Some("password_save_confirm"),
            ChromeCommand::PwdSaveDismiss => Some("password_save_dismiss"),
            ChromeCommand::PwdList => Some("password_list"),
            ChromeCommand::PwdReveal { .. } => Some("password_reveal"),
            ChromeCommand::PwdFill { .. } => Some("password_fill"),
            ChromeCommand::PwdUseGenerated { .. } => Some("password_use_generated"),
            ChromeCommand::PwdImportCsv => Some("password_import_csv"),
            ChromeCommand::ClearSiteData => Some("clear_site_data"),
            ChromeCommand::PwdDelete { .. } => Some("password_delete"),
            ChromeCommand::PasswordSync { .. } => Some("password_sync"),
            ChromeCommand::OpenFile { .. } => Some("open_file"),
            ChromeCommand::RevealFile { .. } => Some("reveal_file"),
            ChromeCommand::DragEdgePeek => Some("drag_edge_peek"),
            ChromeCommand::CheckForUpdate => Some("check_update"),
            ChromeCommand::LoadNeuraFeed => Some("load_neura_feed"),
            ChromeCommand::InstallUpdate => Some("install_update"),
            ChromeCommand::RestartToUpdate => Some("restart_to_update"),
            ChromeCommand::ZoomSet { .. } => Some("zoom_set"),
            ChromeCommand::ZoomReset { .. } => Some("zoom_reset"),
            ChromeCommand::ZoomDelta { .. } => Some("zoom_delta"),
            ChromeCommand::ZoomGlobal { .. } => Some("zoom_global"),
            ChromeCommand::ToggleFullscreen => Some("toggle_fullscreen"),
            ChromeCommand::ContentFullscreenChange { .. } => Some("content_fullscreen_change"),
            ChromeCommand::PeekSidebar => Some("peek_sidebar"),
            ChromeCommand::ClearDownloads => Some("clear_downloads"),
            ChromeCommand::DeleteDownload { .. } => Some("delete_download"),
            ChromeCommand::PauseDownload { .. } => Some("pause_download"),
            ChromeCommand::ResumeDownload { .. } => Some("resume_download"),
            ChromeCommand::KeepDownload { .. } => Some("keep_download"),
            ChromeCommand::CancelDownload { .. } => Some("cancel_download"),
            ChromeCommand::OpenInNewTab { .. } => Some("open_in_new_tab"),
            ChromeCommand::OpenLinkInNewTab { .. } => Some("open_link_in_new_tab"),
            ChromeCommand::ContextMenuSaveImage { .. } => Some("save_image"),
            ChromeCommand::CopyImage { .. } => Some("copy_image"),
            ChromeCommand::ToggleVideoPip { .. } => Some("toggle_video_pip"),
            ChromeCommand::OpenInNewWindow { .. } => Some("open_in_new_window"),
            ChromeCommand::DismissUpdate { .. } => Some("dismiss_update"),
            ChromeCommand::BeginSpotlight => Some("begin_spotlight"),
            ChromeCommand::EndSpotlight => Some("end_spotlight"),
            ChromeCommand::OpenHistoryPanel => Some("open_history_panel"),
            ChromeCommand::OpenBookmarks => Some("open_bookmarks"),
            ChromeCommand::OpenDownloadsPanel => Some("open_downloads_panel"),
            ChromeCommand::SpotlightAiQuery { .. } => Some("spotlight_ai_query"),
            ChromeCommand::TabAudioState { .. } => Some("tab_audio_state"),
            ChromeCommand::MuteTab { .. } => Some("mute_tab"),
            ChromeCommand::WebShortcut { action, .. } => match action {
                WebShortcutAction::Check => None,
                WebShortcutAction::Create => Some("create_web_shortcut"),
                WebShortcutAction::Remove => Some("remove_web_shortcut"),
            },
            ChromeCommand::BeginResize { .. } => Some("begin_resize"),
            ChromeCommand::AdBlockToggleSite => Some("adblock_toggle_site"),
            ChromeCommand::FetchCurrencyRates => Some("fetch_currency_rates"),
            ChromeCommand::OpenIncognito => Some("open_incognito"),
            ChromeCommand::AuthSignUp { .. } => Some("auth_sign_up"),
            ChromeCommand::AuthSignIn { .. } => Some("auth_sign_in"),
            ChromeCommand::AuthSignInGoogle => Some("auth_google"),
            ChromeCommand::AuthSignOut => Some("auth_sign_out"),
            ChromeCommand::AccountUpdateProfile { .. } => Some("account_update_profile"),
            ChromeCommand::AccountSetPhoto { .. } => Some("account_set_photo"),
            ChromeCommand::AccountChangePassword { .. } => Some("account_change_password"),
            ChromeCommand::GetAccountState => Some("get_account_state"),
            ChromeCommand::ChatGptAccount { .. } => Some("chatgpt_account"),
            ChromeCommand::GetOllamaModels => Some("get_ollama_models"),
            ChromeCommand::PermissionDecision { .. } => Some("permission_decision"),
            ChromeCommand::ExternalProtocolDecision { .. } => Some("external_protocol_decision"),
            ChromeCommand::ScriptDialogDecision { .. } => Some("script_dialog_decision"),
            ChromeCommand::BasicAuthDecision { .. } => Some("basic_auth_decision"),
            ChromeCommand::SendReport { .. } => Some("send_report"),
        }
    }

    /// Detailed command name for slow-handler / freeze diagnostics (`MainEventTimer`).
    /// Keeps `report_name()` unchanged so high-frequency internal UI messages are not
    /// promoted into feature-usage reports.
    pub fn perf_label(&self) -> &'static str {
        self.report_name().unwrap_or_else(|| match self {
            ChromeCommand::GetHistory { .. } => "get_history",
            ChromeCommand::OmniboxSuggest { .. } => "omnibox_suggest",
            ChromeCommand::FetchSearchSuggestions { .. } => "fetch_search_suggestions",
            ChromeCommand::GetFileIcons { .. } => "get_file_icons",
            ChromeCommand::SearchTabs { .. } => "search_tabs",
            ChromeCommand::FindInPage { .. } => "find_in_page",
            ChromeCommand::SidebarPeek { .. } => "sidebar_peek",
            ChromeCommand::SidebarAutoClose => "sidebar_auto_close",
            ChromeCommand::SidebarClipWidth { .. } => "sidebar_clip_width",
            ChromeCommand::SidebarFrost { .. } => "sidebar_frost",
            ChromeCommand::SuggestionOverlay { .. } => "suggestion_overlay",
            ChromeCommand::MediaButtonHover { .. } => "media_button_hover",
            ChromeCommand::ChromeReady => "chrome_ready",
            ChromeCommand::ContentPointerDown => "content_pointer_down",
            ChromeCommand::CloseContextMenu => "close_context_menu",
            ChromeCommand::GetBlockedCount => "get_blocked_count",
            ChromeCommand::NewtabPainted { .. } => "newtab_painted",
            ChromeCommand::ResizeDevtools { .. } => "resize_devtools",
            ChromeCommand::WebShortcut { .. } => "check_web_shortcut",
            _ => "chrome_cmd",
        })
    }
}

#[derive(Debug, Clone)]
pub enum AppEvent {
    #[cfg(windows)]
    LegacyDialog {
        tab_id: String,
        instance: uuid::Uuid,
        popup: Option<isize>,
    },
    LegacyUpdate {
        tab_id: String,
        instance: uuid::Uuid,
        page: Option<(String, String, bool, bool)>,
    },
    MediaHover {
        tab_id: String,
        hover: Option<MediaHover>,
    },
    MediaSource {
        browser: bool,
        stem: String,
        tab_id: String,
        page: String,
        url: String,
        token: u32,
        action: MediaAction,
        stream: bool,
    },
    MediaChoices {
        tab_id: String,
        page: String,
        token: u32,
        choices: serde_json::Value,
    },
    MediaStopped(u32, Option<&'static str>),
    MediaPrompting(u32),
    Chrome(ChromeCommand),
    ChromeLoadStarted,
    ChromeReady,
    DevtoolsCommand {
        tab_id: String,
        generation: String,
        message: String,
    },
    DevtoolsEvent {
        tab_id: String,
        generation: String,
        message: String,
    },
    DevtoolsReady {
        tab_id: String,
        generation: String,
    },
    ChatGptAccountState(u64, crate::ai::chatgpt::AccountState),
    OllamaModels(Vec<String>),
    BookmarkSources(Vec<crate::browser::bookmark_import::Source>),
    /// The answer to `GetHistoryPage`, as JSON.
    HistoryPage(String),
    BookmarksExported(Result<String, String>),
    /// Bookmarks read for `BookmarkImport`. None: the user closed the file window.
    BookmarksRead {
        name: String,
        found: Result<Option<crate::browser::bookmark_import::Found>, String>,
    },
    SaveSession {
        id: u64,
    },
    AppPanelSleep {
        id: u64,
    },
    /// Timer-driven safety net: force-dismiss the loading cover if it has obscured
    /// the content WebView for too long (see `COVER_MAX_MS` in main.rs). While the
    /// cover is up the chrome owns the whole window (full-window clip + top
    /// Z-order), so the content is dark and non-interactive; this guarantees it can
    /// never stay stuck even if the normal progress/end/recovery signals never
    /// arrive. `id` is matched against the latest armed watchdog so stale timers
    /// no-op.
    CoverWatchdog {
        id: u64,
    },
    /// Timer-driven fallback for `held_content` in case `NewtabPainted` never arrives
    /// (e.g. `rAF` paused while occluded). Stale `id`s no-op.
    NewtabHoldTimeout {
        id: u64,
    },
    /// Posted right after a deferred WebView2 build inside `MainEventsCleared` so tao
    /// wakes immediately and drains any events buffered during the nested message pump.
    WakeFlush,
    Shortcut {
        code: u32,
    },
    FindResult {
        tab_id: String,
        result: String,
    },
    ContentNav {
        tab_id: String,
        url: String,
        title: String,
    },
    ContentLoadStart {
        tab_id: String,
        url: String,
        native: bool,
        nav_id: u64,
    },
    ContentFirstPaint {
        tab_id: String,
    },
    ContentLoadEnd {
        tab_id: String,
        url: String,
        start_url: String,
        nav_id: u64,
    },
    ContentLoadProgress {
        tab_id: String,
        url: String,
        progress: f64,
    },
    ContentLoadStalled {
        tab_id: String,
        url: String,
        watch: u64,
    },
    /// Early "is this tab black?" probe, fired sooner than the full stall timeout.
    /// Only rebuilds the controller if the active tab never committed a document
    /// (pure black). A committed-but-slow page is left for the gentle stall path.
    ContentBlackProbe {
        tab_id: String,
        url: String,
        watch: u64,
    },
    ContentNavigationFailed {
        original_get: Option<String>,
        tab_id: String,
        url: String,
        status: i32,
        error_page: bool,
        nav_id: u64,
    },
    ContentStrictBlocked {
        tab_id: String,
        url: String,
    },
    UbolSyncComplete {
        generation: u64,
        incognito: bool,
        ready: bool,
    },
    UbolExtensionEnabled {
        generation: u64,
        incognito: bool,
        extension_id: Option<String>,
    },
    UbolSyncTimeout {
        generation: u64,
        incognito: bool,
        /// False: only stop holding pages. True: uBOL will not finish anymore.
        stuck: bool,
    },
    BlockedCount {
        tab_id: String,
        count: Option<u32>,
    },
    /// Turning the ad blocker off finished (or gave up waiting).
    UbolDisabled {
        generation: u64,
        incognito: bool,
    },
    UpgradeHttp {
        tab_id: String,
        url: String,
    },
    HttpsUpgradeFailed {
        tab_id: String,
        https_url: String,
        http_url: String,
    },
    ClearCertificateDecisions,
    ContentMetadata {
        tab_id: String,
        url: String,
        title: String,
        favicon: Option<String>,
        replace: bool,
    },
    FaviconCached {
        domain: String,
        favicon_url: String,
        data_uri: String,
    },
    ContentTitle {
        tab_id: String,
        title: String,
    },
    ContentPageText {
        tab_id: String,
        text: String,
    },
    TranslateUnavailable {
        host: String,
        silent: bool,
        incognito: bool,
    },
    TranslateAvailable {
        host: String,
    },
    /// A content WebView's site requested a browser permission (camera, mic, etc.).
    /// Recorded per-origin so the site-info popover can show only what was actually asked for.
    PermissionRequested {
        origin: String,
        key: String,
    },
    /// A site requested a permission that resolves to "ask". The native handler took
    /// a deferral keyed by `id`; chrome shows a prompt and replies with PermissionDecision.
    PermissionPrompt {
        id: String,
        tab_id: String,
        origin: String,
        key: String,
    },
    /// A content tab or app panel triggered a custom Ventus chrome dialog (external
    /// protocol, JS alert/confirm/prompt/beforeunload, or HTTP auth). Authoritative
    /// URIs and WebView2 deferrals stay in Rust under `id`; `payload` carries display
    /// metadata forwarded to `window.__neura.showNativeDialog`.
    NativeDialogPrompt {
        id: String,
        tab_id: String,
        /// Canonical `scheme://host[:port]` origin for `basic_auth` cross-origin checks.
        auth_origin: Option<String>,
        payload: serde_json::Value,
    },
    /// A tab answered a window- or tab-close `beforeunload` probe, or the probe timed out
    /// (`tab_id: None` for window close; `prompt: false` on timeout).
    BeforeUnloadProbed {
        window: bool,
        gen: u64,
        tab_id: Option<String>,
        prompt: bool,
    },
    PwdFillRequest {
        tab_id: String,
        origin: String,
        field: Option<FieldRect>,
    },
    PwdCapture {
        tab_id: String,
        origin: String,
        username: String,
        password: String,
    },
    /// The page shows a sign-up or change-password form.
    PwdSignupForm {
        tab_id: String,
        origin: String,
        field: Option<FieldRect>,
    },
    /// The page field a password offer hangs under lost focus, scrolled or went away.
    PwdOfferHide {
        tab_id: String,
    },
    /// Windows Hello finished; `error` is None when the user was verified.
    PwdRevealVerified {
        id: String,
        error: Option<String>,
    },
    /// The same check before passwords are shared with other devices.
    PasswordSyncVerified {
        action: String,
        passphrase: String,
        error: Option<String>,
    },
    AiChunk {
        text: String,
        done: bool,
    },
    AiError {
        message: String,
    },
    /// Whether a website now blurs its strip under the floating sidebar.
    SidebarFrostReady {
        tab_id: String,
        ready: bool,
    },
    /// The website dropped its strip, and a frame without it is on screen.
    SidebarFrostGone,
    ContentBlurReady {
        data_url: String,
        from_chrome: bool,
        seq: u64,
        more_pending: bool,
    },
    DownloadStarted {
        id: Option<String>,
        url: String,
        filename: String,
        path: String,
        total: Option<u64>,
        incognito: bool,
    },
    /// Live byte-count update for a native WebView2 download, keyed by the id handed
    /// out in `DownloadStarted`. `total` may still be unknown early in the transfer.
    DownloadProgress {
        id: String,
        received: u64,
        total: Option<u64>,
    },
    /// A native download was paused by the user (WebView2 reports USER_PAUSED).
    DownloadPaused {
        id: String,
    },
    DownloadResume {
        id: String,
    },
    /// WebView2 asked to start a download. Its deferral is parked under `id` until the save
    /// path is known.
    DownloadRequested {
        id: String,
    },
    DownloadReady {
        id: String,
        target: Option<std::path::PathBuf>,
        overwrite: bool,
        accel: Option<crate::browser::accel_download::ProbeResult>,
        referer: String,
    },
    /// The navigation in `tab_id` turned into a download, so no document will ever load.
    /// `source` is the page the tab still shows (blank for a fresh tab).
    DownloadNavigation {
        tab_id: String,
        url: String,
        source: String,
    },
    /// Delayed retry of a first load that aborted. A download aborts its navigation too, so the
    /// retry waits to learn whether one started.
    AbortedNavRetry {
        nav_id: u64,
        retry_url: String,
        tab_id: String,
    },
    /// A native download reached a terminal state. `canceled` distinguishes a user
    /// cancel from a real failure.
    DownloadDone {
        id: String,
        success: bool,
        canceled: bool,
        path: Option<String>,
        /// Set when a risky file waits for the user: whether keeping it replaces an old file.
        review: Option<bool>,
    },
    DownloadCompleted {
        url: String,
        path: Option<String>,
        success: bool,
    },
    /// Result of a "Copy image" operation (Win32 clipboard write).
    CopyImageResult {
        success: bool,
    },
    /// Result of a "Copy image" fetch performed inside the content WebView.
    /// `data` is a base64 data URL when `ok`; otherwise empty and `src` is the
    /// original image URL so the main loop can fall back to a server-side fetch.
    CopyImageData {
        tab_id: String,
        ok: bool,
        data: String,
        src: String,
    },
    /// Result of a "Save image as" fetch performed inside the content WebView.
    /// `data` is a base64 data URL when `ok`; otherwise empty. Matched to the
    /// pending destination path by `id` in the main loop.
    SaveImageData {
        id: String,
        ok: bool,
        data: String,
    },
    UpdateCheckResult {
        available: bool,
        version: String,
        notes: String,
        download_url: String,
    },
    UpdateCheckFailed {
        message: String,
    },
    NeuraFeedLoaded {
        articles: serde_json::Value,
    },
    NeuraFeedFailed {
        message: String,
    },
    TrendsLoaded {
        region: String,
        trends: Vec<crate::browser::omnibox::Trend>,
        fetched_at: i64,
    },
    TrendsFailed {
        region: String,
    },
    SearchSuggestionsLoaded {
        q: String,
        id: u64,
        items: Vec<String>,
    },
    /// Shell icons for `GetFileIcons` keys, as PNG data URLs. An empty URL means
    /// Windows had none, so the row keeps its file type label.
    FileIconsLoaded {
        icons: Vec<(String, String)>,
    },
    /// Whether a page has a desktop shortcut, and what to tell the user (Err for a failure).
    WebShortcutChecked {
        url: String,
        exists: bool,
        message: Option<Result<String, String>>,
    },
    UpdateDownloadProgress {
        received: u64,
        total: u64,
    },
    UpdateDownloaded {
        path: String,
    },
    UpdateDownloadFailed {
        message: String,
    },
    ContentNavState {
        tab_id: String,
        can_back: bool,
        can_forward: bool,
    },
    /// Native WebView2 (browser-process) audio-playing signal for a tab. Unlike the JS
    /// `tab_audio_state` heartbeat it is computed by the browser process, so it is immune
    /// to background-tab timer throttling — this is what keeps a backgrounded media tab
    /// (e.g. a YouTube livestream in another tab) from being put to sleep.
    ContentAudioPlaying {
        tab_id: String,
        playing: bool,
    },
    ContentContextMenu {
        tab_id: String,
        x: f64,
        y: f64,
        link_url: String,
        image_src: String,
        selected_text: String,
        page_url: String,
        can_back: bool,
        editor: Option<TextEditContext>,
        from_subframe: bool,
        has_video: bool,
        video_in_pip: bool,
        /// What can be downloaded here. `None` until the page was asked.
        media: Option<serde_json::Value>,
    },
    /// The page's answer for the right-click menu that waits under this ID.
    MenuMedia {
        menu: uuid::Uuid,
        media: serde_json::Value,
    },
    AgentRequest(crate::runtime::AgentRequest),
    /// An outside app's session is over. Carries the AI run it belonged to.
    OutsideAgentEnded {
        generation: usize,
        /// No other app has permission.
        last: bool,
    },
    /// Agent loop → chrome UI: display a tool call in the AI sidebar
    AiToolCallDisplay {
        label: String,
    },
    /// Agent loop → main thread: persist the completed exchange to ai_messages
    AiSaveMessages {
        user_text: String,
        assistant_text: String,
        attachments: Vec<crate::ai::AiAttachment>,
    },
    /// Anything an AI run sends. `current` is the run its chat is on now.
    AiRun {
        run: usize,
        current: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        event: Box<AppEvent>,
    },
    /// Spotlight AI answer chunk (streamed back from the AI task)
    SpotlightAiChunk {
        text: String,
        done: bool,
    },
    /// Spotlight AI answer error
    SpotlightAiError {
        message: String,
    },
    CurrencyRatesLoaded {
        rates: serde_json::Value,
    },
    CurrencyRatesFailed,
    /// WebView2 renderer process for a specific tab crashed or became unresponsive.
    /// The main thread auto-reloads the tab so the user doesn't see a permanent blank page.
    ContentProcessFailed {
        tab_id: String,
        fatal: bool,
    },
    /// Shared WebView2 browser process (`msedgewebview2.exe`) exited unexpectedly (`kind=0`).
    /// For normal tabs, save session and relaunch cleanly with `--restore-session`; for
    /// incognito tabs, reset only the isolated incognito context.
    BrowserProcessExited {
        exit_code: i32,
        incognito: bool,
    },
    /// A page lost files it was downloading when the network process crashed
    ContentLostFiles {
        tab_id: String,
    },
    NetworkServiceExited {
        incognito: bool,
    },
    /// A sized popup (OAuth, share, payment) was requested. The main loop pops one
    /// pending popup per turn and starts building its Ventus-wrapped window asynchronously.
    CreatePopupWindow,
    /// Both WebView2 controllers for an asynchronously built popup window have settled.
    PopupWebViewReady {
        id: u64,
    },
    /// Safety timeout for an asynchronously built popup window so a stalled WebView2
    /// controller can never hold `ICoreWebView2Deferral` and freeze the opener indefinitely.
    PopupBuildTimeout {
        id: u64,
    },
    /// A new window for blob:/data: content was requested. These can't be reopened by url
    /// in a fresh tab, so the main loop drains the handoff queue and hands each one a real
    /// content WebView (via SetNewWindow) that lives as a normal tab.
    CreateTabFromHandoff,
    /// User requested a close via the title bar or system menu.
    PopupDismiss {
        id: u64,
    },
    /// WebView2 is ready to release this popup.
    PopupClose {
        id: u64,
    },
    AutoPipReady {
        generation: u64,
        tab_id: String,
        origin: String,
    },
    PipPermission {
        id: u64,
        choice: String,
    },
    /// Begin moving a wrapped popup window (top-bar drag).
    PopupDrag {
        id: u64,
    },
    /// Close a Document PiP window, focus Ventus, and switch to its opener tab.
    PopupReturnToTab {
        id: u64,
    },
    /// The popup's content navigated; update its top-bar origin display.
    PopupUrlChanged {
        id: u64,
        url: String,
    },
    AuthApplied {
        session: AuthSession,
        profile: UserProfile,
        message: String,
    },
    AuthError {
        message: String,
    },
    /// The account `uid` has something new, or caught up. See cloud/engine.rs.
    Synced {
        uid: String,
        news: crate::cloud::engine::News,
    },
    SyncPush,
    ReportSent {
        ok: bool,
    },
    /// A page created a web Notification (intercepted by the content JS shim). Shown as a
    /// native Windows toast instead of WebView2's default banner.
    WebNotification {
        tab_id: String,
        id: String,
        title: String,
        body: String,
        icon: String,
        origin: String,
        silent: bool,
    },
    WebNotificationReady {
        tab_id: String,
        id: String,
        title: String,
        body: String,
        site: String,
        icon: String,
        origin: String,
        silent: bool,
    },
    ChatGptResponseReady {
        tab_id: String,
        origin: String,
    },
    /// The cursor (or a link drag) reached the left edge of a content page. The runtime
    /// opens the auto-hide sidebar only if that page is the active tab at the window edge.
    ContentEdgePeek {
        tab_id: String,
    },
    /// The edge watch saw the cursor arrive at the window's left edge, below the toolbar.
    WindowEdgePeek,
    /// The page called notification.close() — dismiss the matching toast.
    WebNotificationClose {
        tab_id: String,
        id: String,
    },
    /// Another launch (a double-clicked file or link) handed its page to this window.
    ShowWindow,
    /// The user clicked a native toast — focus the tab and fire the notification's onclick.
    NotificationClicked {
        tab_id: String,
        id: String,
    },
    /// A native toast was dismissed — fire the notification's onclose.
    NotificationClosed {
        tab_id: String,
        id: String,
    },
    /// Content tab reported updated MediaSession / HTML5 media metadata for Windows SMTC.
    MediaSessionUpdate(crate::smtc::MediaSessionUpdate),
    /// Sanitized SMTC artwork bytes fetched asynchronously in Rust.
    MediaArtworkReady {
        tab_id: String,
        url: String,
        png: Option<Vec<u8>>,
    },
    /// User pressed a Windows SMTC media button (play, pause, nexttrack, previoustrack, stop).
    MediaKeyAction {
        action: String,
    },
}

impl AppEvent {
    /// Unwraps what an AI run sent. None once that run was stopped or replaced.
    pub fn from_current_run(self) -> Option<Self> {
        match self {
            AppEvent::AiRun {
                run,
                current,
                event,
            } => (current.load(std::sync::atomic::Ordering::SeqCst) == run).then_some(*event),
            event => Some(event),
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            AppEvent::Chrome(_) => "chrome_cmd",
            AppEvent::ChromeLoadStarted => "chrome_load_started",
            AppEvent::ChromeReady => "chrome_ready",
            #[cfg(windows)]
            AppEvent::LegacyDialog { .. } => "legacy_dialog",
            AppEvent::LegacyUpdate { .. } => "legacy_update",
            AppEvent::DevtoolsCommand { .. } => "devtools_command",
            AppEvent::DevtoolsEvent { .. } => "devtools_event",
            AppEvent::DevtoolsReady { .. } => "devtools_ready",
            AppEvent::SaveSession { .. } => "save_session",
            AppEvent::ChatGptAccountState(..) => "chatgpt_account_state",
            AppEvent::OllamaModels(_) => "ollama_models",
            AppEvent::BookmarkSources(_) => "bookmark_sources",
            AppEvent::BookmarksExported(_) => "bookmarks_exported",
            AppEvent::HistoryPage(_) => "history_page",
            AppEvent::BookmarksRead { .. } => "bookmarks_read",
            AppEvent::AppPanelSleep { .. } => "app_panel_sleep",
            AppEvent::CoverWatchdog { .. } => "cover_watchdog",
            AppEvent::NewtabHoldTimeout { .. } => "newtab_hold_timeout",
            AppEvent::Shortcut { .. } => "shortcut",
            AppEvent::FindResult { .. } => "find_result",
            AppEvent::ContentNav { .. } => "content_nav",
            AppEvent::ContentLoadStart { .. } => "content_load_start",
            AppEvent::ContentFirstPaint { .. } => "content_first_paint",
            AppEvent::ContentLoadEnd { .. } => "content_load_end",
            AppEvent::ContentLoadProgress { .. } => "content_load_progress",
            AppEvent::ContentLoadStalled { .. } => "content_load_stalled",
            AppEvent::ContentBlackProbe { .. } => "content_black_probe",
            AppEvent::ContentNavigationFailed { .. } => "content_navigation_failed",
            AppEvent::ContentStrictBlocked { .. } => "content_strict_blocked",
            AppEvent::UbolSyncComplete { .. } => "ubol_sync_complete",
            AppEvent::UbolExtensionEnabled { .. } => "ubol_extension_enabled",
            AppEvent::UbolSyncTimeout { .. } => "ubol_sync_timeout",
            AppEvent::BlockedCount { .. } => "blocked_count",
            AppEvent::UbolDisabled { .. } => "ubol_disabled",
            AppEvent::UpgradeHttp { .. } => "upgrade_http",
            AppEvent::HttpsUpgradeFailed { .. } => "https_upgrade_failed",
            AppEvent::ClearCertificateDecisions => "clear_certificate_decisions",
            AppEvent::ContentMetadata { .. } => "content_metadata",
            AppEvent::FaviconCached { .. } => "favicon_cached",
            AppEvent::ContentTitle { .. } => "content_title",
            AppEvent::ContentPageText { .. } => "content_page_text",
            AppEvent::TranslateUnavailable { .. } => "translate_unavailable",
            AppEvent::TranslateAvailable { .. } => "translate_available",
            AppEvent::PermissionRequested { .. } => "permission_requested",
            AppEvent::PermissionPrompt { .. } => "permission_prompt",
            AppEvent::NativeDialogPrompt { .. } => "native_dialog_prompt",
            AppEvent::BeforeUnloadProbed { .. } => "before_unload_probed",
            AppEvent::PwdFillRequest { .. } => "pwd_fill_request",
            AppEvent::PwdCapture { .. } => "pwd_capture",
            AppEvent::PwdRevealVerified { .. } => "pwd_reveal_verified",
            AppEvent::PasswordSyncVerified { .. } => "password_sync_verified",
            AppEvent::PwdSignupForm { .. } => "pwd_signup_form",
            AppEvent::PwdOfferHide { .. } => "pwd_offer_hide",
            AppEvent::AiRun { event, .. } => event.label(),
            AppEvent::AiChunk { .. } => "ai_chunk",
            AppEvent::AiError { .. } => "ai_error",
            AppEvent::SidebarFrostReady { .. } => "sidebar_frost_ready",
            AppEvent::SidebarFrostGone => "sidebar_frost_gone",
            AppEvent::ContentBlurReady { .. } => "content_blur_ready",
            AppEvent::DownloadStarted { .. } => "download_started",
            AppEvent::DownloadProgress { .. } => "download_progress",
            AppEvent::DownloadPaused { .. } => "download_paused",
            AppEvent::DownloadResume { .. } => "download_resume",
            AppEvent::DownloadRequested { .. } => "download_requested",
            AppEvent::MediaHover { .. } => "media_hover",
            AppEvent::MediaSource { .. } => "media_source",
            AppEvent::MediaChoices { .. } => "media_choices",
            AppEvent::MediaStopped(..) => "media_stopped",
            AppEvent::MediaPrompting(..) => "media_prompting",
            AppEvent::DownloadReady { .. } => "download_ready",
            AppEvent::DownloadNavigation { .. } => "download_navigation",
            AppEvent::AbortedNavRetry { .. } => "aborted_nav_retry",
            AppEvent::DownloadDone { .. } => "download_done",
            AppEvent::DownloadCompleted { .. } => "download_completed",
            AppEvent::CopyImageResult { .. } => "copy_image_result",
            AppEvent::CopyImageData { .. } => "copy_image_data",
            AppEvent::SaveImageData { .. } => "save_image_data",
            AppEvent::UpdateCheckResult { .. } => "update_check_result",
            AppEvent::UpdateCheckFailed { .. } => "update_check_failed",
            AppEvent::NeuraFeedLoaded { .. } => "neura_feed_loaded",
            AppEvent::NeuraFeedFailed { .. } => "neura_feed_failed",
            AppEvent::TrendsLoaded { .. } => "trends_loaded",
            AppEvent::TrendsFailed { .. } => "trends_failed",
            AppEvent::SearchSuggestionsLoaded { .. } => "search_suggestions_loaded",
            AppEvent::FileIconsLoaded { .. } => "file_icons_loaded",
            AppEvent::WebShortcutChecked { .. } => "web_shortcut_checked",
            AppEvent::UpdateDownloadProgress { .. } => "update_download_progress",
            AppEvent::UpdateDownloaded { .. } => "update_downloaded",
            AppEvent::UpdateDownloadFailed { .. } => "update_download_failed",
            AppEvent::ContentNavState { .. } => "content_nav_state",
            AppEvent::ContentAudioPlaying { .. } => "content_audio_playing",
            AppEvent::ContentContextMenu { .. } => "content_context_menu",
            AppEvent::MenuMedia { .. } => "menu_media",
            AppEvent::AgentRequest(_) => "agent_request",
            AppEvent::OutsideAgentEnded { .. } => "outside_agent_ended",
            AppEvent::AiToolCallDisplay { .. } => "ai_tool_call_display",
            AppEvent::AiSaveMessages { .. } => "ai_save_messages",
            AppEvent::SpotlightAiChunk { .. } => "spotlight_ai_chunk",
            AppEvent::SpotlightAiError { .. } => "spotlight_ai_error",
            AppEvent::CurrencyRatesLoaded { .. } => "currency_rates_loaded",
            AppEvent::CurrencyRatesFailed => "currency_rates_failed",
            AppEvent::ContentProcessFailed { .. } => "content_process_failed",
            AppEvent::BrowserProcessExited { .. } => "browser_process_exited",
            AppEvent::ContentLostFiles { .. } => "content_lost_files",
            AppEvent::NetworkServiceExited { .. } => "network_service_exited",
            AppEvent::CreatePopupWindow => "create_popup_window",
            AppEvent::PopupWebViewReady { .. } => "popup_webview_ready",
            AppEvent::PopupBuildTimeout { .. } => "popup_build_timeout",
            AppEvent::CreateTabFromHandoff => "create_tab_from_handoff",
            AppEvent::PopupDismiss { .. } => "popup_dismiss",
            AppEvent::PopupClose { .. } => "popup_close",
            AppEvent::AutoPipReady { .. } => "auto_pip_ready",
            AppEvent::PipPermission { .. } => "pip_permission",
            AppEvent::PopupDrag { .. } => "popup_drag",
            AppEvent::PopupReturnToTab { .. } => "popup_return_to_tab",
            AppEvent::PopupUrlChanged { .. } => "popup_url_changed",
            AppEvent::AuthApplied { .. } => "auth_applied",
            AppEvent::AuthError { .. } => "auth_error",
            AppEvent::Synced { .. } => "synced",
            AppEvent::SyncPush => "sync_push",
            AppEvent::ReportSent { .. } => "report_sent",
            AppEvent::WebNotification { .. } => "web_notification",
            AppEvent::WebNotificationReady { .. } => "web_notification_ready",
            AppEvent::ChatGptResponseReady { .. } => "chatgpt_response_ready",
            AppEvent::ContentEdgePeek { .. } => "content_edge_peek",
            AppEvent::WindowEdgePeek => "window_edge_peek",
            AppEvent::WebNotificationClose { .. } => "web_notification_close",
            AppEvent::ShowWindow => "show_window",
            AppEvent::NotificationClicked { .. } => "notification_clicked",
            AppEvent::NotificationClosed { .. } => "notification_closed",
            AppEvent::MediaSessionUpdate(_) => "media_session_update",
            AppEvent::MediaArtworkReady { .. } => "media_artwork_ready",
            AppEvent::MediaKeyAction { .. } => "media_key_action",
            AppEvent::WakeFlush => "wake_flush",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::FieldRect;
    use serde_json::json;

    #[test]
    fn answers_queued_by_a_replaced_ai_run_are_dropped() {
        use super::AppEvent;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let current = std::sync::Arc::new(AtomicUsize::new(1));
        let sent = AppEvent::AiRun {
            run: 1,
            current: current.clone(),
            event: Box::new(AppEvent::AiChunk {
                text: "secret".into(),
                done: false,
            }),
        };
        let now = sent.clone().from_current_run();
        assert!(matches!(now, Some(AppEvent::AiChunk { text, .. }) if text == "secret"));
        current.fetch_add(1, Ordering::SeqCst);
        assert!(sent.from_current_run().is_none());
        assert!(AppEvent::CurrencyRatesFailed.from_current_run().is_some());
    }

    #[test]
    fn perf_label_names_high_frequency_commands_without_changing_report_name() {
        use super::{ChromeCommand, WebShortcutAction};
        assert_eq!(ChromeCommand::GetBlockedCount.report_name(), None);
        assert_eq!(
            ChromeCommand::GetBlockedCount.perf_label(),
            "get_blocked_count"
        );
        assert_eq!(
            ChromeCommand::SidebarPeek {
                visible: true,
                pinned: false
            }
            .perf_label(),
            "sidebar_peek"
        );
        assert_eq!(
            ChromeCommand::WebShortcut {
                tab_id: "t1".into(),
                action: WebShortcutAction::Check,
            }
            .perf_label(),
            "check_web_shortcut"
        );
        assert_eq!(
            ChromeCommand::SwitchTab { id: "t1".into() }.perf_label(),
            "switch_tab"
        );
    }

    #[test]
    fn field_rect_from_page_keeps_only_sane_boxes() {
        let ok = FieldRect::from_page(
            &json!({"left": -4.0, "top": 120.5, "width": 200.0, "height": 28.0}),
        );
        assert!(ok.is_some_and(|r| r.top == 120.5 && r.left == -4.0));
        for bad in [
            json!(null),
            json!({"left": 0, "top": 0, "width": 0, "height": 20}),
            json!({"left": 1e9, "top": 0, "width": 20, "height": 20}),
            json!({"left": 0, "top": 0, "width": 200, "height": 500}),
            json!({"left": 0, "top": 0, "width": 20}),
            json!({"left": "0", "top": 0, "width": 20, "height": 20}),
        ] {
            assert!(FieldRect::from_page(&bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn toggle_video_pip_command_deserializes() {
        use super::ChromeCommand;
        let cmd: ChromeCommand =
            serde_json::from_str(r#"{"cmd":"toggle_video_pip","tab_id":"tab-42"}"#).unwrap();
        assert!(matches!(cmd, ChromeCommand::ToggleVideoPip { tab_id } if tab_id == "tab-42"));
    }
}
