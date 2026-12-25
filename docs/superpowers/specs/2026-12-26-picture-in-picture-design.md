# Picture-in-Picture Design (Document PiP + Video PiP)

**Date:** 2026-12-26  
**Scope:** Native Document Picture-in-Picture window support (e.g., Google Meet) and right-click Video Picture-in-Picture support (HTML5 `<video>`, YouTube, cross-origin iframes) in Ventus on Windows/WebView2.

---

## 1. Problem & Goals

When a web application such as Google Meet calls `window.documentPictureInPicture.requestWindow(...)`, WebView2 opens an `about:blank` window that currently falls through Ventus's `NewWindowRequested` handling (and lacks a PiP host). As a result, WebView2 displays its raw native OS popup window showing an `about:blank` title bar, an `(i) about:blank` read-only address bar, and standard `- □ ×` window chrome without always-on-top behavior or return-to-tab controls.

Separately, because Ventus suppresses WebView2's built-in context menu and renders a custom chrome context menu, users have no right-click **Picture-in-Picture** option on HTML5 `<video>` elements (and right-clicking `<video>` currently populates `imageSrc`, showing bogus image menu actions).

### Goals
1. **Document PiP window:** Present `documentPictureInPicture.requestWindow(...)` in a compact, frameless, always-on-top, resizable Ventus PiP window positioned at the bottom-right of the active monitor work area, displaying the opener site's verified origin, a **Back to tab** button (unless disallowed by the page), and a **Close** button.
2. **Prevent raw `about:blank` popup leaks:** Any non-PiP `about:blank`/empty-URL popup that currently falls through unhandled is wrapped in `PopupKind::Standard` rather than spawning WebView2's default OS popup.
3. **Video PiP via context menu:** Show **Picture-in-Picture** / **Exit Picture-in-Picture** when right-clicking a PiP-eligible `<video>` (including through player overlays such as YouTube on double right-click, and inside cross-origin iframes via WebView2's native context command).

### Non-Goals (YAGNI)
- Auto-PiP on tab switch (`enterpictureinpicture` MediaSession trigger).
- Pin/unpin always-on-top toggle button in the PiP bar.
- Tab-bar PiP badge indicator.
- Multi-Document-PiP support (W3C Document PiP allows at most one active Document PiP window at a time).

---

## 2. Architecture & Component Boundaries

Rather than duplicating popup lifecycle logic across `src/runtime/event_loop.rs`, Document PiP extends Ventus's existing `PopupWindow` infrastructure with a `PopupKind` enum. This reuses incognito screenshot protection, incognito teardown, theme switching, certificate clearing, download parking, resize handling, and shutdown cleanup automatically.

| File | Responsibility |
| --- | --- |
| `src/runtime/native_events.rs` | `PopupKind`, `PendingPipHint` registry, `NewWindowAction` routing, `pip_window_rect` geometry, `PopupWindow` spawning & `NewWindowRequested` handler (`attach_new_window_handler` takes `opener_tab_id`). |
| `src/ui/popup.rs` | Unified popup/PiP header bar HTML/CSS/JS supporting `standard` (40px) and `pip` (32px) modes, dark/light theming, origin display, drag, **Back to tab**, and **Close**. |
| `src/runtime/layout.rs` | `install_resize_border_subclass` updated with an opaque flag so PiP/popup windows paint solid theme backgrounds in `WM_ERASEBKGND` without consulting the main window's `GLASS_ACTIVE` flag; monitor work-area helper (`monitor_work_area_for_window`). |
| `src/runtime/scripts.rs` | `wrapNative` hook for `documentPictureInPicture.requestWindow` (sends `pip_request` IPC with per-tab `pip_key`, plus spec-compliant `window.open` bridge fallback if WebView2 runtime bypasses `NewWindowRequested`); `__neuraPostContextMenu` `<video>` detection (including overlay piercing) and `window.__ventusPipTarget` capture; remove `VIDEO`/`AUDIO` from `imageSrc`. |
| `src/runtime/webviews.rs` | Generate per-tab `pip_key` and validate `pip_request` IPC (extracting origin via `ipc_source(&req)`); extend `PendingContextMenu` and `NativeContextCmd` with `"pictureInPicture"` (`pip_cmd_id`, `video_in_pip`); add `toggle_video_pip()` helper using `run_in_core(..., true, ...)` and native command fallback. |
| `src/ui/events.rs` | Add `ChromeCommand::ToggleVideoPip { tab_id }`, `AppEvent::PopupReturnToTab { id }`, and `has_video` / `video_in_pip` fields on `AppEvent::ContentContextMenu`. |
| `src/app.rs` | Add `TabAction::ToggleVideoPip { tab_id }`, route `ChromeCommand::ToggleVideoPip`, and forward `hasVideo`/`videoInPip` into `window.__neura.showContextMenu(...)`. |
| `src/runtime/event_loop.rs` | Enforce single active Document PiP on spawn, handle `PopupReturnToTab`, close PiP when its `opener_tab_id` closes, sync `popup.bar` theme alongside `popup.content`, enrich/dispatch `ToggleVideoPip`. |
| `src/ui/chrome.html` | Render **Picture-in-Picture** / **Exit Picture-in-Picture** in `showBrowserContextMenu`, keep native deferral alive in `ctxAction` for `toggle_pip`, and send `ToggleVideoPip`. |

---

## 3. Document Picture-in-Picture Design

### 3.1 Interception & Hint Protocol
1. Each content WebView gets a random per-tab `pip_key` (UUID v4, passed into `content_initialization_script` identically to `pwd_key`).
2. In `scripts.rs`, if `window.documentPictureInPicture` exists, `wrapNative` wraps `requestWindow(options)`:
   - Extracts sanitized numeric `width` and `height` (if finite positive numbers) and boolean `disallowReturnToOpener`.
   - Posts `{ cmd: "pip_request", key: pipKey, width, height, disallow_return_to_opener }` via `window.ipc.postMessage`.
   - Calls the native `documentPictureInPicture.requestWindow(options)`.
3. In `webviews.rs`, the IPC handler validates `key == pip_key_ipc`, computes the verified `(host, secure)` from `ipc_source(&req)` (never trusting JS-supplied origin strings), and stores a `PendingPipHint` keyed by `tab_id` with a **2-second TTL**.
4. In `native_events.rs`, `attach_new_window_handler` classifies each `NewWindowRequested` via a pure helper `classify_new_window(url, features, is_auth, incognito)`:
   - Blank popup URLs (`""` or `"about:blank"`), sized popups, `!show_toolbar`, auth URLs, or non-tab incognito requests all defer and enqueue `PendingPopup` (with `opener_tab_id` and `is_blank`).
   - Non-blank `http://`, `https://`, `blob:`, `data:`, `filesystem:` unsized requests route to `NewWindowAction::Tab`.
   - When `Event::UserEvent(AppEvent::CreatePopupWindow)` drains `PENDING_POPUPS` on the UI thread, if `pending.is_blank` is true, it checks and consumes any matching unexpired `PendingPipHint` for `pending.opener_tab_id` (plus, on the fallback `window.open` path, `ICoreWebView2NewWindowRequestedEventArgs2::Name()` carries an exact `pip_key` tag synchronously with zero cross-channel race). Matching requests spawn `PopupKind::Pip`; unmatched blank popups spawn `PopupKind::Standard`, ensuring WebView2's raw `about:blank` OS window never leaks.
5. **WebView2 Runtime Fallback Verification:** At the start of implementation, we empirically verify against the installed WebView2 runtime whether native `documentPictureInPicture.requestWindow()` fires `NewWindowRequested` and accepts `SetNewWindow`.
   - **If yes (preferred):** `wrapNative` sends `pip_request` and forwards to native `documentPictureInPicture.requestWindow(options)` (using a short `setTimeout(0)` only if needed for IPC ordering, well within Chromium's 5s transient user-activation window); Chromium provides native `@media (display-mode: picture-in-picture)`, `documentPictureInPicture.window`, `enter` event, and opener-close lifecycle.
   - **If no (runtime bypasses `NewWindowRequested` or rejects `SetNewWindow`):** The `scripts.rs` wrapper intercepts `requestWindow(options)` directly, enforces `navigator.userActivation.isActive` (throwing `NotAllowedError` `DOMException` otherwise), closes any existing PiP window, posts `pip_request`, opens the PiP via `window.open('about:blank', '__ventus_pip:' + pipKey, 'popup=yes,width=...,height=...')` (guaranteed to hit `NewWindowRequested` + `SetNewWindow` with synchronous `Name()` matching), mirrors `documentPictureInPicture.window`, dispatches `enter`, and clears `.window` on `pagehide`/`unload`. Both paths feed the exact same Rust `PopupKind::Pip` host.

### 3.2 PiP Window Geometry, Placement & Chrome
- **Constants:**
  - `PIP_BAR_HEIGHT = 32` logical px (vs `40` for `Standard`).
  - `PIP_DEFAULT_W = 420`, `PIP_DEFAULT_CONTENT_H = 320` logical px.
  - `PIP_MIN_W = 260`, `PIP_MIN_CONTENT_H = 180` logical px (total minimum inner size `260 × 212` including the 32px bar).
  - `PIP_MAX_WORK_RATIO = 0.80` (at most 80% of monitor work-area width and height).
  - `PIP_EDGE_MARGIN = 20` logical px from right and bottom of monitor work area (`MONITORINFO.rcWork`).
- **Pure calculation (`pip_window_rect`):**
  - Takes requested `(req_w, req_h)`, `bar_h`, `scale`, and physical `work_area (left, top, right, bottom)`.
  - Computes logical work-area size, clamps content width into `[PIP_MIN_W, 80% work_w]` and content height into `[PIP_MIN_CONTENT_H, 80% work_h - bar_h]`, adds `bar_h` to total height, converts to physical pixels, and places at `(work.right - phys_w - margin_px, work.bottom - phys_h - margin_px)` clamped so `x >= work.left` and `y >= work.top`.
- **Window flags & Win32 styling:**
  - `WindowBuilder::new().with_title("Ventus").with_inner_size(LogicalSize::new(w, total_h)).with_min_inner_size(LogicalSize::new(PIP_MIN_W, PIP_MIN_CONTENT_H + PIP_BAR_HEIGHT)).with_max_inner_size(...).with_decorations(false).with_resizable(true).with_always_on_top(true).with_visible(false).with_undecorated_shadow(false)`.
  - Calls `set_window_corners(&window, true)`, `set_window_shadow(&window, true)`, `set_window_theme(&window, theme)`, and `install_resize_border_subclass(&window, Arc::new(AtomicBool::new(false)), false)` (opaque background mode).
- **Bar UI (`src/ui/popup.rs`):**
  - Supports both dark (`:root`) and light (`[data-theme="light"]`) CSS tokens matching Ventus.
  - In `pip` mode: 32px height, hides `"Opened by a site"` subtitle, displays lock/warning icon + verified opener host (e.g., `meet.google.com`) on the left, **Back to tab** button (hidden when `disallow_return_to_opener` is true) and **Close (`×`)** button on the right.
  - Clicking **Back to tab** posts `{ cmd: "popup_return_to_tab" }` → `AppEvent::PopupReturnToTab { id }`.
  - Bar theme & mode are initialized right after the bar loads (via URL/init script or `window.__popup.configure(...)` on init) and updated whenever Ventus switches themes.
  - `PopupUrlChanged` does **not** overwrite a PiP window's verified opener origin with `about:blank` or an empty host.

### 3.3 PiP Lifecycle
- **Single Document PiP:** Before inserting a new `PopupKind::Pip` into `popups`, close any existing entry in `popups` whose `kind` is `PopupKind::Pip`.
- **Back to tab (`AppEvent::PopupReturnToTab { id }`):**
  1. Look up `opener_tab_id` from `popups.get(&id)` and close popup `id` via `close_popup(&mut popups, id)`.
  2. Call `bring_window_to_foreground(&window)`.
  3. If `opener_tab_id` still exists in `state.tab_manager`: switch workspace if needed (`SwitchWorkspace`) and activate the tab (`SwitchTab`), matching the existing `NotificationClicked` flow in `event_loop.rs`.
- **Opener tab closed:** Whenever a tab is closed (either via `CloseTab` or `WindowCloseRequested`), close any `PopupKind::Pip` whose `opener_tab_id` matches the closed tab ID.
- **Page-initiated close:** `WindowCloseRequested` on the PiP WebView already dispatches `AppEvent::PopupClose { id }` (e.g., clicking *"Bring the call back here"* in Google Meet).

---

## 4. Video Picture-in-Picture (Context Menu) Design

### 4.1 Video Detection
1. **Main frame (`__neuraPostContextMenu` in `src/runtime/scripts.rs`):**
   - Stop assigning `el.src` to `imageSrc` for `VIDEO` and `AUDIO` elements.
   - Resolve `videoEl`: check `el?.closest?.('video')`; if not found, iterate `document.elementsFromPoint(e.clientX, e.clientY)` to find the first `<video>` beneath transparent/player control overlays (YouTube `.html5-video-player`, Twitch, Vimeo, etc.).
   - Check eligibility: `document.pictureInPictureEnabled && !videoEl.disablePictureInPicture && (videoEl.readyState >= 1 || videoEl.videoWidth > 0)`.
   - Store `window.__ventusPipTarget = eligible ? videoEl : null`.
   - Include `has_video: eligible` and `video_in_pip: eligible && document.pictureInPictureElement === videoEl` in the `context_menu` IPC message.
2. **Subframe / Cross-origin iframe (`attach_context_menu_handler` in `src/runtime/webviews.rs`):**
   - Extend the `args.MenuItems()` scan to allowlist `"pictureInPicture"` → `pip_cmd_id: Option<i32>` and read `item.IsChecked()` → `video_in_pip: bool`.
   - Hold `PendingContextMenu` deferral when `save_image_cmd_id`, `copy_image_cmd_id`, or `pip_cmd_id` is present.
   - For `!is_main_frame`, pass `has_video: pip_cmd_id.is_some()` and `video_in_pip` in `AppEvent::ContentContextMenu`.
   - For main frame, `enrich_context_menu_video(tab_id, &mut has_video, &mut video_in_pip)` fills in `has_video`/`video_in_pip` from `PendingContextMenu` if the DOM scan missed a video inside a closed shadow root.

### 4.2 Menu UI & Command Dispatch
1. **`src/ui/chrome.html`:**
   - In `showBrowserContextMenu(data)`: when `data.hasVideo`, insert a menu item before navigation items:
     - Label: `data.videoInPip ? 'Exit Picture-in-Picture' : 'Picture-in-Picture'`
     - Action: `'toggle_pip'`
   - In `ctxAction(action)`: include `action === 'toggle_pip'` in `keepNative` so the `PendingContextMenu` deferral is preserved until Rust handles the command; send `ChromeCommand::ToggleVideoPip { tab_id: d.tabId }`.
2. **`src/app.rs` & `src/runtime/event_loop.rs`:**
   - `ChromeCommand::ToggleVideoPip { tab_id }` returns `TabAction::ToggleVideoPip { tab_id }`.
   - In `event_loop.rs`:
     - If `context_menu_subframe_tab.as_deref() == Some(tab_id.as_str())`: invoke `try_native_context_menu_cmd(&tab_id, NativeContextCmd::PictureInPicture)`.
     - Otherwise (main frame): invoke `toggle_video_pip(view, &tab_id)` which runs a small JS toggle via `run_in_core(&core, ..., /*user_gesture=*/true, ...)`:
       - If `document.pictureInPictureElement === window.__ventusPipTarget` (or target is active), call `document.exitPictureInPicture()`.
       - Else if `window.__ventusPipTarget?.isConnected`, call `window.__ventusPipTarget.requestPictureInPicture()`.
       - If `window.__ventusPipTarget` is missing/disconnected, fall back to `try_native_context_menu_cmd(&tab_id, NativeContextCmd::PictureInPicture)`.
       - Always clears any unused `PendingContextMenu` deferral cleanly so WebView2 never stalls.

---

## 5. Security & Error Handling

- **IPC boundary hardening:** `pip_request` requires the per-tab random `pip_key` (never exposed on `window`, captured in init-script closure) and ignores any page-claimed origin, reading origin strictly from `ipc_source(&req)`. Hints expire after 2 seconds and only apply to `about:blank` or empty-URI `NewWindowRequested` events on the same `tab_id`.
- **Clickjacking / screen-covering prevention:** PiP window size is strictly clamped between `260×180` and `80%` of the monitor work area, and always shows the verified site origin and Close button in a non-spoofable separate chrome WebView bar.
- **Incognito isolation:** Incognito Document PiP sets `incognito: true` on `PopupWindow`, applies `set_screenshot_protection`, marks `popup:{id}` private in `log_buffer`, and closes when the last incognito tab closes.
- **Graceful failure:** `DeferralGuard` guarantees COM deferrals always complete if window or WebView creation fails. Missing `opener_tab_id` on **Back to tab** safely closes the PiP window and focuses Ventus without panicking.

---

## 6. Testing & Verification Plan

### Automated Unit Tests (`cargo test`)
1. `pip_window_rect` geometry tests: requested size honored, min clamping (`260×180`), max clamping (`80%` work area), bottom-right placement inside `rcWork` with taskbar offset, HiDPI scaling, small-monitor non-negative clamping.
2. `PendingPipHint` tracker tests: matches exact `tab_id` + `about:blank`/empty URL within TTL, rejects other `tab_id`, rejects non-blank URLs, expires after TTL, single-use consumption.
3. `classify_new_window` routing tests: plain `about:blank` / empty URL → `Popup` (and upgrades to `Pip` when matched with `PendingPipHint` or synchronous PiP window name), OAuth/sized → `Popup`, `https://` unsized → `Tab`.
4. `ChromeCommand::ToggleVideoPip` serde deserialization test and `popup_chrome_html` light/dark/PiP presence checks.

### Build & Lint Gates
- `cargo fmt --check` / `cargo fmt`
- `cargo check`
- `cargo test`
- `cargo build`
- Node inline script syntax check on `src/ui/chrome.html`

### Manual Smoke Verification (Windows Live WebView2)
1. **Document PiP (Google Meet + local test page):** Verify Ventus 32px PiP bar displays verified host (`meet.google.com`, never `about:blank`), window stays always-on-top over other desktop apps, spawns at bottom-right above taskbar, resizes smoothly from all edges/corners with rounded corners & shadow, **Back to tab** focuses Ventus and switches to the Meet tab, closing the Meet tab closes PiP, opening a second Document PiP replaces the first, and `disallowReturnToOpener: true` hides **Back to tab**.
2. **Video PiP:** Plain HTML5 `<video>` right-click shows **Picture-in-Picture** (and no image actions), enters native video PiP, second right-click shows **Exit Picture-in-Picture**; YouTube double right-click shows **Picture-in-Picture**; embedded cross-origin YouTube `<iframe>` right-click shows **Picture-in-Picture** and pops out cleanly.
