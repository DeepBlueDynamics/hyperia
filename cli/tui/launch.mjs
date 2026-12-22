// The user chooses each action. Models never supply shell commands or destinations.
import {checkVersion} from './release.mjs'
import {spawn} from 'node:child_process'
import {readFile} from 'node:fs/promises'
import {homedir} from 'node:os'
import {join} from 'node:path'
import {setTimeout as delay} from 'node:timers/promises'

const demo = {
	shell: ['PowerShell 7', 'WSL', 'Command Prompt', 'Git Bash'],
	agent: ['Claude Code', 'Codex', 'Nemesis8', 'OpenCode', 'Grok'],
	restore: ['chonk.cpp', 'Hyperia', 'Hertz'],
	web: ['https://deepbluedynamics.com/', 'http://localhost:3000/']
}
const history = {live: [], demo: []}
const control = /[\x00-\x1f\x7f-\x9f]/
const agentNames = /^(claude( code)?|nemesis8|antigravity|codex|opencode|grok|hermes|pi|gemini|aider|copilot)(\b|$)/i

export function sidecar() {
	const invalid = Error('Set HYPERIA_MCP_URL to a local Hyperia sidecar, e.g. http://localhost:9800/mcp.')
	let endpoint
	try { endpoint = new URL(process.env.HYPERIA_MCP_URL || 'http://localhost:9800/mcp') }
	catch { throw invalid }
	if (!['localhost', '127.0.0.1', '[::1]'].includes(endpoint.hostname) || !['http:', 'https:'].includes(endpoint.protocol)
		|| endpoint.username || endpoint.password || !/^\/(mcp\/?)?$/.test(endpoint.pathname) || endpoint.search || endpoint.hash)
		throw invalid
	return endpoint.origin
}

async function pingSidecar(origin) {
	try {
		const r = await fetch(origin + '/api/status', {method: 'GET', redirect: 'error', signal: AbortSignal.timeout(900)})
		return r.ok
	} catch {
		return false
	}
}

/**
 * Connect to a running local Hyperia sidecar, or best-effort start `hyperia-sidecar`
 * detached when run from a standalone terminal outside the Electron app.
 */
export async function ensureSidecar(origin = sidecar(), {autostart = true} = {}) {
	if (await pingSidecar(origin)) return {reachable: true, started: false}
	if (!autostart) return {reachable: false, started: false}
	const port = new URL(origin).port || '9800'
	const bin = process.platform === 'win32' ? 'hyperia-sidecar.exe' : 'hyperia-sidecar'
	try {
		const child = spawn(bin, [], {
			detached: true,
			stdio: 'ignore',
			env: {...process.env, HYPERIA_PORT: port}
		})
		child.unref()
	} catch {
		return {reachable: false, started: false}
	}
	for (let i = 0; i < 12; i++) {
		await delay(250)
		if (await pingSidecar(origin)) return {reachable: true, started: true}
	}
	return {reachable: false, started: false}
}

export function parameters(kind, value = '', origin = undefined) {
	if (kind === 'dashboard')
		return {url: (origin ?? sidecar()) + '/dashboard'}
	if (kind === 'configure')
		throw Error('Configure Hyperia directly in the TUI (/config or press C).')
	const name = typeof value === 'string' ? value.trim() : ''
	if (!name || control.test(value)) throw Error('Enter a URL, profile or workspace name.')
	if (kind === 'web') {
		let url
		try {
			url = new URL(/^[a-z][\w+.-]*:/i.test(name) && !/^[\w.-]+:\d+([/?#]|$)/.test(name) ? name : 'https://' + name)
		} catch { throw Error('Enter a valid HTTP or HTTPS address.') }
		if (!['http:', 'https:'].includes(url.protocol) || !url.hostname || url.username || url.password)
			throw Error('Use an HTTP or HTTPS URL without embedded credentials.')
		return {url: url.href}
	}
	// Named workspaces restore into new windows. Saved tabs need Electron's
	// 'restore tab workspace' IPC and cannot be restored through this MCP call.
	if (kind === 'restore') {
		if (/^[.]{1,2}$|[<>:"/\\|?*]/.test(name) || Buffer.byteLength(name) > 100)
			throw Error('Use a saved workspace name, without a path (up to 100 bytes).')
		return {name}
	}
	if (kind !== 'shell' && kind !== 'agent') throw Error('Unknown pane type.')
	return {profile: name}
}

async function identity() {
	const env = process.env
	if (env.HYPERIA_AGENT_TOKEN || env.HYPERIA_CLI_TOKEN) return env.HYPERIA_AGENT_TOKEN || env.HYPERIA_CLI_TOKEN
	try {
		const file = join(env.USERPROFILE || env.HOME || homedir(), '.hyperia', 'cli.json')
		return JSON.parse(await readFile(file, 'utf8')).token
	} catch { return null }
}

async function request(url, label, options = {}) {
	let r
	try {
		r = await fetch(url, {...options, redirect: 'error', signal: AbortSignal.timeout(options.method === 'POST' ? 30000 : 8000)})
	} catch (err) {
		const detail = err.name === 'TimeoutError' ? 'timed out' : 'unreachable'
		throw Error(label + ' ' + detail + '.' + (options.method === 'POST' ? ' Check your panes before retrying.' : ''))
	}
	if (label === 'Hyperia MCP' && [401, 403].includes(r.status))
		throw Error('Check hyperia doctor and the pane’s access settings.')
	if (!r.ok) throw Error(label + ' returned HTTP ' + r.status + '.')
	return r.text()
}

function failure(message) {
	const reason = message?.message || message || 'Request denied.'
	throw Error(String(reason).replace(/[\x00-\x1f\x7f-\x9f]/g, ' ').slice(0, 180))
}

// Hyperia returns JSON inside a text block, including some HTTP errors that
// arrive in successful MCP responses. Check the envelope AND the service result.
function response(body, tool) {
	const frames = body.split(/\r?\n/).filter(l => l.startsWith('data:')).map(s => s.slice(5))
	for (const part of [body, ...frames.reverse()]) {
		let data
		try { data = JSON.parse(part) } catch { continue }
		if (data?.id !== 1) continue
		if (data.error) failure(data.error)
		const result = data.result
		const text = result?.content?.find?.(c => typeof c?.text === 'string')?.text
		if (result?.isError || result?.error) failure(result.error || text)
		let payload = result?.structuredContent
		if (!payload && text) {
			try { payload = JSON.parse(text) }
			catch { failure(text) }
		}
		if (!payload || typeof payload !== 'object') break
		if (payload.pending) throw Error(tool === 'workspace_restore'
			? 'Approve in Hyperia, then request the workspace again.'
			: 'Awaiting approval in Hyperia. The pane opens on approval. Do not retry.')
		if (payload.error || payload.ok === false || payload.success === false || payload.status === 'error')
			failure(payload.error || payload.message)
		if (tool === 'terminal_split' && !(payload.paneId || payload.ok === true || payload.success === true)) break
		if (tool === 'workspace_restore' && payload.ok !== true && !payload.restored) break
		return payload
	}
	throw Error('Unrecognized MCP reply. Check your panes before retrying.')
}

async function call(origin, name, args = {}) {
	const token = await identity()
	if (!token) throw Error('Run hyperia login or start in an authenticated Hyperia pane.')
	const body = await request(origin + '/mcp', 'Hyperia MCP', {
		method: 'POST',
		headers: {Accept: 'application/json, text/event-stream', 'Content-Type': 'application/json', Authorization: 'Bearer ' + token},
		body: JSON.stringify({jsonrpc: '2.0', id: 1, method: 'tools/call', params: {name, arguments: args}})
	})
	return response(body, name)
}

function remember(url, live) {
	const key = live ? 'live' : 'demo'
	history[key] = [url, ...history[key].filter(s => s !== url)].slice(0, 20)
}

export async function choices(mode, live) {
	if (mode === 'web') return live ? [...history.live] : [...new Set([...history.demo, ...demo.web])]
	if (!['restore', 'agent', 'shell'].includes(mode)) return []
	if (!live) return [...demo[mode]]
	const workspace = mode === 'restore'
	const data = await call(sidecar(), workspace ? 'workspace_list' : 'settings_list_profiles')
	const rows = workspace ? data.workspaces : data.profiles
	if (!Array.isArray(rows)) throw Error('Missing ' + (workspace ? 'workspaces' : 'profiles') + ' in Hyperia response.')
	const valid = rows.filter(r => typeof r?.name === 'string' && r.name.trim() && !control.test(r.name) && r.valid !== false)
	if (!workspace) {
		// settings_list_profiles omits kind on some builds. Keep unknown custom
		// profiles available even when their names don't identify the harness.
		const rank = r => {
			const agent = r.kind ? r.kind === 'agent' : agentNames.test(r.name) || agentNames.test(String(r.shell || '').split(/[\\/]/).pop())
			return (agent === (mode === 'agent') ? 0 : 2) + (r.name === data.defaultProfile ? 0 : 1)
		}
		valid.sort((a, b) => rank(a) - rank(b))
	}
	return [...new Set(valid.map(r => r.name))]
}

export async function launch(mode, input, live) {
	const origin = live ? sidecar() : 'http://localhost:9800'
	if (mode === 'update') return live ? checkVersion(origin) : 'Preview only · Hyperia v0.21.12 installed · v0.21.13 available.'
	const args = parameters(mode, input, origin)
	if (mode === 'restore') {
		if (!live) return 'Preview only · Restore ' + args.name + ' in new windows.'
		await call(origin, 'workspace_restore', args)
		return 'Requested workspace ' + args.name + ' in new windows.'
	}
	if (live) await call(origin, 'terminal_split', args)
	let label = args.url || args.profile
	if (mode === 'web') {
		// Keep query strings and fragments (often tokens) out of chat/history.
		const url = new URL(args.url)
		label = url.search || url.hash ? url.origin + '/' : url.href
		remember(label, live)
	}
	return (live ? 'Requested ' : 'Preview only · Open ') + label + ' beside the active pane.'
}
