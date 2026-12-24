# Let AI apps control Ventus

AI apps on your PC, such as Claude Code or Codex, can use the Ventus window you have open. You can also do it yourself from a terminal with `ventus-cli`. It is off by default and works on Windows only.

## Turn it on

1. Open **Settings → AI Apps** and switch on **Let AI apps use Ventus**.
2. Click **Connect** next to your app. This adds Ventus to that app's own settings, plus a skill that teaches it to use this browser well. Nothing else in those settings changes, and **Disconnect** takes both out again.
3. Quit the app completely (closing the window leaves some apps, like Claude, running next to the clock), open it again, and ask for something: "Use Ventus to compare prices for a USB microphone".

The first time an app uses Ventus, the AI sidebar opens and asks you once. After **Allow** it works on its own. **Stop** ends it at any moment, and the next app that wants to continue has to ask, even if you chose **Never** below.

**Connect** knows Claude Code, Claude Desktop, Codex, Cursor, VS Code, Antigravity, Windsurf (now Devin Desktop), Zed and GitHub Copilot CLI. For any other app that supports MCP over stdio, copy the settings from **More → Use another app or a terminal** on the same page.

If the AI app itself keeps asking, choose its own "always allow" option. In Claude Code you can add `mcp__ventus` under `/permissions`.

## Settings

| Setting | What it does |
|---|---|
| When should Ventus ask you? | **Once per app** (the default), **Never**, or **Every step**. With **Never**, a connected app starts right away, so use it only with apps you trust. |
| End access after a break | An app that has been quiet this long has to ask again. 10 minutes at first. |
| Show the AI's pointer | Shows where the app clicks and types. |
| History, bookmarks and downloads | Off means apps cannot search them. |
| Upload files from this PC | Off means apps cannot attach your files. |
| Sites AI apps can't use | Apps cannot open, read or click there, and only learn that a tab is on that site. Covers subdomains. |

The copied settings and each connected app hold a private key. Don't share it. **Reset the private key** locks out every app until you connect it again.

## What an app can do

While it works you see its own pointer, with the app's name, move over the page.

| Kind | Tools |
|---|---|
| Read | page text, controls, screenshots with zoom, the page's HTML, console messages, network requests |
| Act | click, type, fill in forms, choose options, press keys, scroll, drag, hover, right click, upload a file, answer message boxes |
| Move around | visit, search, back, forward, reload, tabs, workspaces |
| Your data | search history and bookmarks, add a bookmark, list downloads |
| Work smarter | name a control by its words, run several steps in one call, wait for text, ask you for help |

After an action an app gets only what changed on the page, which keeps it fast.

**Allow** covers all of this with your signed-in accounts, including sending forms, messages and orders. A website can contain text that tries to trick an AI, so use it with apps and sites you trust.

Never available, even with **Allow**: Incognito, saved passwords, cookies, API keys, running scripts, fields a site marks as password or card, copy and paste keys, and files in hidden or app data folders. Signing in and human checks stay your job. The app can ask you to do them and then continue.

What it reads from a page is the page's own content. Ventus hides secrets it recognizes in HTML and addresses, but it cannot know every secret a site prints on screen or in its console, and it cannot look inside embedded frames from other sites, such as some payment forms.

- An app works in the tab you have open. If you move to another tab or workspace, or its tab closes, it stops there and has to switch tabs before it can go on.
- Declining any prompt ends the permission. The next use asks again.
- The permission also ends when the app quits, after the quiet time you set, and when you enter or leave Incognito, chat with the built-in assistant, clear that chat or open an older one.
- Each window of an AI app asks for itself, once. Several can have permission at the same time, and they take turns. While one waits for your answer, the others are told to try again.
- Terminal commands share one permission, also when an AI app runs them, so you are not asked for every command.
- Ventus cannot show a prompt in full screen, so the app is told to wait.
- Restarting Ventus disconnects AI apps. Reconnect them, or restart the app.
- With several Ventus windows open, apps use the first one. Its settings are the only place to change this.
- While the built-in assistant is busy, other apps are told to wait.

## Commands

`ventus-cli apps`, `connect` and `disconnect` do the same as the page in Settings. Run `ventus-cli help` for the list, and `ventus-cli tools` for every tool an AI app has. `ventus-cli call <tool> <json>` uses any of them. Results are JSON. Exit codes: `0` done, `1` refused or failed, `2` could not reach Ventus or wrong usage.

## How it is protected

- Ventus listens on a Windows named pipe, not a web address, so websites cannot reach it. Only your Windows account can open the pipe, and never from another computer.
- Both sides prove they hold the key without sending it. The key is kept in Windows Credential Manager and is never synced or logged.
- The switch and all settings above stay on this device. Signing in to a synced account cannot change them.
- A blocked site means the address of the tab. A blocked site shown in a frame inside another page is not covered.
- Limit: AI apps store the key in their own settings. A program already running under your Windows account could read it there. It would still have to get past the first prompt, unless you chose **Never** or allowed terminal commands a moment ago, and the app name in a prompt is what the app calls itself.

## For developers

The server is `src/runtime/control.rs`, the tools that only outside apps have are in `src/runtime/outside_tools.rs`, connecting apps in `src/utils/ai_apps.rs`, the skill in `skills/ventus/SKILL.md`, the client `src/bin/ventus-cli.rs`, and the handshake `src/utils/control_link.rs`. The server speaks MCP `2026-07-28` and the older handshake versions back to `2024-11-05`. The live test uses a throwaway profile and needs Python with `playwright`, `mcp`, `pillow` and `pywin32`:

```powershell
cargo build
python scripts/test-mcp.py          # or one part: access, tools, connect, rules
```

The multi-step call, naming controls by words and sending only changes were inspired by [BrowserOS](https://github.com/browseros-ai/BrowserOS). No code was copied: it is AGPL and Ventus is MIT.
