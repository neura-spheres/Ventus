# Ventus — Claude Context File

> **Read `AGENTS.md` before writing any code.** It is the full agent guide (source map, IPC contract, layout rules, persistence). If a local `RULES.md` exists, read it too; it is not checked in. Otherwise match the style of the surrounding code.

Rust desktop browser for Windows. Frameless window, Zen Browser-inspired UI, AI sidebar.
Stack: Tao 0.28, Wry 0.38.2 + webview2-com 0.29 (both patched copies in `vendor/`), WebView2, SQLite (rusqlite), Tokio.

---

## Architecture: Two-Layer WebView System

The most critical architectural concept. Two kinds of WebViews co-exist as Win32 child HWNDs.

**Chrome WebView** — full-window, transparent (`with_transparent(true)`; debug builds can force it opaque with `settings.dev.opaque_chrome`).
- Contains all UI: toolbar, tabs, sidebar, AI sidebar, app sidebar, settings, new-tab page, popovers, overlays.
- `SetWindowRgn` clips it to the UI regions (toolbar rows + sidebar column + optional AI/app panels + floating popover rects). Outside the clip, mouse input and painting fall through to the content WebViews.

**Content WebViews** — one per tab, rect `layout.content` from `AppLayout::calculate()`.
- Built by `build_content_webview()` in `src/runtime/webviews.rs`.
- `neura://` pages (new tab, errors, settings pages) are rendered by chrome and have no active content WebView.

**Z-order is dynamic** (`sync_content_z_order()` in `src/runtime/layout.rs`):
- `chrome_needs_top(state)` → chrome HWND raised to top. True when `chrome_owns_content()` (settings/onboarding overlay, spotlight, loading cover, or a `neura://` page) or any popover rect is registered, or the AI or app sidebar is open, or `sidebar_floats()` (unpinned auto-hide sidebar open).
- Otherwise the active content HWND is raised above chrome so normal pages stay interactable.

**Single WebView2 environment (critical)**: The chrome WebView and all normal content tabs (+ popups) share ONE `WebContext` (`content_web_context`, profile `webview_data`). The context is created BEFORE the chrome builder, and chrome attaches via `.with_web_context(...)`. WRY caches the `ICoreWebView2Environment` on the context and reuses it for every later WebView, so there is a SINGLE `msedgewebview2.exe` browser process tree under `ventus.exe`. **Never build a WebView without a shared `WebContext`** — a context-less `WebViewBuilder` makes WRY create a second environment (default `<exe>.WebView2` dir) = a duplicate process tree. Incognito tabs intentionally use a separate `incognito_web_context` (ephemeral profile). Because chrome shares the env, browser args (DoH, 3p-cookie block) can't be swapped at runtime — `TabAction::ApplyWebSecurity` relaunches the app (`relaunch_self`). On exit, `close_chrome_controller()` runs before `shutdown_webview2()` so the shared browser process flushes its cookie DB before `process::exit()`.

---

## Key Files

| File | Purpose |
|------|---------|
| `src/main.rs` | Binary entry point, calls `runtime::run()` |
| `src/runtime/mod.rs` | Runtime setup, shared constants, window + WebContext + chrome creation; `include!`s the other runtime files into one module |
| `src/runtime/event_loop.rs` | Tao event callback and `TabAction` execution |
| `src/runtime/layout.rs` | `AppLayout`, chrome clip, z-order, content bounds, edge watch, popup shadows, uBOL gating, load watches |
| `src/runtime/webviews.rs` | Content WebView creation, browser args, tab sleep/discard, settings load |
| `src/runtime/native_events.rs` | Navigation, popups/new windows, accelerators |
| `src/runtime/scripts.rs` | Init scripts injected into content pages |
| `src/runtime/assistant.rs` | AI agent loop and streaming |
| `src/runtime/control.rs` | Outside control: MCP server on a private Windows pipe, runs tools through `BrowserAgent` (see `docs/AI_APPS.md`) |
| `src/runtime/outside_tools.rs` | Tools for outside AI apps: screenshots, mouse, keyboard, page code, console, uploads |
| `src/utils/ai_apps.rs` | Connects AI apps by editing only the `ventus` entry in their settings, and installs `skills/ventus/SKILL.md` |
| `src/bin/ventus-cli.rs` | Terminal commands and the stdio MCP bridge to that pipe |
| `src/app.rs` | `AppState`, `ChromeCommand` handlers (`handle_chrome_command`), `handle_app_event_inner`, `TabAction` |
| `src/ui/chrome.rs` | Chrome document loader (`chrome_html()`), `ChromeRows`, and Rust tests for chrome.html |
| `src/ui/chrome.html` | Entire browser UI (HTML/CSS/JS, ~19k lines) compiled into the app |
| `src/ui/events.rs` | `ChromeCommand` (JS→Rust IPC), `AppEvent` (Rust events) |
| `src/browser/` | Tabs, workspaces, omnibox, navigation, search engines, downloads, split view, extensions |
| `src/browser/bookmark_import.rs` | Finds and reads bookmarks of other browsers and exported HTML files; `repositories::import_bookmarks` saves them |
| `scripts/test-bookmark-folders.py` | Works on nested bookmark folders in a real debug build with a throwaway profile |
| `src/storage/` | SQLite migrations + repositories, settings, keychain, passwords |
| `src/ai/` | Providers (OpenAI/OpenRouter, Anthropic, Gemini, Ollama) + browser tools |
| `src/cloud/` | Account auth, sync, crash/error reports |
| `src/adblock/` | uBlock Origin Lite wrapper + site exceptions |
| `src/updater.rs` | GitHub release checker + .bat-based self-update |
| `src/config.rs` | `AppSettings`, `SidebarMode`, `TabLayout` |

---

## Layout Engine (`src/runtime/layout.rs`)

`AppLayout::calculate()` is the single source of truth for geometry. `LayoutConfig` is built in `src/runtime/mod.rs`:

```
sidebar_expanded_w = settings.sidebar_width
sidebar_collapsed_w = 52
ai_sidebar_w = 340   (min_ai_sidebar_w = 280)
app_sidebar_w = 380  (app_header_h = 46)
min_content_w = 320
```

Toolbar height is not fixed: it is `ChromeRows::for_state(state).total()` (tab row + toolbar row + optional bookmarks bar; see `src/ui/chrome.rs`).

Sidebar width (`sidebar_css_w`, CSS px; expanded is capped at `win_w - min_content_w`):
- Horizontal tab layout → `0`
- Auto-hide + pinned → expanded (solid, pushes content)
- Auto-hide + unpinned → `0` (floating overlay, content full width)
- Compact mode or collapsed → `52`
- Otherwise → expanded (live `sidebar_clip_w_override` from JS during slide/resize)

`content_x = sidebar_w`; content width subtracts sidebar + AI + app panel widths; DevTools dock takes height from the bottom of content.

`clip_sidebar_w` = `sidebar_w`, except auto-hide unpinned: the full expanded width from the first frame of the slide until it is gone, else `0`.

Horizontal tabs + `SidebarMode::AutoHide` on a web page (`AppState::top_bar_auto_hides()`): `toolbar_h` is `0` and the whole top bar floats over the page; `clip_toolbar_h` is its full height while it is open, else `0`.

Full content fullscreen returns a layout with no chrome at all.

---

## AppState (src/app.rs)

`AppState` has ~100 fields; read the struct rather than trusting a copy here. Layout-relevant ones:
`tab_manager`, `settings`, `sidebar_collapsed`, `sidebar_auto_hide_open`, `sidebar_pinned`, `sidebar_clip_w_override`, `ai_sidebar_open`, `app_sidebar_open`, `app_panel_active`, `chrome_overlay_open`, `spotlight_open`, `content_cover_open`, `held_content`, `suggestion_overlay_rects` (map of popover id → `ChromeClipRect`), `devtools_tabs`, `content_fullscreen`, `minimized`.

---

## TabAction Flow

`handle_app_event_inner()` in `app.rs` returns `Option<TabAction>`; `src/runtime/event_loop.rs` executes it because the runtime owns the WebViews. Common ones:

- `SyncViews` → full `apply_layout()` (content bounds + chrome clip + z-order)
- `SyncClipOnly` / `SyncSidebarClip` / `SyncSidebarWidth` → clip-only updates during peeks and slides
- `Create { .. }` / `Remove` / `RemoveMany` → build or drop content WebViews
- `ContentNavigate(url)` / `ContentGoBack` / `ContentGoForward` / `ReloadContent` / `UserReload`
- `ContentScript(js)` / `ContentScriptOnTab { .. }`
- `RebuildContent` / `DropContent` / `ShowErrorPage` → load recovery
- `ApplyWebSecurity` → relaunch; `DownloadUpdate` / `ApplyUpdate` → updater

See the `TabAction` enum for the full list (~50 variants).

---

## Chrome Clip Region (`set_chrome_clip_region` in `src/runtime/layout.rs`)

Called only from `sync_chrome_clip()`. `overlay_open = chrome_owns_content(state)`.
- `overlay_open=true` → full-window region.
- otherwise → toolbar rows OR sidebar column OR AI/app panels OR every floating rect (popovers registered via `SuggestionOverlay`, DevTools header/divider).
- `SetWindowRgn` is called with `bRedraw=false`.

Popovers that extend over web content must send `SuggestionOverlay` with their bounds (plus a halo matching their real box-shadow) or they get clipped and can't be clicked.

---

## Sidebar Auto-Hide System

With horizontal tabs the same state, IPC and JS functions drive the top bar instead (top edge opens it, never pinned, no frost). `setLayout()` adds `.bar-auto-hide` while it floats. It unrolls with `clip-path` instead of sliding, because popups are placed by measuring its buttons.

**Opening**: a native `edge-watch` thread (`spawn_edge_watch` / `sync_edge_watch` in `layout.rs`) watches the window's left edge and sends `AppEvent::WindowEdgePeek`; content pages also report `ContentEdgePeek`. This works even over pages that swallow mouse events (Meet, loading pages).

**JS side** (`src/ui/chrome.html`):
- `sidebarPeeking` / `sidebarPinned` — module-level state
- `showFloatingSidebar(pin)` → `.sidebar-floating-open` → slide-in → `SidebarPeek{visible:true, pinned}`
- `_doHideSidebar()` → slide-out → `SidebarPeek{visible:false, pinned:false}`
- `window.__neura.closeSidebar()` — called by Rust; respects `sidebarPinned`
- `SidebarClipWidth` streams the live edge while the other sidebar modes change width; the auto-hide slide needs no streaming
- Glass blur: two WebViews cannot animate in step, so only `#sidebar` moves. It carries a blurred picture of the page (`#sidebar-still`, or a plain tint without one). After the slide the website blurs itself underneath (`sidebar_frost_script`, `<ventus-frost>`), and the picture fades on `sidebarFrostReady`. Closing covers first, removes the strip, then slides out on `sidebarFrostGone` (300 ms at most)

**Rust side** (`app.rs`):
- `SidebarPeek{visible, pinned}` → updates `sidebar_auto_hide_open` + `sidebar_pinned`; pinned change → `SyncViews`, else clip-only
- `SidebarAutoClose` → calls `closeSidebar()` if peeking and not pinned

**Closing**: `WM_MOUSELEAVE` never fires across the clip boundary (content is a sibling HWND), so the content init script (`src/runtime/scripts.rs`) sends `{"cmd":"sidebar_auto_close"}` on `mousemove` (throttled 300ms, ignored within 5px of the left edge) and on `dragend`.

---

## IPC Protocol

**JS → Rust**: `send('PascalCase', data)` converts to snake_case and posts `{cmd: "snake_case", ...data}`. Serde deserializes via `#[serde(tag = "cmd", rename_all = "snake_case")]` on `ChromeCommand`. Add new commands to `ChromeCommand` and handle them in `app.rs`; WebView work goes back to the runtime as a `TabAction`.

**Rust → JS**: `chrome.evaluate_script("window.__neura && window.__neura.METHOD(args)")` or `push_state_to_chrome()` → `chrome_state_json()` → `window.__neura.setState(json)` → `render()`.

Key `window.__neura` methods: `setState`, `setLayout`, `appendAiChunk`, `setUrl`, `setHistory`, `setBookmarked`, `updateNavState`, `closeSidebar`, `setUpdateState`, `showOnboarding`, `showError` / `showSuccess`.

---

## New Tab Page

`neura://newtab` (and `about:blank`) is rendered by chrome in `#newtab-placeholder`, not a content WebView. `checkNewtabPlaceholder(url)` controls visibility and `renderNewtabShortcuts()` fills quick links. When switching from a web page to a new tab, `held_content` keeps the old page visible until chrome reports `NewtabPainted` (or `NewtabHoldTimeout`) so the dark window background never flashes.

---

## Updater (src/updater.rs)

- `GITHUB_OWNER = "neura-spheres"`, `GITHUB_REPO = "Ventus"`, `CURRENT_VERSION = crate::version::APP_VERSION`
- `check_latest()` → GitHub `/releases/latest` → semver compare → picks the `.exe` asset (installer or portable)
- Download streams to `%TEMP%`; `apply_update()` writes `%TEMP%\ventus-update.bat`, which waits for the old PID to exit, installs (runs the setup or copies the exe, retrying a few times), then restarts Ventus.

---

## Settings Persistence

Settings saved via `SaveSettings{key, value}` → `handle_save_settings()` in `app.rs`. The full `AppSettings` struct is persisted as JSON under `app_settings`, and saves only write keys changed since this window last loaded them (`settings_saved`) so windows don't overwrite each other. The filters of the History page are not in it: they have their own `history_view` row (`SaveHistoryView`), which updates and sync leave alone. Layout-affecting keys (`sidebar_mode`, `theme`, tab layout, etc.) return `SyncViews`.

---

## Lessons From Past Bugs

1. Chrome state JSON keys must be snake_case — JS expects them.
2. `evaluate_script` before chrome finishes loading is lost; initial state goes through `with_initialization_script` + `__neura_pending_state`.
3. IPC `cmd` values must be snake_case or serde rejects them.
4. Explorer reveal needs a single arg: `.arg(format!("/select,{}", path))`.
5. Sidebar stuck open: fixed by content-page `sidebar_auto_close` IPC (see above).
6. Clip halos must match the element's actual shadow variable, or the shadow is hard-cut.
7. Settings reset after updates: a setting that came with the update was saved as `null`, so the next start could not read the copy and used defaults for everything. The account only restores synced settings, so Developer mode, beta, AI apps, privacy and downloads stayed lost. Read the stored copy with `AppSettings::from_stored`, which gives up only the unreadable value.
8. Glass needs the page behind it: a `filter`, `backdrop-filter` or `opacity` on a parent hides it. Over a website the blur is a picture (`#popup-blur-stage`), so a new glass popup needs an entry in `_popupBlurRects`.
9. A bookmark folder's `parent_id` must not change once it is saved: phones and older versions sync the old value back. `move_bookmark_items` remakes the folder with new IDs instead and returns old → new.
10. Wry injects `window.ipc` into every page. It must stay `configurable: true` (patched in `vendor/wry-0.38.2/src/webview2/mod.rs`): a non-configurable global turns any page script with a top-level `let/const/class ipc` into a SyntaxError (broke Google Docs). Always call it as `window.ipc`, never bare `ipc`. Test: `node --test scripts/test-ipc-bridge.cjs`.

---

## Build

```powershell
cargo build           # dev
cargo build --release # release (lto=true, strip=true, opt-level=3)
```

Binary: `target/release/ventus.exe`
Version: `config.yaml` (must match `Cargo.toml` and the release tag)
Data dir: `utils::platform::data_dir()` → `ProjectDirs("com","neura","NeuraBrowser")` = `%APPDATA%\neura\NeuraBrowser\data`. Debug builds honor `VENTUS_DATA_DIR` for a throwaway profile.
