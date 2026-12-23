# Developing Hyperia

Hyperia is an Electron terminal emulator paired with a Rust sidecar (`hyperia-sidecar`). This guide covers building from source, first launch, testing, and connecting an agent.

Prebuilt, signed installers for Windows and macOS are on the [Releases](https://github.com/DeepBlueDynamics/hyperia/releases) page — if you only want to *run* Hyperia, use those. The steps below build from source.

## Prerequisites

**All platforms:**
- **Node.js 22+** (the build toolchain requires `>= 22.12`)
- **Yarn** (`npm install -g yarn`)
- **Rust** stable (via [rustup](https://rustup.rs))

**Windows:** Visual Studio Build Tools with the C++ workload.
**macOS:** `xcode-select --install`.
**Linux (Debian/Ubuntu):** `sudo apt install build-essential libx11-dev libxkbfile-dev python3 pkg-config libasound2-dev` (`libasound2-dev` is needed for the default `tts` feature; pass `--no-default-features` to build without local voice synthesis).

Hyperia has **no source dependency that must be cloned alongside it** — vendored crates (`sidecar/crates/lume`, `sidecar/crates/aegis-edit`, `sidecar/crates/grub-md`) live in-tree, so `yarn install` and `cargo build` pull everything else they need.

## Build and run

```bash
git clone https://github.com/DeepBlueDynamics/hyperia.git
cd hyperia

# JS/TS dependencies
yarn install

# Rust sidecar (use --release for local installers; add --no-default-features if building without ALSA/TTS)
cd sidecar && cargo build && cd ..

# Run in development (webpack + tsc watchers + the Electron app, with reload)
yarn start
```

`yarn start` launches Hyperia and reloads on change. The Electron app spawns the sidecar automatically as a child process on port `9800` — you do not start it yourself.

For production/release builds (installers, code signing, nightly), see [building.md](building.md).

## Running tests

```bash
# Shared TUI engine & Ghost controller suite (zero external deps)
node --test cli/tui/*.test.mjs

# TypeScript + Webpack production bundle verification
npx tsc --build && npx webpack --mode production

# Rust sidecar unit & integration tests (add --no-default-features on Linux without ALSA)
cargo test --manifest-path sidecar/Cargo.toml

# Release version sync check across package.json, app/package.json, and sidecar/Cargo.toml
node ./bin/verify-version.js
```

## First launch

On first run Hyperia opens the native ANSI TUI Picker directly in xterm.js (no separate HTML onboarding page). Press **Tab** or type in the bottom bar to chat with **Ghost**, or type `/config` to configure everything in-place:

- **Ghost Provider & Model (`/provider`)** — choose Anthropic, OpenAI, Gemini, Grok, Ollama (local or Ollama Cloud, including Nemotron 3/3.5), or Nemesis8 containers. API keys are stored in your OS credential store (keyring) instead of plaintext JSON.
- **Services (`/services`)** — inspect and configure local services (Nemesis8, Ollama, Ollaya on `:11435`, Grub Crawler, and optional host-brokered Ferricula / Steve in `off` / `talk_only` / `read_only` / `read_write` modes).
- **Hertz / Radio (`/hertz`)** — mint/rotate Pi radio tokens and copy `.env` snippets.
- **Toolbox (`/toolbox`)** — browse directory-scoped `fn_*` compute tools, saved workspace apps, `!ollaya` offline routing, and Project MCP export.

See [configuration.md](configuration.md) for the full config shape and [ghost-agent.md](ghost-agent.md) for the built-in agent.

## Debugging the UI

Agents can check renderer and layout fixes in a real window without asking the human to click around: launch a dev copy with `--remote-debugging-port`, then measure and screenshot it with `scripts/cdp.js`. See [ui-debugging.md](ui-debugging.md).

## Connect an agent (MCP over HTTP)

While Hyperia is running, the sidecar exposes its MCP server over **streamable HTTP** at `${HYPERIA_MCP_URL:-http://localhost:9800/mcp}` (105 tools, organized behind progressive-disclosure doors — see [doors.md](doors.md)).

Read operations work anonymously, while write/mutation operations require `HYPERIA_AGENT_TOKEN` (automatically injected inside Hyperia terminal panes). For client setup (Claude Code, OpenAI Codex, Grok, Google Antigravity), run `hyperia mcp` or see the [README](../README.md#connect-an-agent-mcp-over-http). The full catalog of tools is documented in [mcp-tools.md](mcp-tools.md).

## Where things live

| Path | What |
|------|------|
| `~/.hyperia/hyperia.json` | Configuration (providers, profiles, services — secrets in OS keyring) |
| `~/.hyperia/ghost/sessions/` | Durable multi-workspace Ghost sessions & append-only JSONL event journals |
| `~/.hyperia/web-index/` | Local web archive, bookmarks, and Lume BM25 search index |
| `~/.hyperia/toolbox/` | Directory-scoped evolving toolbox (`fn_*` tools & saved app manifests) |
| `~/.hyperia/lume/` | Local search index (shell logs, notes, and Lume TI disk metrics) |
| `~/.hyperia/telemetry/` | OTLP telemetry & Steve event journal (`steve-events.jsonl`) |
| `~/.hyperia/stickys/` | Sticky-note storage |
| `cli/tui/` | Shared zero-dependency ANSI TUI engine (`screen.mjs`, `controller.mjs`, `markdown.mjs`) |
| `app/` | Electron main process & sidecar WebSocket bridge |
| `lib/` | Renderer (React + xterm.js + `PickerTuiHost`) |
| `sidecar/` | Rust sidecar (HTTP / WebSocket / MCP / Ghost / 3D Overwatch / TTS) |
