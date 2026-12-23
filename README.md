![Hyperia](assets/hyperia.png)

Hyperia is an agent-native terminal emulator. Forked from [Hyper](https://github.com/vercel/hyper) and extended with a Rust sidecar (`hyperia-sidecar`), it turns the terminal into a first-class platform for AI orchestration. Agents connect over the Model Context Protocol (MCP) and operate terminal sessions as peers — opening tabs, splitting panes, running commands, reading screens, mounting live apps, and coordinating over durable mail — while the human stays in control at all times.

An open source project from [DeepBlue Dynamics](https://github.com/deepbluedynamics/), which builds open source agentic tooling for the marine electronics market. DeepBlue's promise: agents and people can ask questions of a boat's instruments, logs and documents, on board and without a connection.

---

## Highlights (v1.0.0)

- **Agent-native MCP server** — 105 tools exposed over streamable HTTP (`/mcp`) with progressive-disclosure tool doors, per-pane identity bindings, and explicit consent toasts
- **Built-in Ghost agent & native ANSI TUI** — zero-PTY shared TUI engine in xterm.js and standalone `hyperia tui`, supporting Anthropic, OpenAI, Gemini, Grok, Ollama (local & Cloud, including Nemotron 3/3.5), and Nemesis8 containers with OS keyring credentials
- **Zero-dependency Markdown & collapsible thinking** — renders headings, tables, code blocks, lists, and inline code chips natively in the terminal with cached layout and instant hit-testing
- **Durable multi-workspace sessions & recovery** — reload-safe JSONL session journals (`~/.hyperia/ghost/sessions/`), fast `/cd` directory switching, intrinsic `✉` Ghost mailbox, and one-click `Running Containers (n8 attach)` Harness recovery
- **Directory-scoped Evolving Toolbox (`/toolbox`)** — project-scoped Rust `fn_*` tools via isolated `evolve-mcp` workers, saved workspace app manifests, `!ollaya` offline zero-arg routing, and zero-secret `.mcp.json` export for containers
- **Inline, floating & WebPane apps** — interactive `show_input`/`show_form`/`show_picker`/`show_button` prompts, inline & 8-anchor floating TUI widgets, plus sandboxed `tool_mount` / MCP `app_mount` WebPanes
- **Local Web Archive & Markdown-first web** — `!save`, `!crawl`, `!find`, `!bookmarks` backed by in-tree Lume BM25 search, Grub Crawler integration with provenance, and Markdown-by-default web reading
- **Unified 3D Overwatch (`/dashboard`)** — live 3D view of panes, file trees, container/host network traffic, live terminal previews, radio audio waves, and OTLP telemetry
- **Neural Voice & Hertz-on-Pi Radio** — local Kokoro-82M + `loqui-g2p` TTS with a 30,831-key developer phonetic lexicon and one-time radio call signs
- **Human-in-control by design** — approval prompts, eyes-off widget defaults, host-brokered Ferricula / Steve modes (`off` / `talk_only` / `read_only` / `read_write`), and secret redaction across logs and stores

### Screenshots

#### Built-in Ghost Agent (Native ANSI TUI, Markdown, Collapsible Thinking & Multi-Agent Orchestration)

![Hyperia Ghost Agent & Multi-Pane Orchestration](assets/ghost-chat.png)

#### Native Provider Picker & Multi-Pane Workspace

![Hyperia Multi-Pane Workspace & Ghost Provider Picker](assets/two.png)

---

## Connect an agent (MCP over HTTP)

While Hyperia is running, the sidecar exposes its MCP server over **streamable HTTP**:

- **Default Endpoint**: `${HYPERIA_MCP_URL:-http://localhost:9800/mcp}` (`http://host.docker.internal:9800/mcp` for Docker, `http://host.containers.internal:9800/mcp` for Podman).
- **Authentication Scope**: Read operations (`status`, `screen`, etc.) work **anonymously**. Write/mutation operations require authorization via `HYPERIA_AGENT_TOKEN` (automatically injected inside Hyperia panes).
- **Token Management**: Run `hyperia login [name]` (or `hyperia doctor` / `hyperia mcp`) to check, mint, or set `HYPERIA_AGENT_TOKEN` for agents running outside Hyperia.

### Claude Code

```bash
claude mcp add --transport http hyperia "${HYPERIA_MCP_URL:-http://localhost:9800/mcp}" --header "Authorization: Bearer ${HYPERIA_AGENT_TOKEN}"
```

### OpenAI Codex

```bash
codex mcp add hyperia --url "${HYPERIA_MCP_URL:-http://localhost:9800/mcp}" --bearer-token-env-var HYPERIA_AGENT_TOKEN
```

### Grok

```bash
grok mcp add --transport http hyperia "${HYPERIA_MCP_URL:-http://localhost:9800/mcp}" --header "Authorization: Bearer ${HYPERIA_AGENT_TOKEN}"
```

### Google Antigravity

```bash
agy mcp add --header "Authorization: Bearer ${HYPERIA_AGENT_TOKEN}" hyperia "${HYPERIA_MCP_URL:-http://localhost:9800/mcp}"
```

### Other clients

Any client supporting MCP streamable-HTTP can connect to `${HYPERIA_MCP_URL:-http://localhost:9800/mcp}` with an `Authorization: Bearer ${HYPERIA_AGENT_TOKEN}` header for write access. See [docs/mcp-tools.md](docs/mcp-tools.md) for the full tool catalog.

---

## Quick start

### Install prebuilt binaries

**macOS / Linux:**
```bash
curl -fsSL https://deepbluedynamics.com/hyperia/install.sh | sh
```

**Windows (PowerShell):**
```powershell
powershell -c "irm https://deepbluedynamics.com/hyperia/install.ps1 | iex"
```

*Prebuilt, signed release installers and nightly builds are also available on the [Releases](https://github.com/DeepBlueDynamics/hyperia/releases) page.*

### Build from source

```bash
git clone https://github.com/DeepBlueDynamics/hyperia.git
cd hyperia
yarn install

# Rust sidecar (vendored crates included; pass --no-default-features if building without ALSA/TTS)
cd sidecar && cargo build --release && cd ..

yarn start
```

See [docs/developing.md](docs/developing.md) for prerequisites and [docs/building.md](docs/building.md) for release packaging and signing.

---

## Customization

Hyperia can be configured directly inside any Ghost pane via `/config` (Provider & Model, Hertz / Radio, Nemesis8 `--danger`, and collapsible Services for Nemesis8, Ollama, Ollaya, Grub Crawler, and Ferricula / Steve), manually via `~/.hyperia/hyperia.json`, or programmatically by any connected agent.

Through Hyperia's MCP tools (`settings_set`, `settings_get`, `style_create`, `sticky_note_create`, `app_mount`, `render`), connected agents can inspect and modify terminal settings, mount live apps, and create floating notes in real time — with API keys and operator tokens stored in the OS credential store rather than plaintext config files.

See [docs/configuration.md](docs/configuration.md) for full configuration schema details.

---

## Architecture

```
Electron (UI + PTY sessions + zero-PTY xterm.js TUI host)
    │
    │── WebSocket bridge ──▶ hyperia-sidecar (Rust, :9800)
                                  │
                                  ├── HTTP API (terminal, Ghost v2 sessions, web archive, toolbox, telemetry)
                                  ├── MCP server (streamable HTTP at /mcp, 105 tools via progressive doors)
                                  ├── Built-in Ghost harness (multi-provider streaming, tool doors, widgets)
                                  ├── Evolving Toolbox (per-directory fn_* workers, saved apps, Ollaya router)
                                  ├── Vendored crates: lume (BM25), aegis-edit (piece-table), grub-md (HTML→MD)
                                  ├── Kokoro-82M + loqui-g2p TTS + Hertz radio call signs
                                  ├── Host-brokered Ferricula / Steve client (optional, off by default)
                                  └── 3D Overwatch deck (/dashboard) + OTLP telemetry
```

---

## Troubleshooting

### Authentication & Token Principles
1. **Inside Hyperia**: Every terminal pane spawned inside Hyperia automatically inherits `HYPERIA_AGENT_TOKEN` in its environment. Simply launch your CLI tool inside a Hyperia pane, and the environment token is passed automatically.
2. **Outside Hyperia (Bare-Metal / External Shell)**: Mint a persistent identity using `hyperia login <name>` or the `request_token` MCP tool (no credentials required), then export `HYPERIA_AGENT_TOKEN` in your shell profile (`~/.bashrc`, `~/.zshrc`). **Never bake literal token strings into configuration files.**

### Client Caveats
- **Claude Code**:
  - **Project Scope Overrides Global**: Project-scoped entries (`.mcp.json`) take precedence over user/global configurations. If a `.mcp.json` file exists in your working directory, global config changes will not apply.
  - **Header Lifecycle**: MCP headers are evaluated only when the session starts. Running `/mcp` reconnect inside an active session will not reload updated headers — restart the `claude` CLI process instead.
  - **Unset Variable Fallback**: Claude Code expands `${HYPERIA_AGENT_TOKEN}` in headers. If `HYPERIA_AGENT_TOKEN` is unset, it sends the literal string `${HYPERIA_AGENT_TOKEN}`.
- **OpenAI Codex**: Uses `bearer_token_env_var` in `--url` HTTP mode to read the token at runtime. TOML files do not expand arbitrary environment variables in string literals.
- **Grok**: Add `--scope project` to write config to `./.grok/config.toml` instead of global `~/.grok/config.toml`.

### Manual Configuration File Snippets

**Claude Code (`.mcp.json`):**
```json
{
  "mcpServers": {
    "hyperia": {
      "type": "http",
      "url": "${HYPERIA_MCP_URL:-http://localhost:9800/mcp}",
      "headers": {
        "Authorization": "Bearer ${HYPERIA_AGENT_TOKEN}"
      }
    }
  }
}
```

**OpenAI Codex (`~/.codex/config.toml`):**
```toml
[mcp_servers.hyperia]
url = "http://localhost:9800/mcp"
bearer_token_env_var = "HYPERIA_AGENT_TOKEN"
```

**Google Antigravity & Grok (`mcpServers` object in settings):**
```json
{
  "mcpServers": {
    "hyperia": {
      "serverUrl": "${HYPERIA_MCP_URL:-http://localhost:9800/mcp}",
      "headers": {
        "Authorization": "Bearer ${HYPERIA_AGENT_TOKEN}"
      }
    }
  }
}
```

### macOS File-Access Prompts

The first time an agent or CLI tool accesses protected directories (such as Documents, Desktop, or Downloads), macOS may display a system privacy prompt requesting permission. This is triggered by macOS's Transparency, Consent & Control (TCC) system, which prompts per application and per directory.

The prompt references the parent terminal application (e.g., Hyperia or Terminal.app) rather than the individual agent process. Granting permission allows access to files in that location; permissions can be managed or revoked at any time in **System Settings → Privacy & Security → Files and Folders**.

---

## Documentation

| Document | Description |
|----------|-------------|
| [Developing Hyperia](docs/developing.md) | Build from source, prerequisites, and dev environment |
| [MCP Tools](docs/mcp-tools.md) | Complete tool reference |
| [MCP Tool Doors](docs/doors.md) | Progressive-disclosure door model for Ghost and MCP |
| [Built-in Agent Harness](docs/ghost-agent.md) | Built-in Ghost assistant — models, sessions, widgets, behavior |
| [Configuration](docs/configuration.md) | Config file reference, `/config` TUI, and keyboard shortcuts |
| [Memory & Search](docs/memory.md) | Local search (lume) + optional external recall (Ferricula / Steve) |
| [Hertz Radio Relay](docs/hertz-relay.md) | Hertz-on-Pi token provisioning, call signs, and radio delivery |
| [Architecture](docs/architecture.md) | Codebase structure and component overview |
| [Building](docs/building.md) | Release builds — Windows (Azure Trusted Signing), macOS, and Linux |
| [Apple Signing](docs/signing-apple.md) | macOS code signing and notarization |

---

## License

BSD 2-Clause — see [LICENSE](LICENSE).

Based on [Hyper](https://github.com/vercel/hyper) by Vercel.
