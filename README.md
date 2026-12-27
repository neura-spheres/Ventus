# Ventus

Ventus is a focused desktop browser with AI built in. Built with Rust, Tao, Wry, and Microsoft Edge WebView2, it has a custom frameless browser chrome, local SQLite storage, workspaces, bookmarks, history, downloads, and an AI sidebar.

The project is early but usable. The goal is a clean, fast, practical browser that stays small enough for contributors to understand.

## Features

- Chromium-based browsing through Microsoft Edge WebView2
- Custom frameless desktop browser shell
- Integrated Developer Tools with element inspection, Console, Network, and Sources
- Tabs, tab search, pinned tabs, and workspace navigation
- Address bar search with built-in search shortcuts
- New tab experience with feed and quick-link shortcuts
- Bookmarks, history, and downloads stored locally
- Bookmark import from other browsers or an HTML file, and export to a file they can import
- Download panel with open and show-in-folder actions
- AI sidebar with OpenAI, OpenRouter, Anthropic, and Ollama provider support
- Local settings stored in SQLite
- API keys stored in the OS keychain
- Windows app icon and GUI release build
- Optional [control by other AI apps](docs/AI_APPS.md), such as Claude, Codex, Cursor or Antigravity, over MCP or the `ventus-cli` command. Connect them with one click in **Settings → AI Apps**. Off by default.
- Optional [Legacy Mode](docs/SECURITY_AND_TRUST.md#legacy-mode-for-ie-only-pages-on-windows) for trusted IE-only pages inside a Windows tab. Enable it in Security & Trust, then choose **More → Reload in Legacy Mode**.

## Media downloads

Hover over a video or audio player and click the round arrow to save the file through Ventus. The arrow disappears when the pointer leaves the player and button. The usual download location, save prompt and progress panel apply. Turn the button on or off in **Settings → General → Show media download button**.

- Right-click a streaming player’s arrow and choose **Choose quality…** to check available resolutions. A normal click prefers an MP4 with H.264 video and AAC audio when available. FFmpeg combines separate tracks without re-encoding. Direct downloads keep their original format, including WebM.
- Open **Downloads → Page media** to find video, audio, images and streaming playlists. Ventus checks the main document and recent browser resource entries only when you open the list. It may miss resources in embedded frames, expired entries or assets with no recognizable type.
- Turning the setting off removes the detector from open tabs, hides Page media and cancels pending quality lookups. Transfers you already started continue in Downloads.

If Internet Download Manager is installed in either standard Windows Program Files directory, right-click the arrow and choose **Send URL to Internet Download Manager**. This passes the media URL, including its query string, to the installed app using [IDM's command line](https://www.internetdownloadmanager.com/support/command_line.html). IDM manages that download separately. Ventus sends no cookies and hides this option in private workspaces.

Ventus detects HTML media elements in the main document, including players with a separate controls layer. It can save direct files and readable file-backed blobs. Direct files on a different origin must return a supported media type without redirects or sign-in.

Ventus Setup includes private Windows x64 copies of [yt-dlp](https://github.com/yt-dlp/yt-dlp) and [FFmpeg](https://ffmpeg.org/). They install and update with Ventus, without changing the system PATH. They only run when you request a public stream or check available resolutions. A standalone developer build without the `media-tools` directory can use tools on PATH.

Ventus uses the selected post's permalink when available, or the video page or manifest URL. It does not export browser cookies to the tools. A visible button does not guarantee that a host provides a public download. Private, encrypted and live streams are unsupported.

To verify on Windows, run `cargo build` then `python scripts/test-media-download.py` with Python Playwright, yt-dlp, FFmpeg, FFprobe and Rust installed. The test uses a temporary profile, loopback servers and a recording executable in place of IDM.

## Developer Tools

Press **F12** or **Ctrl+Shift+I** to toggle the bottom panel. Right-click a page element and choose **Inspect** to reveal its DOM tag, or use **Ctrl+Shift+C** to pick an element. Drag the divider to resize the panel.

The actual DevTools frontend runs in a child WebView inside Ventus and connects through native WebView2 protocol calls. Its first load needs access to Microsoft’s DevTools asset server. See [the integration notes](docs/DEVTOOLS.md) for implementation and compatibility details.

## Status

Ventus is in active development and is not meant to replace a daily driver yet. Expect missing browser features, rough edges, and platform-specific behavior while the project matures.

Current priority areas:

- Stable browsing and tab behavior
- Reliable WebView layout and click handling
- Download, history, and bookmark polish
- Safer AI sidebar workflows
- Better contributor documentation and release process

## Tech Stack

- Rust 2021
- Tao for the native window and event loop
- Wry for WebView2 integration
- Microsoft Edge WebView2 on Windows
- SQLite through `rusqlite`
- Tokio for async tasks
- Reqwest for update checks and AI provider requests
- Serde for state and settings serialization

## Requirements

- Windows 10 or Windows 11
- Rust stable
- Microsoft Edge WebView2 Runtime
- Git

Most Windows 10 and Windows 11 machines already include WebView2. If the app opens a blank window or fails to start, install the WebView2 Runtime from Microsoft.

## Getting Started

Clone the repository:

```powershell
git clone https://github.com/neura-spheres/Ventus.git
cd Ventus
```

Run the development build:

```powershell
cargo run
```

Build a release executable:

```powershell
cargo build --release
```

Run the release executable:

```powershell
.\target\release\ventus.exe
```

## Useful Commands

```powershell
cargo fmt
cargo check
cargo build
cargo build --release
```

Cargo builds stop only this checkout's target executable before linking. To stop it without building:

```powershell
.\scripts\stop-target-ventus.ps1
```

## Project Structure

```text
src/
  ai/          AI provider and prompt logic
  browser/     Tabs, navigation, downloads, search engines, and workspaces
  storage/     SQLite migrations, repositories, keychain, and settings storage
  ui/          Browser chrome, events, shortcuts, assets, and theme code
  utils/       Logging, platform paths, and URL helpers

assets/        Generated app icon assets
public/        Source logo and public static assets
AGENTS.md      Architecture notes for coding agents and maintainers
Cargo.toml     Rust package configuration
config.yaml    App version source
build.rs       Windows icon build helper
```

## Architecture Notes

Ventus uses a two-layer WebView model:

- A transparent chrome WebView renders the toolbar, sidebar, settings modal, new tab page, suggestions, download panel, and AI sidebar.
- Per-tab content WebViews render normal web pages.

On Windows, the chrome WebView is clipped with Win32 regions so browser UI can sit above content while normal pages remain clickable. This is the most sensitive part of the app. Before changing layout, sidebar, overlay, settings, or web-content interaction behavior, read `AGENTS.md`.

## AI Providers

The AI sidebar supports:

- OpenAI
- OpenRouter
- Anthropic
- Ollama

API keys are entered in the app settings and stored in the OS keychain. Do not commit API keys, `.env` files, or local secrets.

## Data Storage

Local app data is stored through the platform data directory returned by the `directories` crate. The main database file is `neura.db`.

Stored locally:

- Settings
- Bookmarks
- History
- Downloads
- Search engines

Stored in the OS keychain:

- AI provider API keys

## Contributing

Contributions are welcome. Start with:

- `CONTRIBUTING.md` for setup, workflow, and pull request expectations
- `COLLABORATORS.md` for maintainer and collaborator expectations
- `CODE_OF_CONDUCT.md` for community behavior
- `SECURITY.md` for vulnerability reports
- `AGENTS.md` for architecture context

Please keep changes focused. Browser shell bugs often cross Rust, JavaScript, CSS, WebView2, and Win32 behavior, so describe what you tested in every pull request.

## License

Ventus is released under the MIT License. See `LICENSE.md`.
