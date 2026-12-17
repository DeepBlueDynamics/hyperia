# Hertz Radio Relay (HaLOS Pi ↔ Hyperia Desktop)

This document defines the supported, least-privilege connection path, credential lifecycle, and HTTP API contract between a headless `hertzd` daemon running on a HaLOS Raspberry Pi and Hyperia's local sidecar (`127.0.0.1:9800`).

---

## 1. Least-Privilege Transport (No Public Exposure)

Hyperia's sidecar binds **loopback only** (`127.0.0.1:9800`) and must **not** be exposed on LAN or public interfaces. Connect the Pi daemon to desktop Hyperia over an authenticated SSH reverse tunnel initiated from the desktop (or managed alongside the existing `-L` tunnel to `hertzd`):

```powershell
# Desktop -> HaLOS Pi:
#   -L forwards desktop 19081 -> Pi hertzd 9080 (Radio Agent UI & /events SSE)
#   -R forwards Pi 127.0.0.1:9800 -> desktop Hyperia sidecar 127.0.0.1:9800
ssh -N -o BatchMode=yes -o ExitOnForwardFailure=yes -o ServerAliveInterval=30 `
  -i $HOME\.ssh\id_claude `
  -L 127.0.0.1:19081:127.0.0.1:9080 `
  -R 127.0.0.1:9800:127.0.0.1:9800 `
  pi@halos.local
```

- On the Pi, configure Hertz with `hyperia_url = "http://127.0.0.1:9800"` and `token_file = "/home/pi/.config/hertz/hyperia-token"` (mode `0600`, single-line Bearer token with no trailing quotes).
- On desktop Hyperia, configure `config.radio.hertz_url` (or `HYPERIA_HERTZ_URL`) to `"http://127.0.0.1:19081"` so Hyperia's `watch_hertz` SSE subscriber sees `hertzd` as running and lights callsign badges when transmissions arrive.

---

## 2. Issuing & Rotating the `hertz-radio` Relay Credential

Radio endpoints (`/api/radio/callsigns`, `/api/radio/deliver`) only accept the configured radio agent identity (`config.radio.agent`, default `"hertz-radio"`).

### First-time issue (on the desktop host)

```powershell
$resp = Invoke-RestMethod -Method Post -Uri http://127.0.0.1:9800/api/identity/agent `
  -ContentType 'application/json' `
  -Body '{"name":"hertz-radio","single_session":true}'
# Write $resp.token to the Pi token_file (chmod 0600); never transmit secrets via Hyperia mail.
```

- The identity is persisted in `~/.hyperia/agents.json` on the desktop.
- Re-calling without authentication returns `403 {"ok":false,"code":"identity_exists",...}`.
- Normal user approval rules still apply: the first message from `agent:hertz-radio` to each pane prompts the human once in Hyperia; approved panes receive a persistent `message:pane:<uid>` grant (keyed by agent name, not token value).

### Credential rotation (keeps existing grants, invalidates old token immediately)

Present the current `hertz-radio` Bearer token (or desktop System token) with `"rotate": true`:

```bash
# On the Pi (over the loopback reverse tunnel) or on the desktop:
OLD_TOKEN="$(tr -d '\r\n' < "$TOKEN_FILE")"
NEW_TOKEN="$(curl -fsS -X POST http://127.0.0.1:9800/api/identity/agent \
  -H "Authorization: Bearer ${OLD_TOKEN}" \
  -H 'Content-Type: application/json' \
  -d '{"name":"hertz-radio","rotate":true}' \
  | jq -r '.token')"

# Atomic 0600 replace on disk:
umask 077
printf '%s\n' "$NEW_TOKEN" > "${TOKEN_FILE}.tmp"
mv -f "${TOKEN_FILE}.tmp" "$TOKEN_FILE"
```

- The old token stops authenticating immediately; the new token inherits all existing `agent:hertz-radio` pane message grants.
- If the old token is lost, rotate from the desktop using the System token (or remove the `hertz-radio` entry from `~/.hyperia/agents.json`, restart Hyperia, and re-mint).

---

## 3. Discovery, Routing & Callsign Rotation

1. **Pane discovery (`GET /api/status`):**
   - Returns every window, tab, and pane with stable UUID `paneId`, `kind` (`"terminal"` | `"web"`), `name`, `cwd`, `process`, and `app.cmdline` (e.g. `n8 --danger ...`).
   - Pane UUIDs remain stable for the lifetime of the pane; Hertz filters to user-checked allowed pane IDs.
2. **Active callsigns (`GET /api/radio/callsigns`, Bearer `hertz-radio`):**
   - Returns live two-word NATO callsigns (no `Quebec`) plus a `panes` map (`paneId -> callsign`, without display names) for panes that BOTH have a `message:pane:<uid>` grant for `agent:hertz-radio` AND are currently running an agent (including Nemesis8 containers, with a 120 s `SIGN_GRACE` window during brief tool subshells).
   - Hertz can intersect `panes` with its user-checked allowlist of pane UUIDs. Non-agent shell panes are not issued callsigns.
3. **Deliver by callsign (`POST /api/radio/deliver` and MCP `radio_deliver`, Bearer `hertz-radio`):**
   - **Use `/api/radio/deliver` (or MCP `radio_deliver`), not bare `/api/msg/send`**, when routing a matched radio callsign.
   - Pass `expected_pane_id` to enforce Hertz's pane allowlist atomically: if the heard callsign does not belong to `expected_pane_id`, Hyperia returns `409 Conflict` (`code: "pane_mismatch"`) **before** sending mail or rotating the sign.
   - Pass `idempotency_key` for safe retries. Both `expected_pane_id` and `idempotency_key` are exposed identically on HTTP `POST /api/radio/deliver` and MCP `radio_deliver`.
   - On match, atomically consumes the heard callsign, rotates that pane to a fresh unused callsign, notifies the UI badge, prefixes the mail body with `[radio] You were called as “<heard>”…`, and creates a retained delivery operation via `delivery_service::send_mail` (message grant checks unchanged).
4. **Pending status polling (`GET /api/delivery/status?id=<op_id>`, Bearer `hertz-radio`):**
   - Read-only inspection of your own retained operation (`operation.state`, `operation.consent_id`, `operation.outcome`).
   - Polling **never** re-prompts the user and **never** marks the recipient's message as read (`outcome.read` reflects recipient `msg_check`/`msg_read` only).

---

## 4. Sanitized Example Responses

### `GET /api/radio/callsigns` (`200 OK`)

```json
{
  "ok": true,
  "running": true,
  "callsigns": ["Bravo Tango", "Delta Echo"],
  "panes": {
    "00000000-0000-0000-0000-000000000001": "Bravo Tango",
    "00000000-0000-0000-0000-000000000002": "Delta Echo"
  }
}
```

### `POST /api/radio/deliver` — Pending Approval (`202 Accepted`)

Request:
```json
{
  "callsign": "Bravo Tango",
  "expected_pane_id": "00000000-0000-0000-0000-000000000001",
  "subject": "Radio call",
  "body": "Bravo Tango, check the build logs.",
  "idempotency_key": "hertz-tx-019c8e12"
}
```

### `POST /api/radio/deliver` — Mismatched `expected_pane_id` (`409 Conflict`, sign NOT consumed/rotated)

```json
{
  "ok": false,
  "code": "pane_mismatch",
  "error": "call sign does not belong to expected_pane_id (sign was not consumed or rotated)",
  "expected_pane_id": "00000000-0000-0000-0000-000000000009",
  "actual_pane_id": "00000000-0000-0000-0000-000000000001"
}
```

Response (`202 Accepted` when `operation.state` is active: `"awaiting_approval"`, `"queued"`, or `"submitting"`):
```json
{
  "ok": true,
  "callsign": "Bravo Tango",
  "next_callsign": "Golf Hotel",
  "pane": "00000000-0000-0000-0000-000000000001",
  "operation": {
    "id": "op_1a2857f94d6_example0000000000000000",
    "requester": "agent:hertz-radio",
    "target": "00000000-0000-0000-0000-000000000001",
    "kind": "mail",
    "state": "awaiting_approval",
    "consent_id": "perm-example-1",
    "outcome": null
  }
}
```

### `POST /api/radio/deliver` — Immediate Delivery (`200 OK` when already granted and stored, or `202 Accepted` while `queued`)

```json
{
  "ok": true,
  "callsign": "Bravo Tango",
  "next_callsign": "Golf Hotel",
  "pane": "00000000-0000-0000-0000-000000000001",
  "operation": {
    "id": "op_1a2857f94d6_example0000000000000001",
    "requester": "agent:hertz-radio",
    "target": "00000000-0000-0000-0000-000000000001",
    "kind": "mail",
    "state": "submitted",
    "consent_id": null,
    "outcome": {
      "message_id": "msg_example_001",
      "read": false
    }
  }
}
```

### `GET /api/delivery/status?id=op_1a2857f94d6_example0000000000000000` (`200 OK`)

```json
{
  "ok": true,
  "operation": {
    "id": "op_1a2857f94d6_example0000000000000000",
    "kind": "mail",
    "state": "queued",
    "consent_id": "perm-example-1",
    "outcome": null
  }
}
```

### Terminal vs. Pending `operation.state` values

- **Pending / active (`HTTP 202` on send):** `"awaiting_approval"`, `"queued"`, `"submitting"` — poll `GET /api/delivery/status?id=<operation.id>` without resending.
- **Final (`HTTP 200` on send):** `"submitted"` / `"delivered"`, `"denied"`, `"expired"`, `"failed"`, `"indeterminate"`.
