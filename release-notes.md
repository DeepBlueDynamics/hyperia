# Hyperia v1.0.0 — The Agentic Terminal: Native TUI Ghost, Evolving Toolbox & 3D Overwatch 🚀

Hyperia 1.0.0 brings the entire agentic terminal architecture together in one cohesive release: a native, zero-PTY ANSI TUI engine for the Picker and built-in Ghost agent, durable multi-workspace sessions, a local Lume-indexed web archive, a directory-scoped evolving toolbox with offline Ollaya routing, host-brokered Ferricula / Steve integration with full telemetry, Hertz-on-Pi radio security, loqui-g2p neural voice synthesis, and a unified 3D Overwatch deck.

## Native TUI Picker & Built-in Ghost Agent

- **Shared ANSI TUI Engine in xterm.js & CLI (`hyperia tui`):** Replaced legacy HTML picker, `/shell`, and `/agent/config` pages with one shared zero-dependency ANSI TUI engine running directly in Electron and standalone terminals, complete with native xterm.js selection, DOM click hit-testing, inline profile editing, and animated loaders.
- **Zero-Dependency Markdown Renderer & Collapsible Thinking:** Assistant replies render headings, bold/italic, inline code chips, links, hanging-indent lists, blockquotes, fenced code blocks, and Unicode box tables while preserving `snake_case`. Thinking blocks collapse to 2 lines with UUID-backed click-to-expand and auto-scroll.
- **Multi-Provider & Model Control:** First-class Anthropic, OpenAI, Gemini, Grok, Ollama (local & Ollama Cloud including Nemotron 3 Cloud / Nemotron 3.5 local with XML tool-call fallback), and Nemesis8 container backends — with per-model settings UI, OS keyring credential storage, and live `/config`, `/provider`, `/hertz`, `/services`, `/toolbox`, and `!monitor` views.
- **Inline & Floating TUI Widgets + Sandboxed WebPanes:** Interactive `show_input` (masked passwords), `show_form`, `show_picker`, and `show_button` prompts; inline chat apps (`tui_block`, `tui_app`) and 8-anchor floating TUI overlays (`top-left` through `bottom-right`) with live ticking clock/date tokens; plus sandboxed `tool_mount` WebPanes (both Ghost and container MCP `app_mount` / `app_update` / `app_read`).
- **Smooth Renderer Performance:** Cached `WeakMap` Markdown/thinking/tool layouts, ASCII fast-path cell sizing, O(hits) cached `mousemove` hit-testing, paused background-tab ticks, alt-screen Ghost mirroring, and throttled `UserActivity` bridge chatter.

## Durable Sessions, Recovery & Inter-Agent Messaging

- **Phase 1 Durable Workspace Sessions (`/api/ghost/v2`):** Reload-safe JSONL event journals under `~/.hyperia/ghost/sessions/` with generation locking, idempotent turns, fast `/cd` / `change_directory` picker sync, and multi-workspace sessions that keep one continuous history across directories.
- **Harness & Container Recovery:** Grouped Local (metal), Nemesis8 (container), and one-click **Running Containers (`n8 attach`)** in the Harness picker; `cwd` support on `terminal_split`; Ghost `workspace` door (`workspace_list` / `workspace_save` / `workspace_restore`); `"agent"` identity surfaced on every pane in `terminal_status`; and Ghost pane identity + screen mirrored live to the sidecar.
- **Intrinsic Ghost Mailbox & Hardened Consent:** Per-pane mailbox isolation with live clickable `✉ N` count badge, auto-activation on incoming mail, automatic approval wake-up across all consent flows, reclaimed pane codenames & parked mail on agent reconnect, and real AgentToast consent gates on host file/Docker/exec/cross-pane actions.

## Local Web Archive, Evolving Toolbox & Service Integrations

- **Phase 2 Local Web Archive (`!save`, `!crawl`, `!find`, `!bookmarks`, `!open`, `!tag`):** Bounded web crawling (via Grub Crawler when running, with automatic WebPane/HTTP fallback and backend provenance), clean Markdown-by-default `web_fetch` & `web_pane_content` (with explicit reason + approval required for raw HTML or `web_pane_eval`), and Lume BM25 search with powermarks and date-range timewarp.
- **Phase 5 Directory-Scoped Evolving Toolbox:** Project-scoped approved Rust `fn_*` tools (via isolated `evolve-mcp` stdio worker pool with regression replay and rollback), declarative saved workspace app manifests, `!ollaya` zero-arg offline router (`http://127.0.0.1:11435`), and zero-secret `.mcp.json` Project MCP Server export for Nemesis8 containers.
- **Host-Brokered Ferricula / Steve & Telemetry:** Live-reloaded `/services` configuration (`off` / `talk_only` / `read_only` / `read_write`) with OS keyring / `FERRICULA_OPERATOR_TOKEN_FILE` auth, Ferricula 3.0 routes (`/chat`, `/memory/recall`, `/life?journal=10`, `/control/wake`), durable `steve-events.jsonl` telemetry journal, 2-second state-delta watcher, OTLP `/otel/v1/traces` & `/otel/v1/metrics` with Lume TI disk bridge, and `steve_telemetry` experiment marks.
- **Unified 3D Overwatch Deck:** 3D Overwatch is now the sole `/dashboard` (legacy `#proto_viz` and `/guide` retired), with seasonal 3D falling snow and accumulation on rings and bars.

## Voice, Radio & Security Hardening

- **loqui-g2p Neural TTS & Kokoro-Dev Lexicon:** Upgraded voice synthesis to `loqui-g2p` 0.4.0 neural OOV fallback + 30,831-key developer phonetic lexicon with FIFO playback queueing and heteronym disambiguation.
- **Hertz-on-Pi Radio Security:** Dedicated `hertz-radio` token provisioning, atomic `expected_pane_id` delivery guards, non-loopback auth gating, and full untruncated token / `.env` copy actions in `/hertz`.
- **Platform Reliability:** `open_in_browser` MCP tool, secret redaction across logs and JSONL session stores, `nuts.services` migration to `deepbluedynamics.com`, reliable last-session restore, and Windows ASAR/signtool build hardening.

Coming from earlier? See [v0.21.11](https://github.com/DeepBlueDynamics/hyperia/releases/tag/v0.21.11) for the first 3D Overwatch release.
