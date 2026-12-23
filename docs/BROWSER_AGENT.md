# Ventus browser agent

The same loop handles reading, research, navigation and approved interactions. The model chooses tools from the request and page context. The Browse button explicitly requires a browser observation on the next turn. Without Browse, an ordinary answer can be returned immediately. A model that silently ignores tools may therefore need Browse.

## How a turn works

1. The sidebar consumes a complete provider response. Introductory text and function calls can arrive together. Signed continuation blocks stay in the current task and are excluded from saved history. Providers rejecting native tools can use the one-action JSON protocol. Both paths use the same executor.
2. The navigation resolver distinguishes queries from direct visits. A query result alone triggers a source check before completion. There is no fixed number of sources. If the agent sees only search results, the answer is labeled accordingly.
3. The isolated page reader reports headings, rendered text, links and frame count. Read long pages with `get_page_text` using `offset` and `next_offset`, or `find` for literal text. Navigate by task-local link reference or URL. A link reference records a destination, never an approval.
4. Scan visible controls before acting. References survive a fresh scan only for the same element with matching details. The page checks the selected control and form again at commit. Text entry and single-select changes are read back. Clicks report the resulting page and observed changes. `find_elements` jumps to a control by its words, `fill_form` fills several fields with one approval, `press_key` sends a real key and `wait_for` waits for text. Changes alone cannot prove that a specific goal succeeded. An uncertain click should never be retried.
5. Planning and evidence checks have independent retry limits. Four consecutive identical observations from the same operation stop the loop. Long tasks require the user's decision to continue.

## Verification on Windows

Run the following in order with WebView2, Node, Python 3.10+ and Python Playwright installed. The integration script needs port 11434 free for a local Ollama fixture. The workspace wrapper stops the debug executable when linking.

```powershell
cargo test
node --test scripts/test-*.cjs
cargo build
python scripts/test-agent-webview.py
```

The integration script starts a temporary profile with a local search engine. It tests native calls, rejected tools, ignored tools with Browse enabled, failed navigation, repeated searches, a long document, a form with duplicate button labels and delayed feedback, and a conversation without browsing. Only fixture actions are approved. No provider credentials are required.

For live checks, use a fresh conversation per provider. Compare the final answer against the observed page, including conflicting facts, adjacent content and the user's actual constraints. Check that declining an approval stops the task. Login, verification walls, embedded frames, canvas content and unusual controls can require manual help. The automated tests exercise protocols and execution, not real model planning quality.

## Diagnosing a failed run

The default log is at `%APPDATA%\neura\NeuraBrowser\data\ventus.log`. The previous 5 MiB file is kept as `ventus.log.1`. Debug profiles use their own data directory. To follow only agent events in PowerShell:

```powershell
$log = Join-Path $env:APPDATA 'neura\NeuraBrowser\data\ventus.log'
Get-Content -LiteralPath $log -Tail 300 -Wait | Select-String -SimpleMatch 'ventus::ai::agent'
```

Filter by the same run number from start to finish. The ID combines the process ID and request generation. Each round records provider latency, native or text mode, available token counts and call count. Each tool has a sequence number. Its duration includes approval time. To separate waiting for a user from a slow page, compare approval, browser operation and page observation events.

A completed answer means the reply was dispatched to the UI. Check the evidence field and individual tool results for unresolved actions or a search-only answer. An interrupted run can be superseded by a new message or stopped. A crash or forced exit can leave a run without a terminal event. The log queue is asynchronous and can drop entries under load.

The agent diagnostics include provider and configured model names, timings, counts, outcomes and status codes. They omit request contents, tool arguments, URLs, page text and raw provider errors. Other browser subsystems also write to the same file. Review and filter it before sharing.

## Design references

- [BrowserOS snapshot references](https://github.com/browseros-ai/BrowserOS/blob/43eee9472174ca070cab1213468455133779554a/packages/browseros-agent/crates/browseros-core/src/snapshot/refs.rs)
- [BrowserOS action readback](https://github.com/browseros-ai/BrowserOS/blob/43eee9472174ca070cab1213468455133779554a/packages/browseros-agent/crates/browseros-mcp/src/tools/act.rs)
- [Playwright actionability checks](https://playwright.dev/docs/actionability)

Ventus uses its own isolated-world DOM reader and WebView2 event loop. It does not implement BrowserOS's full accessibility tree, cross-frame snapshots or native input dispatch.
