// Shared pure TUI controller for both Node (`hyperia tui`) and Electron xterm.js picker panes.
// Zero Node-only imports so it runs identically in Node 22+ and Electron's renderer.
import {buildConfigRows, buildServiceAccordionRows} from './screen.mjs'

const modes = ['web', 'shell', 'agent', 'sessions', 'restore', 'chat', 'update']
const shortcuts = {w: 'web', s: 'shell', h: 'agent', a: 'agent', o: 'sessions', r: 'restore', u: 'update', d: 'dashboard', c: 'configure'}
const initial = {web: '', shell: 'PowerShell 7', agent: 'Claude Code', restore: '', chat: '', pick: ''}
const warning = 'Hyperia Ghost · host file, Docker & exec tools require approval'
const example = 'What’s blocking Antigravity?'
const segmenter = new Intl.Segmenter(undefined, {granularity: 'grapheme'})

export const CONFIG_PROVIDERS = [
	{id: 'ollama', label: 'Ollama (Local & Cloud)', kind: 'ollama'},
	{id: 'n8:antigravity', label: 'Antigravity (n8)', kind: 'n8', n8Name: 'antigravity'},
	{id: 'n8:claude', label: 'Claude (n8)', kind: 'n8', n8Name: 'claude'},
	{id: 'n8:codex', label: 'Codex (n8)', kind: 'n8', n8Name: 'codex'},
	{id: 'n8:grok', label: 'Grok (n8)', kind: 'n8', n8Name: 'grok'}
]

const N8_FALLBACK_MODELS = {
	antigravity: [
		{id: 'gemini-helium-low', base: 'gemini-helium', label: 'Gemini Helium (Low)', levels: ['low', 'medium', 'high', 'xhigh']},
		{id: 'gemini-4-hydrogen-low', base: 'gemini-4-hydrogen', label: 'Gemini Hydrogen (Low)', levels: ['low', 'medium', 'high', 'xhigh']},
		{id: 'gemini-4-carbon-low', base: 'gemini-4-carbon', label: 'Gemini Carbon (Low)', levels: ['low', 'medium', 'high']},
		{id: 'gemini-4-neon-low', base: 'gemini-4-neon', label: 'Gemini Neon (Low)', levels: ['low', 'medium', 'high', 'xhigh']},
		{id: 'default', label: 'Provider default (n8 configured)'}
	],
	claude: [
		{id: 'claude-haiku-4-5', label: 'Claude Haiku 4.5 (fast / cheap)'},
		{id: 'claude-sonnet-4-6', label: 'Claude Sonnet 4.6'},
		{id: 'claude-opus-4-6', label: 'Claude Opus 4.6'},
		{id: 'default', label: 'Provider default (n8 configured)'}
	],
	codex: [
		{id: 'gpt-5-mini', label: 'GPT-5 Mini (fast / cheap)'},
		{id: 'gpt-5.4-mini', label: 'GPT-5.4 Mini'},
		{id: 'gpt-5.4', label: 'GPT-5.4'},
		{id: 'default', label: 'Provider default (n8 configured)'}
	],
	grok: [
		{id: 'grok-4.3', label: 'Grok 4.3 (fast)'},
		{id: 'grok-4', label: 'Grok 4'},
		{id: 'default', label: 'Provider default (n8 configured)'}
	]
}

const formatN8Name = name => name.charAt(0).toUpperCase() + name.slice(1)
const formatLevelTitle = lvl => lvl === 'xhigh' ? 'XHigh' : (lvl.charAt(0).toUpperCase() + lvl.slice(1))

const CONFIG_MENU_ITEMS = [
	{id: 'provider', key: '1', label: 'Ghost Provider & Model', cmd: '/provider'},
	{id: 'hertz', key: '2', label: 'Hertz / Radio (Pi Setup)', cmd: '/hertz'},
	{id: 'services', key: '3', label: 'Services', cmd: '/services'}
]

// Pure ANSI/VT control sequence stripper (equivalent to node:util stripVTControlCharacters).
const stripAnsi = value =>
	String(value ?? '').replace(/\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[PX^_][^\x1b]*\x1b\\|[@-Z\\-_])/g, '')

// Nothing returned by a model, tool or pasted input may control the terminal.
export const clean = value => stripAnsi(value).replace(/[\x00-\x09\x0b-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069]/g, '')
export const single = value => clean(value).replaceAll('\n', ' ')
const clamp = (n, min, max) => Math.max(min, Math.min(max, n))
const timeout = ms => AbortSignal.timeout(ms)
let fallbackEntrySeq = 0
function newEntryId(prefix = 't') {
	if (typeof globalThis.crypto?.randomUUID === 'function') {
		return `${prefix}-${globalThis.crypto.randomUUID()}`
	}
	return `${prefix}-${Date.now().toString(36)}-${++fallbackEntrySeq}`
}
export class PublicError extends Error {}

function sleep(ms, signal) {
	return new Promise((resolve, reject) => {
		if (signal?.aborted) return reject(signal.reason || new DOMException('Aborted', 'AbortError'))
		const timer = setTimeout(() => {
			signal?.removeEventListener('abort', onAbort)
			resolve()
		}, ms)
		const onAbort = () => {
			clearTimeout(timer)
			reject(signal.reason || new DOMException('Aborted', 'AbortError'))
		}
		signal?.addEventListener('abort', onAbort, {once: true})
	})
}

async function *events(body) {
	// An SSE event can span byte chunks, UTF-8 sequences and multiple data lines.
	let buffer = ''
	const reader = body.getReader()
	const decoder = new TextDecoder()
	try {
		while (true) {
			const {done, value} = await reader.read()
			if (done) break
			buffer += decoder.decode(value, {stream: true})
			let match
			while ((match = /\r?\n\r?\n/.exec(buffer))) {
				const block = buffer.slice(0, match.index)
				buffer = buffer.slice(match.index + match[0].length)
				const data = block.split(/\r?\n/).filter(line => line.startsWith('data:'))
					.map(line => line.slice(5).trimStart()).join('\n')
				if (data) yield JSON.parse(data)
			}
			if (buffer.length > 4_000_000) throw new PublicError('Ghost sent an oversized event.')
		}
		buffer += decoder.decode()
		if (buffer.trim()) {
			const data = buffer.split(/\r?\n/).filter(line => line.startsWith('data:'))
				.map(line => line.slice(5).trimStart()).join('\n')
			if (data) yield JSON.parse(data)
		}
	} finally {
		try { reader.releaseLock() } catch {}
	}
}

// Allowlist-only public target hint for tool_result lines — never echoes arbitrary
// args (like secret/token/value/content) or raw tool output into the transcript.
function safeToolTarget(input) {
	if (!input || typeof input !== 'object') return ''
	for (const key of ['pane', 'pane_id', 'door', 'profile', 'to_label', 'title', 'path']) {
		const v = input[key]
		if (typeof v === 'string' && v.trim()) return single(v.trim()).slice(0, 48)
	}
	if (typeof input.url === 'string' && input.url.trim()) {
		try {
			const u = new URL(input.url.trim())
			return single(u.origin + (u.pathname && u.pathname !== '/' ? u.pathname : '')).slice(0, 48)
		} catch {}
	}
	return ''
}

export function controller({
	live = false,
	motion = true,
	inlineConfig = false,
	sessionId = '',
	/** @type {() => string} */
	getWorkspace = () => '',
	/** @type {((workspace: string) => void) | null} */
	onWorkspaceChange = null,
	/** @type {string | (() => string)} */
	sidecarOrigin = 'http://localhost:9800',
	/** @type {(mode: string, value: string, live: boolean) => Promise<string | null | undefined>} */
	open = async (_mode, _value, _live) => 'Preview only.',
	/** @type {(mode: string, live: boolean) => Promise<string[]>} */
	options = async (_mode, _live) => [],
	/** @type {((mount: {id: string, name: string, srcdoc: string, height: number, exposes: string[], permits: string[], surface?: string, agent_readable?: boolean}) => void) | null} */
	onToolMount = null,
	/** @type {((update: {id: string, version: number, data: any}) => void) | null} */
	onToolMountUpdate = null,
	initialState = {},
	/** @type {((text: string) => void | Promise<void>) | null} */
	copyText = null,
	onChange = () => {}
} = {}) {
	const state = {
		mode: 'pick',
		selected: 5,
		input: '',
		cursor: 0,
		history: [],
		live,
		choices: [],
		choiceMeta: [],
		choiceIndex: -1,
		provider: live ? '' : 'ollama',
		model: live ? 'Checking…' : 'qwen3:8b',
		busy: false,
		busyLabel: '',
		loadingOptions: false,
		inPane: false,
		waiting: false,
		widget: null,
		showAllHistory: false,
		notice: live ? warning : '',
		motion,
		menuAlign: 'left',
		scroll: 0,
		// In-TUI /config, /provider, /hertz, /services state
		config: {
			items: CONFIG_MENU_ITEMS,
			selected: 0,
			returnMode: 'pick',
			providerStep: 'providers', // 'providers' | 'models'
			providerList: [],
			providerIndex: 0,
			provider: '',
			savedProvider: '',
			savedModel: '',
			keys: {},
			keyStatus: {},
			ollamaPort: 11434,
			ollamaInstalledCount: 0,
			n8Installed: false,
			n8Built: [],
			n8ProviderModels: {},
			n8Danger: false,
			n8Workspace: '',
			catalog: null,
			models: [],
			modelIndex: 0,
			effortLevel: 'low',
			promptKind: '', // '' | 'apikey' | 'port' | 'hertz_url'
			loading: false,
			hertz: null,
			hertzSnippet: '',
			hertzSnippet: '',
			hertzSsh: '',
			services: null,
			servicesOpen: true,
			serviceExpanded: '',
			serviceIndex: 0,
			serviceEditId: ''
		},
		session: {
			id: '',
			workspace: '',
			workspaceLabel: '',
			count: 0,
			activeCount: 0,
			generation: 0,
			lastSeq: 0,
			returnMode: 'pick',
			loading: false,
			workspaces: [],
			sessions: [],
			index: 0,
			view: 'sessions' // 'sessions' | 'workspaces'
		},
		// In-TUI Add / Edit Custom Agent or Shell form state
		addProfile: {
			kind: 'agent',
			returnMode: 'agent',
			originalName: '',
			canDelete: false,
			confirmDelete: false,
			fieldIndex: 0,
			fields: {name: '', executable: '', args: '', env: ''},
			defaultBaseShell: ''
		},
		// Phase 2 Web archive (★ Bookmarks, !save, !crawl, Lume search)
		web: {
			filter: 'all', // 'all' | 'bookmarks'
			items: [],
			activeCrawlId: ''
		},
		// Intrinsic built-in Ghost mailbox (live unread badge + auto-activation on incoming mail)
		mail: {
			unread: 0,
			lastFrom: '',
			lastSubject: '',
			lastMessageId: '',
			pendingWake: false
		},
		// Tier 2 standalone live TUI telemetry monitor (!monitor / /monitor)
		monitor: {
			loading: false,
			error: '',
			data: null,
			updatedAt: '',
			returnMode: 'chat'
		},
		// Per-model settings editor (`C` in /provider or /model-config)
		modelSettings: {
			model: '',
			index: 0,
			returnMode: 'provider',
			saving: false,
			values: {
				think: null,
				temperature: null,
				max_output_tokens: null,
				context_tokens: null,
				tool_doors: null,
				xml_tool_fallback: null
			}
		},
		// Native TUI floating overlay widgets anchored above the prompt shelf
		floatingWidgets: [],
		// Phase 5 Directory-Scoped Evolving Toolbox (/toolbox, !apps)
		toolbox: {
			loading: false,
			error: '',
			data: null,
			index: 0,
			returnMode: 'chat'
		},
		...initialState
	}
	const resolveOrigin = () => (typeof sidecarOrigin === 'function' ? sidecarOrigin() : sidecarOrigin)
	const origin = () => resolveOrigin()
	const url = live ? origin() + '/api/ghost/' : null
	let sid = single(sessionId || ('tui-' + Math.random().toString(36).slice(2, 10) + '-' + Date.now().toString(36)))
	const folderLabel = p => {
		const cleanPath = String(p || '').trim().replace(/\\/g, '/').replace(/\/+$/, '')
		if (!cleanPath) return 'current folder'
		return cleanPath.split('/').filter(Boolean).pop() || cleanPath
	}
	const currentWs = () => (typeof getWorkspace === 'function' ? String(getWorkspace() || '').trim() : '')
	state.session.id = sid
	state.session.workspace = currentWs()
	state.session.workspaceLabel = folderLabel(state.session.workspace)
	let past = [], recall = 0, draft = '', savedChat = '', active = null, widget = null, paste = false, probe = 0
	let generation = 0, readyNotice = live ? warning : '', watercoolerNotice = ''
	for (const item of state.history || []) {
		if (item?.kind === 'thinking' && !item.id) item.id = newEntryId('t')
		else if (item?.kind === 'tui_app' && !item.id) item.id = newEntryId('tui')
	}
	let pendingApprovals = []
	function flushPendingApprovals() {
		if (!pendingApprovals.length) return
		const items = pendingApprovals.splice(0, pendingApprovals.length)
		for (const item of items) {
			record(item.allowed ? 'info' : 'error', item.text)
		}
	}
	const MODEL_SETTING_FIELDS = [
		{key: 'think', label: 'Thinking / Reasoning', choices: [null, true, false]},
		{key: 'temperature', label: 'Temperature', choices: [null, 0, 0.2, 0.5, 0.7, 1.0]},
		{key: 'max_output_tokens', label: 'Max Output Tokens', choices: [null, 4096, 8192, 16384, 32768]},
		{key: 'context_tokens', label: 'Context Window', choices: [null, 16384, 32768, 65536, 131072]},
		{key: 'tool_doors', label: 'Tool Doors', choices: [null, 'auto', 'on', 'off']},
		{key: 'xml_tool_fallback', label: 'XML <tool_call> Fallback', choices: [null, true, false]}
	]
	function openModelSettings(modelId, returnMode = 'provider') {
		const target = single(modelId || state.config.savedModel || state.model || '')
		if (!target || target === 'Checking…') {
			state.notice = 'Pick a model first before configuring per-model settings.'
			onChange()
			return
		}
		const saved = (state.config.modelSettingsMap && state.config.modelSettingsMap[target]) || {}
		state.modelSettings = {
			model: target,
			index: 0,
			returnMode: returnMode || 'provider',
			saving: false,
			values: {
				think: typeof saved.think === 'boolean' ? saved.think : null,
				temperature: typeof saved.temperature === 'number' ? saved.temperature : null,
				max_output_tokens: typeof saved.max_output_tokens === 'number' ? saved.max_output_tokens : null,
				context_tokens: typeof saved.context_tokens === 'number' ? saved.context_tokens : null,
				tool_doors: typeof saved.tool_doors === 'string' ? saved.tool_doors : null,
				xml_tool_fallback: typeof saved.xml_tool_fallback === 'boolean' ? saved.xml_tool_fallback : null
			}
		}
		state.mode = 'model_settings'
		state.notice = `Per-model settings for ${target} (null = auto default)`
		onChange()
	}
	function cycleModelSetting(dir = 1) {
		const ms = state.modelSettings
		const spec = MODEL_SETTING_FIELDS[ms.index]
		if (!spec) return
		const cur = ms.values[spec.key] ?? null
		const curIdx = spec.choices.findIndex(v => v === cur)
		const nextIdx = (curIdx < 0 ? 0 : curIdx + (dir >= 0 ? 1 : -1) + spec.choices.length) % spec.choices.length
		ms.values[spec.key] = spec.choices[nextIdx]
		onChange()
	}
	async function saveModelSettings(reset = false) {
		const ms = state.modelSettings
		if (!ms.model) return
		if (reset) {
			for (const spec of MODEL_SETTING_FIELDS) ms.values[spec.key] = null
		}
		const cleanObj = {}
		for (const spec of MODEL_SETTING_FIELDS) {
			const v = ms.values[spec.key]
			if (v !== null && v !== undefined) cleanObj[spec.key] = v
		}
		const payloadVal = Object.keys(cleanObj).length ? cleanObj : null
		if (!state.config.modelSettingsMap) state.config.modelSettingsMap = {}
		if (payloadVal) state.config.modelSettingsMap[ms.model] = cleanObj
		else delete state.config.modelSettingsMap[ms.model]
		if (!live) {
			state.notice = payloadVal
				? `Saved settings for ${ms.model} (preview).`
				: `Reset settings for ${ms.model} to defaults (preview).`
			onChange()
			return
		}
		ms.saving = true
		onChange()
		try {
			const r = await (await postApi('/api/agent/config', {model_settings: {[ms.model]: payloadVal}})).json()
			if (r?.ok) {
				state.notice = payloadVal
					? `Saved per-model settings for ${ms.model}.`
					: `Reset ${ms.model} to default settings.`
			} else {
				state.notice = single(r?.error || 'Could not save model settings.')
			}
		} catch (e) {
			state.notice = single(e?.message || 'Could not save model settings.')
		} finally {
			ms.saving = false
			onChange()
		}
	}
	let monitorTimer = null
	function stopMonitor() {
		if (monitorTimer) {
			clearInterval(monitorTimer)
			monitorTimer = null
		}
	}
	async function refreshMonitor() {
		if (!live) {
			state.monitor.loading = false
			state.monitor.error = 'Live sidecar required for telemetry monitor.'
			onChange()
			return
		}
		state.monitor.loading = !state.monitor.data
		try {
			const res = await postApi('/api/telemetry/query', {kind: 'summary', limit: 60}, timeout(4000))
			const body = await res.json().catch(() => null)
			if (res.ok && body?.ok) {
				state.monitor.data = body
				state.monitor.error = ''
				state.monitor.updatedAt = new Date().toLocaleTimeString([], {hour: '2-digit', minute: '2-digit', second: '2-digit'})
			} else {
				state.monitor.error = single(body?.error || `HTTP ${res.status}`)
			}
		} catch (e) {
			state.monitor.error = single(e?.message || 'Sidecar unreachable.')
		} finally {
			state.monitor.loading = false
			onChange()
		}
	}
	function openMonitor(returnMode = 'chat') {
		stopMonitor()
		state.monitor.returnMode = returnMode || 'chat'
		state.monitor.error = ''
		state.mode = 'monitor'
		state.notice = ''
		void refreshMonitor()
		if (live) {
			monitorTimer = setInterval(() => {
				if (state.mode !== 'monitor') {
					stopMonitor()
					return
				}
				void refreshMonitor()
			}, 2000)
			monitorTimer?.unref?.()
		}
		onChange()
	}

	function record(kind, text, extra = null) {
		const row = extra ? {kind, text: clean(text), ...extra} : {kind, text: clean(text)}
		state.history.push(row)
		if (state.history.length > 400) state.history.splice(0, state.history.length - 400)
		return row
	}
	function appendThinking(chunk, bracketed = false) {
		let txt = clean(chunk)
		let last = state.history.at(-1)
		if (last?.kind !== 'thinking' || !last.streaming) {
			last = record('thinking', '', {id: newEntryId('t'), expanded: false, streaming: true, bracketed})
		}
		if (!last.text || !last.text.trim()) txt = txt.replace(/^(?:\s*\[Thinking:\s*)+/i, '')
		else txt = txt.replace(/^\s*\[Thinking:\s*/i, '')
		if (txt) last.text = (last.text + txt).slice(-32000)
		return last
	}
	function endThinking() {
		const last = state.history.at(-1)
		if (last?.kind === 'thinking') last.streaming = false
	}
	function appendAssistantChunk(chunk) {
		const txt = clean(chunk)
		if (!txt) return
		let last = state.history.at(-1)
		// If currently filling an inline [Thinking: ...] block from text_delta, keep routing until closing ']'
		if (last?.kind === 'thinking' && last.streaming && last.bracketed) {
			const closeIdx = txt.indexOf(']')
			if (closeIdx < 0) {
				last.text = (last.text + txt).slice(-32000)
				return
			}
			const inside = txt.slice(0, closeIdx)
			if (inside) last.text = (last.text + inside).slice(-32000)
			last.streaming = false
			last.bracketed = false
			const rest = txt.slice(closeIdx + 1).replace(/^\s*\n?/, '')
			if (rest) appendAssistantChunk(rest)
			return
		}
		// Detect inline `[Thinking: ...]` blocks emitted inside plain assistant text
		if (last?.kind !== 'assistant') {
			const trimmedStart = txt.replace(/^\s+/, '')
			if (trimmedStart.startsWith('[Thinking:')) {
				const afterTag = trimmedStart.replace(/^(?:\[Thinking:\s*)+/i, '')
				const closeIdx = afterTag.indexOf(']')
				if (closeIdx < 0) {
					appendThinking(afterTag, true)
					return
				}
				const tRow = appendThinking(afterTag.slice(0, closeIdx), false)
				tRow.streaming = false
				const rest = afterTag.slice(closeIdx + 1).replace(/^\s*\n?/, '')
				if (rest) appendAssistantChunk(rest)
				return
			}
			last = record('assistant', '')
		}
		last.text = (last.text + txt).slice(-64000)
		// Handle `[Thinking:` that arrived split across the first few tokens of an assistant row
		if (last.kind === 'assistant' && /^\s*\[Thinking:/i.test(last.text)) {
			const raw = last.text.replace(/^(?:\s*\[Thinking:\s*)+/i, '')
			const closeIdx = raw.indexOf(']')
			if (closeIdx < 0) {
				last.id = last.id || newEntryId('t')
				last.kind = 'thinking'
				last.expanded = false
				last.streaming = true
				last.bracketed = true
				last.text = raw.slice(-32000)
			} else {
				const thought = raw.slice(0, closeIdx).trim()
				const rest = raw.slice(closeIdx + 1).replace(/^\s*\n?/, '')
				last.id = last.id || newEntryId('t')
				last.kind = 'thinking'
				last.expanded = false
				last.streaming = false
				last.bracketed = false
				last.text = thought.slice(-32000)
				if (rest) record('assistant', rest)
			}
		}
	}
	function recordHydrated(kind, text) {
		if (kind !== 'assistant' || !text.includes('[Thinking:')) {
			record(kind, text, kind === 'thinking' ? {id: newEntryId('t'), expanded: false, streaming: false} : null)
			return
		}
		let rem = clean(text)
		while (rem.length) {
			const startIdx = rem.indexOf('[Thinking:')
			if (startIdx < 0) {
				const tail = rem.trim()
				if (tail) record('assistant', tail)
				break
			}
			const before = rem.slice(0, startIdx).trim()
			if (before) record('assistant', before)
			const afterTag = rem.slice(startIdx + '[Thinking:'.length)
			const endIdx = afterTag.indexOf(']')
			if (endIdx < 0) {
				record('thinking', afterTag.trim(), {id: newEntryId('t'), expanded: false, streaming: false})
				break
			}
			record('thinking', afterTag.slice(0, endIdx).trim(), {id: newEntryId('t'), expanded: false, streaming: false})
			rem = afterTag.slice(endIdx + 1)
		}
	}
	function handleWatercooler(ev) {
		endThinking()
		const summary = single(ev?.summary || '')
		const calls = Number(ev?.tool_calls || 0)
		const why = single(
			ev?.reason
			|| (calls > 0
				? `Checked in after ${calls} tool ${calls === 1 ? 'call' : 'calls'}`
				: 'Agent paused to check in with you')
		)
		const body = summary && summary.toLowerCase() !== why.toLowerCase()
			? `${why} — ${summary}`
			: (summary || why)
		record('watercooler', body)
		watercoolerNotice = `☕ Watercooler: ${why} · Reply to continue or Esc for picker`
		state.notice = watercoolerNotice
	}
	function toggleThink(id) {
		if (!id) return
		const row = state.history.find(m => m.id === id && m.kind === 'thinking')
		if (!row) return
		const nextExpanded = !row.expanded
		row.expanded = nextExpanded
		if (nextExpanded) {
			row._preExpandScroll = Math.max(0, Number(state.scroll) || 0)
			state.pendingFocusThinkId = id
		} else {
			if (typeof row._preExpandScroll === 'number') {
				state.scroll = Math.max(0, row._preExpandScroll)
				delete row._preExpandScroll
			}
			if (state.pendingFocusThinkId === id) state.pendingFocusThinkId = ''
		}
		onChange()
	}
	const FLOAT_POSITIONS = [
		'top-left',
		'top-middle',
		'top-right',
		'right-middle',
		'bottom-right',
		'bottom-middle',
		'bottom-left',
		'left-middle'
	]
	function normalizeFloatPosition(raw) {
		const s = String(raw || '').trim().toLowerCase().replace(/[_\s]+/g, '-')
		if (FLOAT_POSITIONS.includes(s)) return s
		if (s === 'top-center' || s === 'center-top' || s === 'middle-top' || s === 'top') return 'top-middle'
		if (s === 'bottom-center' || s === 'center-bottom' || s === 'middle-bottom' || s === 'bottom') return 'bottom-middle'
		if (s === 'middle-right' || s === 'center-right' || s === 'right-center' || s === 'right') return 'right-middle'
		if (s === 'middle-left' || s === 'center-left' || s === 'left-center' || s === 'left') return 'left-middle'
		return 'top-right'
	}
	function applyTuiWidget(ev) {
		const id = single(ev?.id || newEntryId('tui'))
		const action = String(ev?.action || 'upsert').trim().toLowerCase()
		if (action === 'close' || action === 'remove' || action === 'dismiss') {
			closeTuiWidget(id, false)
			return
		}
		const title = single(ev?.title || 'Widget')
		const lines = Array.isArray(ev?.lines) && ev.lines.length
			? ev.lines.map(l => String(l))
			: ['(empty)']
		const placement = String(ev?.placement || (ev?.position ? 'float' : 'inline')).trim().toLowerCase()
		if (placement === 'float' || placement === 'floating' || placement === 'overlay') {
			const position = normalizeFloatPosition(ev?.position)
			const width = Number.isFinite(Number(ev?.width)) && Number(ev.width) > 0 ? Number(ev.width) : 0
			if (!Array.isArray(state.floatingWidgets)) state.floatingWidgets = []
			const idx = state.floatingWidgets.findIndex(w => w.id === id)
			const item = {id, title, position, lines, width}
			if (idx >= 0) state.floatingWidgets[idx] = item
			else state.floatingWidgets.push(item)
			return
		}
		// Inline TUI app inside the scrollable chat/prompt output — update in place if same id
		const existing = state.history.find(m => m.kind === 'tui_app' && m.id === id)
		if (existing) {
			existing.text = title
			existing.lines = lines
		} else {
			record('tui_app', title, {id, lines})
		}
	}
	function closeTuiWidget(id, notify = true) {
		if (!id) return
		let changed = false
		if (Array.isArray(state.floatingWidgets)) {
			const before = state.floatingWidgets.length
			state.floatingWidgets = state.floatingWidgets.filter(w => w.id !== id)
			if (state.floatingWidgets.length !== before) changed = true
		}
		const beforeH = state.history.length
		state.history = state.history.filter(m => !(m.kind === 'tui_app' && m.id === id))
		if (state.history.length !== beforeH) changed = true
		if (changed && notify) onChange()
	}
	function cycleTuiWidgetPos(id) {
		if (!id || !Array.isArray(state.floatingWidgets)) return
		const w = state.floatingWidgets.find(item => item.id === id)
		if (!w) return
		const idx = FLOAT_POSITIONS.indexOf(normalizeFloatPosition(w.position))
		w.position = FLOAT_POSITIONS[(idx + 1) % FLOAT_POSITIONS.length]
		state.notice = `Moved widget "${w.title}" → ${w.position}`
		onChange()
	}
	function toggleHistoryView(force = null) {
		const next = typeof force === 'boolean' ? force : !state.showAllHistory
		state.showAllHistory = next
		state.scroll = 0
		const hasClears = state.history.some(m => m.kind === 'clear')
		state.notice = next
			? (hasClears ? 'Showing full history (clears marked) · F4 or !history to return' : 'Showing full history · F4 or !history to toggle')
			: (hasClears ? 'Showing cleared view (after last !clear) · F4 or !history for full history' : readyNotice)
		onChange()
	}
	function clearScreenPreservingSession() {
		record('clear', 'Screen cleared', {ts: Date.now()})
		state.showAllHistory = false
		state.scroll = 0
		watercoolerNotice = ''
		state.notice = 'Screen cleared (session memory preserved) · F4 or !history for full history'
		onChange()
	}
	function set(text, at = text.length) {
		state.input = text
		state.cursor = at
	}
	function switchTo(mode) {
		generation++
		if (state.mode === 'chat') savedChat = state.input
		state.mode = mode
		if (modes.includes(mode)) state.selected = modes.indexOf(mode)
		state.choices = []
		state.choiceMeta = []
		state.choiceIndex = -1
		state.loadingOptions = false
		state.scroll = 0
		state.config.promptKind = ''
		if (mode !== 'chat') watercoolerNotice = ''
		state.notice = mode === 'chat' ? (watercoolerNotice || readyNotice) : mode === 'pick' ? readyNotice : ''
		set(mode === 'chat' ? savedChat : (initial[mode] ?? ''))
	}
	async function fetchApi(path, opts = {}) {
		const base = live ? origin() : null
		if (!base) throw new PublicError('Preview mode — connect to a live Hyperia sidecar to edit config.')
		const response = await fetch(base + path, {redirect: 'error', ...opts})
		if (!response.ok) throw new PublicError('Hyperia returned HTTP ' + response.status + '.')
		return response
	}
	async function fetchGhost(path, opts = {}) {
		const response = await fetch(url + path, {redirect: 'error', ...opts})
		if (!response.ok) throw new PublicError('Hyperia returned HTTP ' + response.status + '.')
		return response
	}
	const post = (path, body, signal = timeout(3000)) => fetchGhost(path, {
		method: 'POST', headers: {'content-type': 'application/json'}, body: JSON.stringify(body), signal,
	})
	const postApi = (path, body, signal = timeout(5000)) => fetchApi(path, {
		method: 'POST', headers: {'content-type': 'application/json'}, body: JSON.stringify(body), signal,
	})

	async function check(signal) {
		const id = ++probe
		const dbg = await (await fetchGhost('debug?session_id=' + encodeURIComponent(sid), {signal})).json()
		const {state: status, provider, model} = dbg
		const prov = typeof provider === 'string' ? provider.trim().toLowerCase() : ''
		if (!prov || prov === 'none' || typeof model !== 'string' || !model.trim()) {
			if (id === probe) {
				state.provider = ''
				state.model = 'Unconfigured'
			}
			throw new PublicError('Configure a Hyperia provider and model first (/provider or press C).')
		}
		const cleanModel = single(model).slice(0, 100)
		if (id === probe) {
			state.provider = single(prov).slice(0, 40)
			state.model = cleanModel
			state.endpoint = typeof dbg.endpoint === 'string' ? single(dbg.endpoint).slice(0, 160) : ''
			state.session.v2 = dbg.v2_sessions === true
			if (typeof dbg.unread_mail === 'number' && Number.isFinite(dbg.unread_mail)) {
				state.mail.unread = Math.max(0, Math.floor(dbg.unread_mail))
			}
			readyNotice = warning
		}
		if (prov === 'ollama' && dbg.ollama_reachable === false) {
			if (id === probe) readyNotice = 'Ollama offline · start ollama serve or run /provider'
			throw new PublicError('Ollama isn’t reachable. Start Ollama (`ollama serve`) or run /provider to pick a cloud provider.')
		}
		if (prov === 'ollama' && dbg.model_installed === false && !/cloud$/i.test(cleanModel)) {
			const installed = Array.isArray(dbg.installed_models) ? dbg.installed_models.map(single).filter(Boolean) : []
			const avail = installed.length
				? ' Installed: ' + installed.slice(0, 5).join(', ') + '.'
				: ''
			if (id === probe) readyNotice = `Model '${cleanModel}' not pulled · run /provider (press P to pull or pick another)`
			throw new PublicError(`Model '${cleanModel}' isn’t pulled in Ollama. Run /provider (press P to pull it, or pick an installed/cloud model).${avail}`)
		}
		return status
	}
	function notifyWorkspaceChanged(rawPath) {
		const ws = String(rawPath || '').trim()
		if (!ws) return
		if (typeof onWorkspaceChange === 'function') {
			try { onWorkspaceChange(ws) } catch {}
		}
	}
	function applyGhostChangeDirectory(rawOutput) {
		if (typeof rawOutput !== 'string') return false
		try {
			const parsed = JSON.parse(rawOutput)
			if (!parsed?.ok || typeof parsed.workspace !== 'string' || !parsed.workspace.trim()) return false
			const nextWs = parsed.workspace.trim()
			const nextLbl = single(parsed.label || folderLabel(nextWs))
			state.session.workspace = nextWs
			state.session.workspaceLabel = nextLbl
			if (typeof parsed.session_count === 'number') state.session.count = parsed.session_count
			if (typeof parsed.active_count === 'number') state.session.activeCount = parsed.active_count
			if (Array.isArray(state.session.workspaces)) {
				const norm = p => String(p || '').toLowerCase().replace(/\\/g, '/').replace(/\/+$/, '')
				const targetNorm = norm(nextWs)
				let found = false
				state.session.workspaces = state.session.workspaces.map(w => {
					const match = norm(w?.display_path) === targetNorm
					if (match) found = true
					return {...w, current: match}
				})
				if (!found) {
					state.session.workspaces = [
						{
							id: 'ws_' + Date.now().toString(36),
							label: nextLbl,
							display_path: nextWs,
							pinned: false,
							current: true,
							session_count: Number(state.session.count || 0),
							active_count: Number(state.session.activeCount || 0)
						},
						...state.session.workspaces
					]
				}
			}
			notifyWorkspaceChanged(nextWs)
			void refreshDirectorySummary(nextWs)
			return true
		} catch {
			return false
		}
	}
	function syncWorkspace(rawPath) {
		const ws = String(rawPath || '').trim()
		if (!ws) return
		const norm = p => String(p || '').toLowerCase().replace(/\\/g, '/').replace(/\/+$/, '')
		if (norm(ws) === norm(state.session.workspace)) return
		state.session.workspace = ws
		state.session.workspaceLabel = folderLabel(ws)
		void refreshDirectorySummary(ws)
		onChange()
	}
	async function refreshDirectorySummary(pathOverride = '') {
		const target = String(pathOverride || state.session.workspace || currentWs() || '').trim()
		if (target) {
			state.session.workspace = target
			state.session.workspaceLabel = folderLabel(target)
		}
		if (!live) {
			const count = (state.session.sessions || []).length
			state.session.count = count
			state.session.activeCount = (state.session.sessions || []).filter(s => s.active_turn_id).length
			onChange()
			return
		}
		try {
			const wsRes = await (await fetchGhost('v2/workspaces?current=' + encodeURIComponent(target), {signal: timeout(3000)})).json()
			const workspaces = Array.isArray(wsRes?.workspaces) ? wsRes.workspaces : []
			state.session.workspaces = workspaces
			const cur = workspaces.find(w => w.current) || workspaces[0] || null
			state.session.count = cur ? Number(cur.session_count || 0) : 0
			state.session.activeCount = cur ? Number(cur.active_count || 0) : 0
			if (cur?.display_path) {
				state.session.workspace = cur.display_path
				state.session.workspaceLabel = cur.label || folderLabel(cur.display_path)
			}
			onChange()
		} catch { /* ignore when sidecar offline */ }
	}

	async function switchDirectory(rawPath) {
		const cleanPath = String(rawPath || '').trim()
		if (!cleanPath) return false
		const prevWs = state.session.workspace || ''
		const dirChanged = prevWs.toLowerCase().replace(/\\/g, '/').replace(/\/+$/, '') !==
			cleanPath.toLowerCase().replace(/\\/g, '/').replace(/\/+$/, '')
		state.session.workspace = cleanPath
		state.session.workspaceLabel = folderLabel(cleanPath)
		// If we already have conversation history in a different directory, rotate to a
		// fresh session ID so prior-directory turns stay cleanly filed under their own folder.
		if (dirChanged && state.history.length > 0) {
			sid = 'sess_' + Date.now().toString(36) + '_' + Math.random().toString(36).slice(2, 6)
			state.session.id = sid
			state.session.generation = 0
			state.session.lastSeq = 0
		}
		if (live) {
			try {
				await post('v2/workspaces', {action: 'touch', path: cleanPath})
				await refreshDirectorySummary(cleanPath)
				const activeWs = state.session.workspaces.find(w => w.current)
				if (activeWs?.id) {
					const sRes = await (await fetchGhost('v2/sessions?workspace_id=' + encodeURIComponent(activeWs.id), {signal: timeout(3500)})).json()
					state.session.sessions = Array.isArray(sRes?.sessions) ? sRes.sessions : []
					state.session.count = state.session.sessions.length
				} else {
					state.session.sessions = []
					state.session.count = 0
				}
			} catch (err) {
				state.notice = single(err?.message || 'Could not switch directory.')
				onChange()
				return false
			}
		} else {
			const existing = (state.session.workspaces || []).find(w => w.display_path === cleanPath || w.label === cleanPath)
			if (!existing) {
				state.session.workspaces = [
					{id: 'ws_' + Date.now().toString(36), label: folderLabel(cleanPath), display_path: cleanPath, pinned: false, current: true, session_count: 0, active_count: 0},
					...(state.session.workspaces || []).map(w => ({...w, current: false}))
				]
				state.session.sessions = []
				state.session.count = 0
			} else {
				state.session.workspaces = state.session.workspaces.map(w => ({...w, current: w.id === existing.id}))
				state.session.count = Number(existing.session_count || 0)
			}
		}
		state.session.view = 'sessions'
		state.session.index = 0
		set('')
		state.notice = `Directory: ${state.session.workspaceLabel} (${state.session.count} saved)`
		notifyWorkspaceChanged(state.session.workspace)
		onChange()
		return true
	}

	async function attachSession(targetSid, hydrateHistory = true) {
		if (!live || !targetSid) return null
		try {
			const ws = state.session.workspace || currentWs()
			const res = await fetchGhost('v2/sessions/' + encodeURIComponent(targetSid) + '/attach', {
				method: 'POST',
				headers: {'content-type': 'application/json'},
				body: JSON.stringify(ws ? {workspace: ws} : {}),
				signal: timeout(3000)
			})
			const data = await res.json()
			if (!data?.ok) return null
			sid = targetSid
			state.session.id = sid
			state.session.generation = Number(data.generation || 0)
			state.session.lastSeq = Number(data.last_seq || 0)
			if (data.session?.workspace_path) {
				state.session.workspace = data.session.workspace_path
				state.session.workspaceLabel = folderLabel(data.session.workspace_path)
			}
				notifyWorkspaceChanged(data.session.workspace_path)
			if (hydrateHistory && Array.isArray(data.history) && data.history.length && !state.history.length) {
				for (const item of data.history.slice(-400)) {
					if (item && typeof item.kind === 'string' && typeof item.text === 'string') {
						recordHydrated(item.kind, item.text)
					}
				}
			}
			if (data.running && !active) {
				void resumeStream(sid, state.session.lastSeq)
			}
			void refreshDirectorySummary(state.session.workspace)
			onChange()
			return data
		} catch {
			return null
		}
	}

	async function resumeStream(targetSid, afterSeq = 0) {
		if (!live || active) return
		const job = {abort: new AbortController(), sent: true}
		active = job
		state.busy = true
		state.busyLabel = 'Reconnecting…'
		state.notice = 'Esc stop'
		onChange()
		try {
			const response = await fetchGhost(
				'v2/sessions/' + encodeURIComponent(targetSid) + '/events?after=' + Math.max(0, Number(afterSeq) || 0),
				{signal: job.abort.signal}
			)
			if (!response.headers.get('content-type')?.includes('text/event-stream')) return
			for await (const ev of events(response.body)) {
				if (job !== active || job.abort.signal.aborted) return
				if (ev.type === 'thinking_start') {
					state.busyLabel = 'Thinking…'
					appendThinking('')
				} else if (ev.type === 'thinking_delta') {
					state.busyLabel = 'Thinking…'
					appendThinking(ev.text || '')
				} else if (ev.type === 'thinking_end') {
					endThinking()
					state.busyLabel = 'Answering…'
				} else if (ev.type === 'text_delta') {
					state.busyLabel = ''
					appendAssistantChunk(ev.text || '')
				} else if (ev.type === 'tool_start') {
					endThinking()
					state.busyLabel = 'Running ' + single(ev.name).slice(0, 40) + '…'
					record('tool', single(ev.name).slice(0, 120))
				} else if (ev.type === 'watercooler') {
					handleWatercooler(ev)
				} else if (ev.type === 'tool_result') {
					if (ev.name === 'change_directory') applyGhostChangeDirectory(ev.output)
					const target = safeToolTarget(ev.input)
					if (target) {
						const name = single(ev.name).slice(0, 120)
						for (let i = state.history.length - 1; i >= 0; i--) {
							const row = state.history[i]
							if (row.kind === 'tool' && row.text === name) {
								row.text = `${name} → ${target}`
								break
							}
						}
					}
				} else if (ev.type === 'tool_mount') {
					if (typeof onToolMount === 'function') {
						const name = single(ev.name || 'Widget')
						onToolMount({
							id: String(ev.id || ''),
							name,
							srcdoc: String(ev.srcdoc || ''),
							height: Number(ev.height || 240),
							exposes: Array.isArray(ev.exposes) ? ev.exposes : [],
							permits: Array.isArray(ev.permits) ? ev.permits : [],
							surface: String(ev.surface || 'inline'),
							agent_readable: Boolean(ev.agent_readable)
						})
						const surfaceTag = ev.surface === 'pane' ? ' (pane)' : ev.surface === 'split' ? ' (split)' : ''
						record('info', `Mounted widget: ${name}${surfaceTag}`)
					} else {
						record('info', 'HTML widget available in Hyperia.')
					}
				} else if (ev.type === 'tool_mount_update') {
					if (typeof onToolMountUpdate === 'function') {
						onToolMountUpdate({
							id: String(ev.id || ''),
							version: Number(ev.version || 0),
							data: ev.data ?? {}
						})
					}
				} else if (ev.type === 'tui_block') {
					endThinking()
					record('tui_block', single(ev.title || 'Chart'), {
						chartKind: single(ev.kind || 'sparkline'),
						lines: Array.isArray(ev.lines) ? ev.lines.map(l => String(l)) : []
					})
				} else if (ev.type === 'tui_widget') {
					endThinking()
					applyTuiWidget(ev)
				} else if (ev.type === 'tools_changed') {
					record('info', `🧩 Toolbox updated (gen ${ev.generation || '?'})${ev.summary ? ' · ' + single(ev.summary) : ''}`)
				} else if (ev.type === 'status') {
					state.busyLabel = single(ev.text || 'Working…').slice(0, 80)
				} else if (ev.type === 'error') {
					endThinking()
					record('error', single(ev.message || 'Ghost error.').slice(0, 260))
				} else if (ev.type === 'done') {
					endThinking()
					if (ev.stop_reason === 'error') {
						record('error', single(ev.message || 'Ghost turn ended with an error.').slice(0, 260))
					} else if (ev.stop_reason === 'max_turns') {
						record('info', 'Reached 25 tool turns — send a follow-up to continue or summarize.')
					}
					return
				}
				onChange()
			}
		} catch {
			/* Reconnect aborted or unavailable */
		} finally {
			if (active === job && !job.abort.signal.aborted) finish()
		}
	}

	async function openSessions(returnMode = null) {
		const ret = returnMode ?? (state.mode === 'chat' ? 'chat' : state.mode === 'agent' ? 'agent' : 'pick')
		state.session.returnMode = ret
		state.session.view = 'sessions'
		state.session.index = 0
		switchTo('sessions')
		set('')
		state.session.loading = true
		const curPath = state.session.workspace || currentWs()
		if (curPath) {
			state.session.workspace = curPath
			state.session.workspaceLabel = folderLabel(curPath)
		}
		state.notice = 'Loading workspace sessions…'
		onChange()
		if (!live) {
			const label = state.session.workspaceLabel || 'hyperia'
			state.session.loading = false
			state.session.workspaces = [
				{id: 'ws_demo', label, display_path: curPath || '/workspace/' + label, pinned: true, current: true, session_count: 1, active_count: 0}
			]
			state.session.sessions = [
				{id: sid, workspace_id: 'ws_demo', workspace_path: curPath || '/workspace/' + label, title: 'Current session', active_turn_id: null, message_count: state.history.length}
			]
			state.notice = 'Preview · Enter resume · N new · Tab directories · Esc back'
			onChange()
			return
		}
		const id = generation
		try {
			const wsRes = await (await fetchGhost('v2/workspaces?current=' + encodeURIComponent(curPath), {signal: timeout(3500)})).json()
			if (id !== generation || state.mode !== 'sessions') return
			const workspaces = Array.isArray(wsRes?.workspaces) ? wsRes.workspaces : []
			state.session.workspaces = workspaces
			const activeWs = workspaces.find(w => w.current) || workspaces[0] || null
			const wsQuery = activeWs ? ('?workspace_id=' + encodeURIComponent(activeWs.id)) : ''
			const sRes = await (await fetchGhost('v2/sessions' + wsQuery, {signal: timeout(3500)})).json()
			if (id !== generation || state.mode !== 'sessions') return
			state.session.sessions = Array.isArray(sRes?.sessions) ? sRes.sessions : []
			state.session.count = state.session.sessions.length
			state.session.activeCount = state.session.sessions.filter(s => s.active_turn_id).length
			state.session.index = 0
			state.notice = 'Enter open · N new session · Tab directories · P pin · F forget · Esc back'
		} catch (err) {
			state.notice = single(err?.message || 'Could not load sessions.')
		} finally {
			if (id === generation && state.mode === 'sessions') {
				state.session.loading = false
				onChange()
			}
		}
	}

	async function createNewSession() {
		const ws = state.session.workspace || currentWs()
		if (!live) {
			sid = 'demo-' + Date.now().toString(36)
			state.session.id = sid
			state.history = []
			switchTo('chat')
			state.notice = 'Started new session in ' + (state.session.workspaceLabel || 'current folder') + '.'
			onChange()
			return
		}
		try {
			const res = await (await post('v2/sessions', {workspace: ws})).json()
			if (res?.ok && res.session?.id) {
				sid = res.session.id
				state.session.id = sid
				state.session.generation = Number(res.session.generation || 0)
				state.session.lastSeq = Number(res.session.last_seq || 0)
				state.history = []
				switchTo('chat')
				state.notice = 'Started new session in ' + (state.session.workspaceLabel || 'current folder') + '.'
				onChange()
			}
		} catch (err) {
			state.notice = single(err?.message || 'Could not create session.')
			onChange()
		}
	}

	async function resumeSelectedSession(sess) {
		if (!sess?.id) return
		state.history = []
		if (live) {
			await attachSession(sess.id, true)
		} else {
			sid = sess.id
			state.session.id = sid
		}
		switchTo('chat')
		state.notice = 'Resumed session · ' + single(sess.title || sess.id)
		onChange()
	}

	async function selectWorkspaceInSessions(ws) {
		if (!ws?.display_path) return
		await switchDirectory(ws.display_path)
	}

	async function mutateSelectedWorkspace(action) {
		const list = filteredSessionRows()
		const item = list[state.session.index]
		const targetWs = state.session.view === 'workspaces' ? item : state.session.workspaces.find(w => w.current)
		if (!targetWs?.id) return
		if (live) {
			const act = action === 'pin' ? (targetWs.pinned ? 'unpin' : 'pin') : 'forget'
			try {
				await post('v2/workspaces', {id: targetWs.id, action: act})
				await openSessions(state.session.returnMode)
				state.session.view = 'workspaces'
				onChange()
			} catch (err) {
				state.notice = single(err?.message || 'Workspace action failed.')
				onChange()
			}
		} else {
			if (action === 'pin') targetWs.pinned = !targetWs.pinned
			else state.session.workspaces = state.session.workspaces.filter(w => w.id !== targetWs.id)
			onChange()
		}
	}

	function filteredSessionRows() {
		const q = state.input.trim().toLowerCase()
		if (state.session.view === 'workspaces') {
			return (state.session.workspaces || []).filter(w =>
				!q || String(w.label || '').toLowerCase().includes(q) || String(w.display_path || '').toLowerCase().includes(q)
			)
		}
		return (state.session.sessions || []).filter(s =>
			!q || String(s.title || '').toLowerCase().includes(q) || String(s.workspace_path || '').toLowerCase().includes(q) || String(s.id || '').toLowerCase().includes(q)
		)
	}

	async function connect() {
		if (!live) return
		try {
			await check(timeout(3500))
			if (state.session.v2) void attachSession(sid, true)
		} catch (error) {
			if (probe > 1) return
			if (state.model === 'Checking…') state.model = 'Offline'
			if (readyNotice === warning) {
				readyNotice = error instanceof PublicError ? error.message : 'Cannot reach the Hyperia sidecar.'
			}
			if (!state.busy && ['pick', 'chat'].includes(state.mode)) state.notice = readyNotice
		}
		onChange()
	}

	// ── In-TUI /config, /provider, /hertz, /services helpers ─────────────────
	function buildProviderList() {
		const c = state.config
		const ollamaUp = c.services?.ollama?.running === true || c.keyStatus?.ollama === 'ok'
		const installedCount = c.ollamaInstalledCount || 0
		const list = [{
			id: 'ollama',
			label: 'Ollama (Local & Cloud)',
			kind: 'ollama',
			ready: ollamaUp,
			statusText: ollamaUp
				? (installedCount ? `running · ${installedCount} installed` : 'running · cloud & local')
				: 'not running · ollama.com'
		}]
		const built = Array.isArray(c.n8Built) ? c.n8Built : []
		const seenN8 = new Set()
		// Put built Nemesis8 providers first (including custom ones like opencode2)
		for (const name of built) {
			const low = String(name).toLowerCase()
			if (seenN8.has(low)) continue
			seenN8.add(low)
			list.push({
				id: 'n8:' + name,
				label: formatN8Name(name) + ' (n8)',
				kind: 'n8',
				n8Name: name,
				ready: true,
				statusText: 'built in n8 · run mode'
			})
		}
		// Then list standard Nemesis8 providers that aren't built yet (with install/build guidance)
		for (const std of ['antigravity', 'claude', 'codex', 'grok']) {
			if (seenN8.has(std)) continue
			seenN8.add(std)
			list.push({
				id: 'n8:' + std,
				label: formatN8Name(std) + ' (n8)',
				kind: 'n8',
				n8Name: std,
				ready: false,
				statusText: c.n8Installed ? `not built · n8 build --${std}` : 'install n8 · deepbluedynamics.com/nemesis8'
			})
		}
		c.providerList = list
		const curIdx = list.findIndex(p => p.id === (c.provider || c.savedProvider))
		if (curIdx >= 0) c.providerIndex = curIdx
		else if (c.providerIndex >= list.length) c.providerIndex = 0
	}

	function applyEffortLevelToItem(item, level) {
		if (!item?.base || !Array.isArray(item.levels) || !item.levels.length) return item
		const lvl = item.levels.includes(level) ? level : item.levels[0]
		const cleanTitle = String(item.label || item.base).replace(/\s*\((low|medium|high|xhigh)\)\s*$/i, '')
		return {
			...item,
			id: `${item.base}-${lvl}`,
			label: `${cleanTitle} (${formatLevelTitle(lvl)})`,
			activeLevel: lvl
		}
	}

	function computeProviderModels(provId, filterText = '') {
		const c = state.config
		let raw = []
		if (provId === 'ollama') {
			raw = c.catalog?.providers?.ollama?.models || []
		} else if (provId.startsWith('n8:')) {
			const n8Name = provId.slice(3)
			raw = c.n8ProviderModels?.[n8Name]
				|| N8_FALLBACK_MODELS[n8Name.toLowerCase()]
				|| [{id: 'default', label: 'Provider default (n8 configured)'}]
		}
		const all = Array.isArray(raw)
			? raw.filter(m => typeof m?.id === 'string' && m.id.trim()).map(m => {
				const baseItem = {
					id: single(m.id.trim()),
					label: single(m.label || m.id).trim(),
					installed: m.installed === true || /\(installed\)|\(cloud · installed\)/.test(String(m.label || '')),
					cloud: m.cloud === true || /\(cloud/.test(String(m.label || '')) || /cloud$/i.test(String(m.id || '')),
					base: typeof m.base === 'string' ? single(m.base) : '',
					levels: Array.isArray(m.levels) ? m.levels.map(single) : null
				}
				return baseItem.base && baseItem.levels ? applyEffortLevelToItem(baseItem, c.effortLevel || 'low') : baseItem
			})
			: []
		const q = filterText.trim().toLowerCase()
		const filtered = q
			? all.filter(m => m.id.toLowerCase().includes(q) || m.label.toLowerCase().includes(q))
			: all
		c.models = filtered
		if (c.modelIndex >= filtered.length) c.modelIndex = Math.max(0, filtered.length - 1)
		if (!q && provId === c.savedProvider && c.savedModel) {
			const idx = filtered.findIndex(m => m.id === c.savedModel || (m.base && c.savedModel.startsWith(m.base + '-')))
			if (idx >= 0) c.modelIndex = idx
		}
	}

	function selectConfigProvider(provId, openModels = true) {
		const c = state.config
		if (!c.providerList.length) buildProviderList()
		const idx = c.providerList.findIndex(p => p.id === provId)
		const found = idx >= 0 ? c.providerList[idx] : null
		if (!found) return
		c.providerIndex = idx
		c.provider = found.id
		c.promptKind = ''
		c.modelIndex = 0
		if (openModels) c.providerStep = 'models'
		set('')
		// Infer effort level from saved model if switching to saved provider
		if (found.id === c.savedProvider && c.savedModel) {
			const m = /-(low|medium|high|xhigh)$/i.exec(c.savedModel)
			if (m) c.effortLevel = m[1].toLowerCase()
		}
		computeProviderModels(found.id, '')
		updateProviderNotice()
		onChange()
	}

	function cycleEffortLevel() {
		const c = state.config
		const item = c.models[c.modelIndex]
		const levels = item?.levels?.length ? item.levels : ['low', 'medium', 'high', 'xhigh']
		const cur = levels.indexOf(c.effortLevel)
		c.effortLevel = levels[(cur + 1) % levels.length]
		computeProviderModels(c.provider, state.input)
		updateProviderNotice()
		onChange()
	}

	async function runProviderTerminalAction() {
		const c = state.config
		const provEntry = c.providerList.find(p => p.id === c.provider)
		if (c.provider === 'ollama') {
			const chosen = state.input.trim() || c.models[c.modelIndex]?.id || 'qwen3:8b'
			if (!provEntry?.ready) {
				state.notice = 'Install Ollama from https://ollama.com/download then run `ollama serve`.'
				onChange()
				return
			}
			const cmd = `ollama pull ${chosen}`
			try {
				const res = await open('run_command', cmd, live)
				state.notice = single(res || `Opened terminal to run: ${cmd}`)
			} catch (err) {
				state.notice = `Run in terminal: ${cmd}`
			}
			onChange()
			return
		}
		if (c.provider.startsWith('n8:')) {
			const n8Name = c.provider.slice(3)
			if (!c.n8Installed) {
				state.notice = 'Install Nemesis8 from https://deepbluedynamics.com/nemesis8 first.'
				onChange()
				return
			}
			const cmd = `n8 build --${n8Name}`
			try {
				const res = await open('run_command', cmd, live)
				state.notice = single(res || `Opened terminal to run: ${cmd}`)
			} catch {
				state.notice = `Run in terminal: ${cmd}`
			}
			onChange()
		}
	}

	function updateProviderNotice() {
		if (state.mode !== 'provider') return
		const c = state.config
		if (c.promptKind === 'port') {
			state.notice = `Enter Ollama port (current ${c.ollamaPort}) · Enter save · Esc cancel`
			return
		}
		if (c.loading) {
			state.notice = 'Loading Ghost providers & models…'
			return
		}
		if (c.providerStep === 'providers') {
			state.notice = '↑↓ select Ghost provider · Enter open · Esc back'
			return
		}
		const provEntry = c.providerList.find(p => p.id === c.provider)
		if (c.provider === 'ollama') {
			if (!provEntry?.ready) {
				state.notice = 'Ollama not detected — install from https://ollama.com/download and start `ollama serve`.'
				return
			}
			const chosen = state.input.trim() || c.models[c.modelIndex]?.id || ''
			const selEntry = c.models.find(m => m.id === chosen)
			if (chosen && selEntry && selEntry.cloud) {
				state.notice = 'Ollama Cloud model — ready to use (auto-pulls manifest if needed) · Enter save'
				return
			}
			if (chosen && selEntry && !selEntry.installed) {
				state.notice = `Not pulled locally — press P to run \`ollama pull ${chosen}\` in a terminal, or pick an installed/cloud model`
				return
			}
			state.notice = ''
			return
		}
		if (c.provider.startsWith('n8:')) {
			const n8Name = c.provider.slice(3)
			if (!c.n8Installed) {
				state.notice = 'Nemesis8 (n8) is not installed — get it at https://deepbluedynamics.com/nemesis8'
				return
			}
			if (!provEntry?.ready) {
				state.notice = `Not built in n8 yet — press B to run \`n8 build --${n8Name}\` in a terminal`
				return
			}
			const sel = c.models[c.modelIndex]
			const dangerNote = c.n8Danger ? '--danger ON' : '--danger OFF (safe)'
			state.notice = sel?.levels?.length
				? `n8 (${dangerNote}) · L level (${c.effortLevel}) · D toggle --danger · Enter save`
				: `n8 (${dangerNote}) · D toggle --danger · Enter save`
			return
		}
		state.notice = ''
	}

	async function openConfigHub(returnMode = state.mode === 'chat' ? 'chat' : 'pick') {
		state.config.returnMode = returnMode
		state.config.hubReturnMode = returnMode
		state.config.selected = 0
		switchTo('config')
		onChange()
		if (!live) return
		const id = generation
		try {
			const [cfgRes, svcRes, hzRes] = await Promise.all([
				fetchApi('/api/agent/config', {signal: timeout(3000)}).then(r => r.json()).catch(() => null),
				fetchApi('/api/agent/services', {signal: timeout(3500)}).then(r => r.json()).catch(() => null),
				fetchApi('/api/radio/setup', {signal: timeout(3000)}).then(r => r.json()).catch(() => null)
			])
			if (id !== generation) return
			if (cfgRes) {
				state.config.savedProvider = String(cfgRes.provider || '')
				state.config.savedModel = String(cfgRes.model || '')
				state.config.keys = cfgRes.keys || {}
				state.config.n8Danger = cfgRes.n8_danger === true
				state.config.n8Workspace = String(cfgRes.n8_workspace || '')
				state.config.modelSettingsMap = (cfgRes.model_settings && typeof cfgRes.model_settings === 'object') ? cfgRes.model_settings : {}
				const port = cfgRes?.services?.ollama?.port
				if (port) state.config.ollamaPort = Number(port) || 11434
			}
			if (svcRes) state.config.services = svcRes.services || null
			if (hzRes) state.config.hertz = hzRes
			onChange()
		} catch {}
	}

	async function openProviderConfig(preselectProvider = '', returnMode = null) {
		state.config.returnMode = returnMode ?? (state.mode === 'config' ? 'config' : state.mode === 'chat' ? 'chat' : 'pick')
		switchTo('provider')
		state.config.loading = true
		state.config.promptKind = ''
		state.config.providerStep = preselectProvider ? 'models' : 'providers'
		if (preselectProvider) {
			const norm = preselectProvider === 'gemini' ? 'n8:antigravity' : preselectProvider
			state.config.provider = norm
		}
		buildProviderList()
		updateProviderNotice()
		onChange()
		if (!live) {
			state.config.loading = false
			state.config.n8Installed = true
			state.config.n8Built = ['antigravity', 'codex', 'grok']
			state.config.n8ProviderModels = N8_FALLBACK_MODELS
			state.config.services = {ollama: {running: true, container: 'daemon'}}
			state.config.ollamaInstalledCount = 2
			state.config.catalog = {
				providers: {
					ollama: {
						models: [
							{id: 'qwen3:8b', label: 'qwen3:8b (installed)', installed: true, cloud: false},
							{id: 'gemma4:12b', label: 'gemma4:12b (installed)', installed: true, cloud: false},
							{id: 'gemma4:31b-cloud', label: 'gemma4:31b-cloud (cloud · verified)', installed: false, cloud: true, verified_cloud: true},
							{id: 'glm-5.3-flash:cloud', label: 'glm-5.3-flash:cloud (cloud · verified)', installed: false, cloud: true, verified_cloud: true},
							{id: 'nemotron-3-super:cloud', label: 'nemotron-3-super:cloud (cloud · verified)', installed: false, cloud: true, verified_cloud: true},
							{id: 'nemotron-3-ultra:cloud', label: 'nemotron-3-ultra:cloud (cloud · verified)', installed: false, cloud: true, verified_cloud: true}
						]
					}
				}
			}
			buildProviderList()
			if (preselectProvider) computeProviderModels(state.config.provider, '')
			updateProviderNotice()
			onChange()
			return
		}
		const id = generation
		try {
			const [cfgRes, modelsRes, svcRes, n8Res] = await Promise.all([
				fetchApi('/api/agent/config', {signal: timeout(3500)}).then(r => r.json()).catch(() => null),
				fetchApi('/api/agent/models', {signal: timeout(8000)}).then(r => r.json()).catch(() => null),
				fetchApi('/api/agent/services', {signal: timeout(3500)}).then(r => r.json()).catch(() => null),
				fetchApi('/api/n8/providers', {signal: timeout(3500)}).then(r => r.json()).catch(() => null)
			])
			if (id !== generation || state.mode !== 'provider') return
			if (cfgRes) {
				state.config.savedProvider = String(cfgRes.provider || '')
				state.config.savedModel = String(cfgRes.model || '')
				state.config.keys = cfgRes.keys || {}
				state.config.n8Danger = cfgRes.n8_danger === true
				state.config.n8Workspace = String(cfgRes.n8_workspace || '')
				state.config.modelSettingsMap = (cfgRes.model_settings && typeof cfgRes.model_settings === 'object') ? cfgRes.model_settings : {}
				const port = cfgRes?.services?.ollama?.port
				if (port) state.config.ollamaPort = Number(port) || 11434
				if (!preselectProvider && cfgRes.provider) {
					state.config.provider = cfgRes.provider
				}
			}
			if (modelsRes) {
				state.config.catalog = modelsRes
				const olModels = modelsRes?.providers?.ollama?.models || []
				state.config.ollamaInstalledCount = olModels.filter(m => m?.installed === true || /\(installed\)|\(cloud · installed\)/.test(String(m?.label || ''))).length
			}
			if (svcRes?.services) {
				state.config.services = svcRes.services
				state.config.keyStatus = {...state.config.keyStatus, ollama: svcRes.services.ollama?.running ? 'ok' : 'none'}
			}
			if (n8Res) {
				state.config.n8Installed = n8Res.installed === true
				state.config.n8Built = Array.isArray(n8Res.providers) ? n8Res.providers : []
				state.config.n8ProviderModels = n8Res.provider_models && typeof n8Res.provider_models === 'object' ? n8Res.provider_models : {}
			}
			buildProviderList()
			if (state.config.providerStep === 'models' && state.config.provider) {
				computeProviderModels(state.config.provider, state.input)
			}
		} catch (err) {
			state.notice = single(err?.message || 'Could not load Ghost provider catalog.')
		} finally {
			if (id === generation && state.mode === 'provider') {
				state.config.loading = false
				updateProviderNotice()
				onChange()
			}
		}
	}

	async function toggleN8Danger() {
		const next = !state.config.n8Danger
		state.config.n8Danger = next
		state.notice = next
			? 'Nemesis8 --danger enabled for Ghost runs.'
			: 'Nemesis8 --danger disabled (safe default).'
		onChange()
		if (!live) return
		try {
			const r = await (await postApi('/api/agent/config', {n8_danger: next})).json()
			if (!r.ok) throw new PublicError(r.error || 'Could not save n8 --danger setting.')
		} catch (err) {
			state.config.n8Danger = !next
			state.notice = single(err?.message || 'Could not save n8 --danger setting.')
		}
		onChange()
	}

	async function saveProviderChoice(explicitModel = '') {
		const c = state.config
		const prov = c.provider || 'ollama'
		if (c.promptKind === 'apikey') {
			const keyVal = state.input.trim()
			c.promptKind = ''
			set('')
			if (!keyVal) { updateProviderNotice(); onChange(); return }
			state.busy = true
			state.notice = keyVal === '-' ? `Clearing ${prov} API key…` : `Saving ${prov} API key…`
			onChange()
			try {
				if (live) {
					const r = await (await postApi('/api/agent/config', {provider: prov, keys: {[prov]: keyVal}})).json()
					if (!r.ok) throw new PublicError(r.error || 'Could not save API key.')
				}
				c.keys = {...c.keys, [prov]: keyVal !== '-'}
				state.notice = keyVal === '-' ? `Cleared ${prov} API key.` : `Saved ${prov} API key. Refreshing models…`
				state.busy = false
				onChange()
				if (live) void openProviderConfig(prov, c.returnMode)
				return
			} catch (err) {
				state.notice = single(err?.message || 'Failed to save API key.')
			} finally {
				state.busy = false
				onChange()
			}
			return
		}
		if (c.promptKind === 'port') {
			const port = parseInt(state.input.trim(), 10)
			c.promptKind = ''
			set('')
			if (!port || port < 1 || port > 65535) {
				state.notice = 'Enter a valid TCP port (1–65535).'
				onChange()
				return
			}
			state.busy = true
			state.notice = `Saving Ollama port ${port}…`
			onChange()
			try {
				if (live) {
					const r = await (await postApi('/api/agent/config', {services: {ollama: {port}}})).json()
					if (!r.ok) throw new PublicError(r.error || 'Could not save port.')
				}
				c.ollamaPort = port
				state.notice = `Saved Ollama port ${port}.`
			} catch (err) {
				state.notice = single(err?.message || 'Failed to save port.')
			} finally {
				state.busy = false
				onChange()
			}
			return
		}

		const typed = state.input.trim()
		const picked = explicitModel || c.models[c.modelIndex]?.id || typed
		if (!picked) {
			state.notice = 'Select a model or type a model ID first.'
			onChange()
			return
		}
		state.busy = true
		state.notice = `Saving ${prov} / ${picked}…`
		onChange()
		try {
			if (live) {
				const body = {provider: prov, model: picked}
				const r = await (await postApi('/api/agent/config', body)).json()
				if (!r.ok) throw new PublicError(r.error || 'Could not save provider config.')
			}
			c.savedProvider = prov
			c.savedModel = picked
			state.provider = prov
			state.model = picked
			const back = c.returnMode === 'chat' ? 'chat' : 'pick'
			switchTo(back)
			state.notice = `Saved ${prov} / ${picked}.`
			if (back === 'chat') record('info', `Switched Hyperia to ${prov} / ${picked}.`)
			if (live) void connect()
		} catch (err) {
			state.notice = single(err?.message || 'Could not save provider config.')
		} finally {
			state.busy = false
			onChange()
		}
	}

	async function openHertzConfig(returnMode = null) {
		state.config.returnMode = returnMode ?? (state.mode === 'config' ? 'config' : state.mode === 'chat' ? 'chat' : 'pick')
		switchTo('hertz')
		state.config.loading = true
		state.config.promptKind = ''
		state.notice = 'Loading Hertz / Radio Pi setup…'
		onChange()
		if (!live) {
			state.config.loading = false
			state.config.hertz = {has_token: false, bind_active: '127.0.0.1', bind_configured: '127.0.0.1', port: 9800, lan_ip: '192.168.1.10', hertz_url: ''}
			state.notice = 'Preview mode · M mint token · B toggle bind · U set Hertz URL'
			onChange()
			return
		}
		const id = generation
		try {
			const d = await (await fetchApi('/api/radio/setup', {signal: timeout(3500)})).json()
			if (id !== generation || state.mode !== 'hertz') return
			state.config.hertz = d
			state.notice = d.needs_restart
				? `Restart Hyperia to listen on ${d.bind_configured} · M mint · R rotate · B toggle bind`
				: 'M mint radio token · R rotate · B toggle bind · U set Hertz URL'
		} catch (err) {
			state.notice = single(err?.message || 'Radio setup unavailable (rebuild sidecar).')
		} finally {
			if (id === generation && state.mode === 'hertz') {
				state.config.loading = false
				onChange()
			}
		}
	}

	async function runHertzAction(action) {
		const c = state.config
		if (action === 'hertz_url') {
			c.promptKind = 'hertz_url'
			set(c.hertz?.hertz_url || '')
			state.notice = 'Enter Pi Hertz URL (e.g. http://192.168.1.50:8770) · Enter save · Esc cancel'
			onChange()
			return
		}
		if (action === 'hertz_save_url') {
			const val = state.input.trim()
			c.promptKind = ''
			set('')
			state.busy = true
			state.notice = 'Saving Hertz URL…'
			onChange()
			try {
				if (live) {
					const r = await (await postApi('/api/radio/setup/config', {hertz_url: val})).json()
					if (!r.ok) throw new PublicError(r.error || 'Could not save Hertz URL.')
				}
				if (c.hertz) c.hertz = {...c.hertz, hertz_url: val}
				state.notice = val ? `Saved Hertz URL: ${val}` : 'Cleared Hertz URL.'
			} catch (err) {
				state.notice = single(err?.message || 'Save failed.')
			} finally {
				state.busy = false
				onChange()
			}
			return
		}
		if (action === 'hertz_bind') {
			const cur = c.hertz?.bind_configured || c.hertz?.bind_active || '127.0.0.1'
			const next = cur === '0.0.0.0' ? '127.0.0.1' : '0.0.0.0'
			state.busy = true
			state.notice = `Setting sidecar bind to ${next}…`
			onChange()
			try {
				if (live) {
					const d = await (await postApi('/api/radio/setup/config', {bind: next})).json()
					if (!d.ok) throw new PublicError(d.error || 'Could not update bind.')
					c.hertz = {...(c.hertz || {}), bind_configured: d.bind_configured, needs_restart: d.needs_restart}
					state.notice = d.needs_restart
						? `Saved bind ${d.bind_configured}. Restart Hyperia to apply.`
						: `Saved bind ${d.bind_configured}.`
				} else {
					c.hertz = {...(c.hertz || {}), bind_configured: next, needs_restart: true}
					state.notice = `Preview · bind set to ${next}.`
				}
			} catch (err) {
				state.notice = single(err?.message || 'Could not update bind.')
			} finally {
				state.busy = false
				onChange()
			}
			return
		}
		if (action === 'hertz_copy_token' || action === 'hertz_copy_env') {
			const extractToken = snip => {
				const m = String(snip || '').match(/^HYPERIA(?:_AGENT)?_TOKEN=(.+)$/m)
				return m ? m[1].trim() : ''
			}
			const payload = action === 'hertz_copy_token'
				? String(c.hertzToken || extractToken(c.hertzSnippet) || '').trim()
				: String(c.hertzSnippet || '').trim()
			if (!payload) {
				state.notice = 'Mint a radio token first (press M).'
				onChange()
				return
			}
			try {
				if (typeof copyText === 'function') {
					await copyText(payload)
				} else if (typeof navigator !== 'undefined' && navigator?.clipboard?.writeText) {
					await navigator.clipboard.writeText(payload)
				} else {
					throw new Error('Clipboard unavailable in this terminal')
				}
				state.notice = action === 'hertz_copy_token'
					? `Copied full radio token (${payload.length} chars) to clipboard.`
					: 'Copied full Pi .env snippet to clipboard.'
			} catch (err) {
				state.notice = single(err?.message || 'Clipboard copy failed — select text manually.')
			}
			onChange()
			return
		}
		if (action === 'hertz_mint' || action === 'hertz_rotate') {
			const rotate = action === 'hertz_rotate'
			state.busy = true
			state.notice = rotate ? 'Rotating radio-scoped token…' : 'Minting radio-scoped token…'
			onChange()
			try {
				if (live) {
					const d = await (await postApi('/api/radio/setup/token', {rotate})).json()
					if (!d.ok) throw new PublicError(d.error || 'Token provisioning failed.')
					c.hertzSnippet = String(d.env_snippet || '')
					const mTok = c.hertzSnippet.match(/^HYPERIA(?:_AGENT)?_TOKEN=(.+)$/m)
					c.hertzToken = String(d.token || (mTok ? mTok[1].trim() : '') || '')
					c.hertzSsh = String(d.ssh_tunnel_cmd || '')
					c.hertz = {...(c.hertz || {}), has_token: true, token_scope: d.scope || 'radio'}
					state.notice = `${rotate ? 'Rotated' : 'Minted'} (${d.scope || 'radio'} scope). Press C to copy token or E to copy .env.`
				} else {
					c.hertzToken = 'hyp_agent_preview'
					c.hertzSnippet = 'HYPERIA_URL=http://192.168.1.10:9800\nHYPERIA_AGENT_TOKEN=hyp_agent_preview'
					c.hertzSsh = 'ssh -N -R 9800:127.0.0.1:9800 pi@192.168.1.50'
					state.notice = 'Preview · radio snippet generated. Press C to copy token or E to copy .env.'
				}
			} catch (err) {
				state.notice = single(err?.message || 'Token provisioning failed.')
			} finally {
				state.busy = false
				onChange()
			}
		}
	}

	const SERVICE_ORDER = ['nemesis8', 'ollama', 'ollaya', 'grubcrawler', 'ferricula']
	const OLLAYA_MODES = ['off', 'offline_router', 'fast_path']
	const FERRICULA_MODES = ['off', 'talk_only', 'read_only', 'read_write']

	async function openServicesConfig(returnMode = null, focusId = '') {
		state.config.returnMode = returnMode ?? (state.mode === 'config' ? 'config' : state.mode === 'chat' ? 'chat' : 'pick')
		state.config.serviceEditId = ''
		if (focusId) {
			const idx = SERVICE_ORDER.indexOf(focusId)
			if (idx >= 0) state.config.serviceIndex = idx
		}
		switchTo('services')
		state.config.loading = true
		state.notice = 'Checking local services…'
		onChange()
		if (!live) {
			state.config.loading = false
			state.config.services = {
				nemesis8: {running: true, binary: true, mcp: true, containers: ['n8-merry-eel'], url: 'http://127.0.0.1:9801'},
				ollama: {running: true, port: 11434, url: 'http://127.0.0.1:11434', container: 'daemon'},
				ollaya: {running: false, configured: false, url: '', mode: 'offline_router'},
				grubcrawler: {running: false, configured: false, url: '', active_backend: 'internal_http_webpane'},
				ferricula: {running: false, configured: false, target: 'steve', url: '', mode: 'off', has_token: false}
			}
			state.notice = 'Preview · ↑↓ select · E edit · M mode · R refresh · Esc back'
			onChange()
			return
		}
		const id = generation
		try {
			const s = await (await fetchApi('/api/agent/services', {signal: timeout(4000)})).json()
			if (id !== generation || state.mode !== 'services') return
			state.config.services = s.services || {}
			state.notice = '↑↓ select · Enter/E edit URL/port · M cycle mode · R refresh · Esc back'
		} catch (err) {
			state.notice = single(err?.message || 'Could not query local services.')
		} finally {
			if (id === generation && state.mode === 'services') {
				state.config.loading = false
				onChange()
			}
		}
	}

	async function refreshServicesInPlace() {
		if (!live) {
			state.config.services = state.config.services || {
				nemesis8: {running: true, binary: true, mcp: true, containers: ['n8-merry-eel'], url: 'http://127.0.0.1:9801'},
				ollama: {running: true, port: 11434, url: 'http://127.0.0.1:11434', container: 'daemon'},
				ollaya: {running: false, configured: false, url: '', mode: 'offline_router'},
				grubcrawler: {running: false, configured: false, url: '', active_backend: 'internal_http_webpane'},
				ferricula: {running: false, configured: false, target: 'steve', url: '', mode: 'off', has_token: false}
			}
			onChange()
			return
		}
		try {
			const s = await (await fetchApi('/api/agent/services', {signal: timeout(4000)})).json()
			state.config.services = s.services || {}
		} catch (err) {
			state.notice = single(err?.message || 'Could not query local services.')
		}
		onChange()
	}

	function serviceRowAtCursor() {
		if (state.mode === 'config') {
			const rows = buildConfigRows(state)
			const r = rows[Math.max(0, Math.min(rows.length - 1, state.config.selected || 0))]
			if (!r) return ''
			if (r.kind === 'service') return r.id
			if (r.kind === 'svc_field') return r.service
			return ''
		}
		const rows = buildServiceAccordionRows(state.config)
		const r = rows[Math.max(0, Math.min(rows.length - 1, state.config.serviceIndex || 0))]
		if (!r) return SERVICE_ORDER[state.config.serviceIndex || 0] || 'nemesis8'
		return r.kind === 'svc_field' ? r.service : r.id
	}

	function startEditServiceField(serviceId, field = 'url') {
		const sv = state.config.services || {}
		if (serviceId === 'nemesis8') {
			state.notice = 'Nemesis8 runs via `n8 serve --background` on :9801 (or toggle --danger above).'
			onChange()
			return
		}
		if (field === 'mode') {
			return cycleServiceMode(serviceId)
		}
		if (field === 'token' || serviceId === 'ferricula_token') {
			state.config.serviceExpanded = 'ferricula'
			state.config.serviceEditId = 'ferricula_token'
			set('')
			state.notice = 'Paste Ferricula / Steve operator token (masked · OS keyring; "-" to clear) — Enter save · Esc cancel'
			onChange()
			return
		}
		state.config.serviceEditId = serviceId
		if (serviceId === 'ollama') {
			set(String(sv.ollama?.port || state.config.ollamaPort || 11434))
			state.notice = 'Ollama port (e.g. 11434) — Enter save · Esc cancel'
		} else if (serviceId === 'ollaya') {
			set(String(sv.ollaya?.url || 'http://127.0.0.1:11435'))
			state.notice = 'Ollaya URL (empty to clear) — Enter save · Esc cancel'
		} else if (serviceId === 'grubcrawler') {
			set(String(sv.grubcrawler?.url || sv.grub?.url || 'http://127.0.0.1:8090'))
			state.notice = 'Grub Crawler URL (empty = internal WebPane/HTTP) — Enter save · Esc cancel'
		} else if (serviceId === 'ferricula') {
			set(String(sv.ferricula?.url || 'http://127.0.0.1:18875'))
			state.notice = 'Ferricula / Steve URL (empty to clear) — Enter save · Esc cancel'
		}
		onChange()
	}

	function toggleServiceExpanded(serviceId) {
		if (serviceId === 'nemesis8') {
			state.notice = 'Nemesis8 runs via `n8 serve --background` on :9801 (toggle --danger above).'
			onChange()
			return
		}
		state.config.serviceEditId = ''
		set('')
		const opening = state.config.serviceExpanded !== serviceId
		state.config.serviceExpanded = opening ? serviceId : ''
		if (state.mode === 'config') {
			state.config.servicesOpen = true
			const rows = buildConfigRows(state)
			const idx = opening
				? rows.findIndex(r => r.kind === 'svc_field' && r.service === serviceId)
				: rows.findIndex(r => r.kind === 'service' && r.id === serviceId)
			if (idx >= 0) state.config.selected = idx
		} else if (state.mode === 'services') {
			const rows = buildServiceAccordionRows(state.config)
			const idx = opening
				? rows.findIndex(r => r.kind === 'svc_field' && r.service === serviceId)
				: rows.findIndex(r => r.kind === 'service' && r.id === serviceId)
			if (idx >= 0) state.config.serviceIndex = idx
		}
		state.notice = opening
			? `Expanded ${serviceId} — ↑↓ field · Enter edit/cycle · ← collapse`
			: `Collapsed ${serviceId}.`
		onChange()
	}

	function startEditSelectedService() {
		const id = serviceRowAtCursor() || 'nemesis8'
		startEditServiceField(id, id === 'ollama' ? 'port' : 'url')
	}

	function startEditFerriculaToken() {
		state.config.servicesOpen = true
		state.config.serviceExpanded = 'ferricula'
		if (state.mode === 'config') {
			const rows = buildConfigRows(state)
			const idx = rows.findIndex(r => r.kind === 'svc_field' && r.service === 'ferricula' && r.field === 'token')
			if (idx >= 0) state.config.selected = idx
		} else if (state.mode === 'services') {
			const rows = buildServiceAccordionRows(state.config)
			const idx = rows.findIndex(r => r.kind === 'svc_field' && r.service === 'ferricula' && r.field === 'token')
			if (idx >= 0) state.config.serviceIndex = idx
		}
		startEditServiceField('ferricula', 'token')
	}

	async function saveServiceEdit() {
		const id = state.config.serviceEditId
		if (!id) return
		const val = state.input.trim()
		let payload = null
		if (id === 'ollama') {
			const port = Number(val)
			if (!Number.isInteger(port) || port < 1 || port > 65535) {
				state.notice = 'Enter a port between 1 and 65535.'
				onChange()
				return
			}
			state.config.ollamaPort = port
			payload = {services: {ollama: {port}}}
		} else if (id === 'ollaya') {
			payload = {services: {ollaya: {url: val}}}
		} else if (id === 'grubcrawler') {
			payload = {services: {grubcrawler: {url: val}}}
		} else if (id === 'ferricula') {
			payload = {ferricula: {url: val}}
		} else if (id === 'ferricula_token') {
			if (!val) {
				state.config.serviceEditId = ''
				set('')
				state.notice = 'Cancelled (empty token).'
				return onChange()
			}
			payload = {ferricula: {token: val}}
		}
		state.config.serviceEditId = ''
		set('')
		if (!payload) return onChange()
		if (live) {
			try {
				await postApi('/api/agent/config', payload)
				await refreshServicesInPlace()
				state.notice = id === 'ferricula_token'
					? (val === '-' ? 'Cleared Ferricula / Steve operator token.' : 'Saved Ferricula / Steve operator token (OS keyring).')
					: `Saved ${id} configuration.`
			} catch (err) {
				state.notice = single(err?.message || `Failed saving ${id}.`)
			}
		} else {
			if (!state.config.services) state.config.services = {}
			if (id === 'ollama') state.config.services.ollama = {...(state.config.services.ollama || {}), port: Number(val)}
			else if (id === 'ferricula_token') state.config.services.ferricula = {...(state.config.services.ferricula || {}), has_token: val !== '-'}
			else state.config.services[id] = {...(state.config.services[id] || {}), url: val, configured: Boolean(val)}
			state.notice = `Saved ${id} (preview).`
		}
		onChange()
	}

	async function cycleServiceMode(id) {
		const sv = state.config.services || {}
		if (id === 'ollaya') {
			const cur = sv.ollaya?.mode || 'offline_router'
			const next = OLLAYA_MODES[(OLLAYA_MODES.indexOf(cur) + 1) % OLLAYA_MODES.length]
			if (!state.config.services) state.config.services = {}
			state.config.services.ollaya = {...(sv.ollaya || {}), mode: next}
			if (live) {
				try { await postApi('/api/agent/config', {services: {ollaya: {mode: next}}}) } catch {}
			}
			state.notice = `Ollaya mode → ${next}`
			onChange()
			return
		}
		if (id === 'ferricula') {
			const cur = sv.ferricula?.mode || 'off'
			const next = FERRICULA_MODES[(FERRICULA_MODES.indexOf(cur) + 1) % FERRICULA_MODES.length]
			if (!state.config.services) state.config.services = {}
			state.config.services.ferricula = {...(sv.ferricula || {}), mode: next}
			if (live) {
				try { await postApi('/api/agent/config', {ferricula: {mode: next}}) } catch {}
			}
			state.notice = `Ferricula / Steve mode → ${next}`
			onChange()
			return
		}
		state.notice = 'Mode cycling applies to Ollaya and Ferricula / Steve.'
		onChange()
	}

	async function cycleSelectedServiceMode() {
		const id = serviceRowAtCursor()
		return cycleServiceMode(id)
	}
	// ── Phase 2: Local Web Archive (!save, !crawl, !find, ★ Bookmarks) ──────
	function tzOffsetMins() {
		try { return -new Date().getTimezoneOffset() } catch { return 0 }
	}
	// ── Phase 5: Directory-Scoped Evolving Toolbox & Ollaya Offline Dispatch ─
	function toolboxAppsList() {
		const tb = state.toolbox?.data || {}
		return [...(tb.apps || []), ...(tb.global_apps || [])]
	}
	async function refreshToolbox() {
		state.toolbox.loading = true
		state.toolbox.error = ''
		onChange()
		if (!live) {
			state.toolbox.loading = false
			state.toolbox.data = {workspace_id: currentWs() || 'preview', generation: 0, functions: [], apps: [], global_functions: [], global_apps: [], evolve_worker_available: false}
			state.notice = 'Preview · R refresh · Esc back'
			onChange()
			return
		}
		try {
			const ws = encodeURIComponent(currentWs())
			const res = await fetchApi(`/api/toolbox?workspace=${ws}`, {signal: timeout(4000)})
			const json = await res.json()
			state.toolbox.data = json.toolbox || null
			state.toolbox.index = 0
			state.notice = '↑↓ select app · Enter launch · X export MCP · R refresh · Esc back'
		} catch (err) {
			state.toolbox.error = single(err?.message || 'Could not load directory toolbox.')
		} finally {
			state.toolbox.loading = false
			onChange()
		}
	}
	async function openToolbox(returnMode = 'chat') {
		state.toolbox.returnMode = returnMode || 'chat'
		switchTo('toolbox')
		await refreshToolbox()
	}
	async function exportToolboxMcp() {
		if (!live) {
			state.notice = 'Export Project MCP requires a live sidecar.'
			return onChange()
		}
		try {
			const res = await (await postApi('/api/toolbox/export-mcp', {workspace: currentWs()}, timeout(5000))).json()
			state.notice = res?.manifest_path ? `Exported Project MCP → ${res.manifest_path}` : 'Exported Project MCP descriptor.'
		} catch (err) {
			state.notice = single(err?.message || 'Failed exporting Project MCP.')
		}
		onChange()
	}
	async function dispatchOllayaApp(utterance = '', explicitAppId = '') {
		if (!live) {
			record('info', 'Ollaya offline app dispatch requires a live sidecar.')
			return onChange()
		}
		try {
			const res = await (await postApi('/api/toolbox/ollaya-dispatch', {
				workspace: currentWs(),
				utterance: String(utterance || '').trim(),
				app_id: String(explicitAppId || '').trim() || undefined
			}, timeout(8000))).json()
			if (!res?.matched || !res.app) {
				const why = single(res?.reason || 'No saved workspace app matched.')
				if (state.mode === 'toolbox') state.notice = why
				else record('info', `Ollaya (${res?.backend || 'router'}): ${why}`)
				return onChange()
			}
			const app = res.app
			if (state.mode === 'toolbox') switchTo('chat')
			if (app.kind === 'tui_float' || app.kind === 'tui_inline' || app.kind === 'tui_pane') {
				applyTuiWidget({
					id: app.id,
					action: 'upsert',
					title: app.name,
					placement: app.kind === 'tui_float' ? 'float' : 'inline',
					position: app.default_position || 'top-right',
					lines: Array.isArray(app.lines) && app.lines.length ? app.lines : ['(hydrated)']
				})
				record('info', `Launched saved app "${app.name}" (${app.kind} · ${res.backend || 'ollaya'})`)
			} else if (typeof onToolMount === 'function' && res.mount_id) {
				onToolMount({
					id: res.mount_id,
					name: app.name,
					srcdoc: app.srcdoc || '',
					height: 320,
					exposes: app.exposes || [],
					permits: app.permits || [],
					surface: app.kind === 'sticky' ? 'sticky' : app.kind === 'web_split' ? 'split' : 'pane',
					agent_readable: Boolean(app.agent_readable)
				})
				record('info', `Launched saved app "${app.name}" (${app.kind} · ${res.backend || 'ollaya'})`)
			}
		} catch (err) {
			const msg = single(err?.message || 'Ollaya dispatch failed.')
			if (state.mode === 'toolbox') state.notice = msg
			else record('error', msg)
		}
		onChange()
	}
	function looksLikeUrl(s) {
		const t = String(s || '').trim()
		return /^https?:\/\//i.test(t) || (/^[a-z0-9-]+(\.[a-z0-9-]+)+(\/.*)?$/i.test(t) && !t.includes(' '))
	}
	function parseBangSaveArgs(raw) {
		const tokens = String(raw || '').trim().split(/\s+/).filter(Boolean)
		let url = ''
		const tags = []
		let collection = ''
		for (const tok of tokens) {
			if (tok.startsWith('#') && tok.length > 1) tags.push(tok.slice(1).toLowerCase())
			else if (tok.startsWith('@') && tok.length > 1) collection = tok.slice(1).toLowerCase()
			else if (!url) url = tok
		}
		return {url, tags, collection: collection || null}
	}
	function parseBangCrawlArgs(raw) {
		const tokens = String(raw || '').trim().split(/\s+/).filter(Boolean)
		let url = ''
		let depth = 1
		let limit = 25
		let outboundLinks = false
		let bookmarkRoot = false
		const tags = []
		let collection = ''
		for (const tok of tokens) {
			const low = tok.toLowerCase()
			if (low === '--links' || low === '--outbound') outboundLinks = true
			else if (low === '--same-host' || low === '--samehost') outboundLinks = false
			else if (low === '--bookmark' || low === '--star') bookmarkRoot = true
			else if (low.startsWith('depth=')) { const n = Number(low.slice(6)); if (Number.isFinite(n)) depth = Math.max(0, Math.min(3, Math.floor(n))) }
			else if (low.startsWith('limit=')) { const n = Number(low.slice(6)); if (Number.isFinite(n)) limit = Math.max(1, Math.min(100, Math.floor(n))) }
			else if (tok.startsWith('#') && tok.length > 1) tags.push(tok.slice(1).toLowerCase())
			else if (tok.startsWith('@') && tok.length > 1) collection = tok.slice(1).toLowerCase()
			else if (!url) url = tok
		}
		return {url, depth, limit, outbound_links: outboundLinks, bookmark_root: bookmarkRoot, tags, collection: collection || null}
	}
	function formatWebRecordLine(rec, idx = -1) {
		const star = rec.bookmarked ? '★' : '🌐'
		const prefix = idx >= 0 ? `${idx + 1}. ` : ''
		const tags = Array.isArray(rec.tags) && rec.tags.length ? ' ' + rec.tags.map(t => `#${t}`).join(' ') : ''
		const col = rec.collection ? ` @${rec.collection}` : ''
		const title = single(rec.title || rec.domain || rec.url).slice(0, 72)
		return `${prefix}${star} ${title} (~${rec.id})${tags}${col} — ${rec.url}`
	}
	async function runBangSave(rawArgs) {
		const parsed = parseBangSaveArgs(rawArgs)
		record('user', rawArgs ? `!save ${rawArgs}` : '!save')
		if (!live) {
			record('info', 'Offline preview: !save requires a running Hyperia sidecar.')
			onChange()
			return
		}
		state.busy = true
		state.busyLabel = parsed.url ? `Saving ${parsed.url}…` : 'Capturing open WebPane…'
		onChange()
		try {
			const body = {
				url: parsed.url,
				tags: parsed.tags,
				collection: parsed.collection,
				workspace: (state.session.workspace || currentWs()) || null,
				bookmark: true,
				allow_local: /^https?:\/\/(localhost|127\.0\.0\.1)\b/i.test(parsed.url)
			}
			const r = await postApi('/api/web-index/save', body, timeout(25000))
			const d = await r.json().catch(() => ({}))
			if (!r.ok || !d.ok || !d.record) throw new PublicError(d.error || `Save failed (HTTP ${r.status}).`)
			const rec = d.record
			const verb = d.unchanged ? 'Already ★ Bookmarked' : '★ Bookmarked'
			const via = d.backend ? ` [${d.backend}]` : ''
			record('info', `${verb}${via}: ${single(rec.title || rec.url)} (~${rec.id}) · ${rec.word_count || 0} words · ${rec.url}`)
		} catch (err) {
			record('error', single(err?.message || 'Could not save page.'))
		} finally {
			state.busy = false
			state.busyLabel = ''
			onChange()
		}
	}
	async function runBangCrawl(rawArgs) {
		const parsed = parseBangCrawlArgs(rawArgs)
		record('user', `!crawl ${rawArgs}`.trim())
		if (!parsed.url) {
			record('error', 'Usage: !crawl <url> [depth=1] [limit=25] [--links|--same-host] [#tags] [@collection]')
			onChange()
			return
		}
		if (!live) {
			record('info', 'Offline preview: !crawl requires a running Hyperia sidecar.')
			onChange()
			return
		}
		state.busy = true
		state.busyLabel = `Starting crawl of ${parsed.url}…`
		onChange()
		try {
			const r = await postApi('/api/web-index/crawl', {
				...parsed,
				workspace: (state.session.workspace || currentWs()) || null,
				wait: false
			}, timeout(15000))
			const d = await r.json().catch(() => ({}))
			if (!r.ok || !d.ok || !d.job) throw new PublicError(d.error || `Crawl failed to start (HTTP ${r.status}).`)
			let job = d.job
			state.web.activeCrawlId = job.job_id
			const host = (() => { try { return new URL(job.root_url).host } catch { return parsed.url } })()
			while (job.status === 'running' && state.web.activeCrawlId === job.job_id) {
				const via = job.backend ? `[${job.backend}] ` : ''
				state.busyLabel = `Crawling ${via}${host}… ${job.crawled}/${job.limit} · ${job.saved} saved · ${job.unchanged} unchanged${job.errors ? ` · ${job.errors} err` : ''} (Esc cancel)`
				onChange()
				await sleep(250)
				const pr = await fetchApi(`/api/web-index/crawl/${encodeURIComponent(job.job_id)}`, {signal: timeout(5000)})
				const pd = await pr.json().catch(() => ({}))
				if (!pr.ok || !pd.ok || !pd.job) break
				job = pd.job
			}
			const via = job.backend ? ` [${job.backend}]` : ''
			const summary = `Crawl ${job.status}${via}: ${job.saved} saved, ${job.unchanged} unchanged, ${job.errors} errors (${job.crawled}/${job.limit}) from ${host}.`
			if (job.status === 'error') {
				record('error', single(job.error_message || summary))
			} else {
				record('info', summary)
				if (Array.isArray(job.recent_titles) && job.recent_titles.length) {
					record('info', 'Indexed: ' + job.recent_titles.slice(0, 6).join(' · '))
				}
			}
		} catch (err) {
			record('error', single(err?.message || 'Crawl failed.'))
		} finally {
			state.web.activeCrawlId = ''
			state.busy = false
			state.busyLabel = ''
			onChange()
		}
	}
	async function runBangFind(queryStr, echoCmd = '') {
		if (echoCmd) record('user', echoCmd)
		if (!live) {
			record('info', 'Offline preview: !find requires a running Hyperia sidecar.')
			onChange()
			return
		}
		state.busy = true
		state.busyLabel = 'Searching local Lume web archive…'
		onChange()
		try {
			const url = `/api/web-index/search?q=${encodeURIComponent(queryStr)}&tz_offset_mins=${tzOffsetMins()}`
			const r = await fetchApi(url, {signal: timeout(10000)})
			const d = await r.json().catch(() => ({}))
			if (!r.ok || !d.ok) throw new PublicError(d.error || `Search failed (HTTP ${r.status}).`)
			const hits = Array.isArray(d.hits) ? d.hits : []
			if (!hits.length) {
				record('info', `No saved/crawled pages matched${queryStr ? ` "${queryStr}"` : ''}. Try !save <url> or !crawl <url>.`)
			} else {
				const lines = [
					`Found ${d.total} page${d.total === 1 ? '' : 's'}${queryStr ? ` for "${queryStr}"` : ''} (showing ${hits.length} · use !open ~id to open):`,
					...hits.slice(0, 12).map((h, i) => formatWebRecordLine(h, i))
				]
				record('assistant', lines.join('\n'))
			}
		} catch (err) {
			record('error', single(err?.message || 'Web archive search failed.'))
		} finally {
			state.busy = false
			state.busyLabel = ''
			onChange()
		}
	}
	async function runBangOpen(arg) {
		const target = String(arg || '').trim()
		record('user', `!open ${target}`.trim())
		if (!target) {
			record('error', 'Usage: !open <~id | url>')
			onChange()
			return
		}
		let openUrl = target
		if (live && !looksLikeUrl(target)) {
			try {
				const id = target.replace(/^~/, '')
				const r = await fetchApi(`/api/web-index/item/${encodeURIComponent(id)}`, {signal: timeout(5000)})
				const d = await r.json().catch(() => ({}))
				if (!r.ok || !d.ok || !d.record?.url) throw new PublicError(d.error || `Saved page '${target}' not found.`)
				openUrl = d.record.url
			} catch (err) {
				record('error', single(err?.message || `Could not resolve '${target}'.`))
				onChange()
				return
			}
		}
		try {
			const res = await open('web', openUrl, live)
			record('info', single(res || `Opened ${openUrl} in WebPane.`))
		} catch (err) {
			record('error', single(err?.message || `Could not open ${openUrl}.`))
		}
		onChange()
	}
	async function runBangTag(rawArgs) {
		const tokens = String(rawArgs || '').trim().split(/\s+/).filter(Boolean)
		record('user', `!tag ${rawArgs}`.trim())
		const idTok = tokens.find(t => !t.startsWith('#') && !t.startsWith('@')) || ''
		const add = tokens.filter(t => t.startsWith('#') && t.length > 1).map(t => t.slice(1).toLowerCase())
		const colTok = tokens.find(t => t.startsWith('@') && t.length > 1)
		if (!idTok || (!add.length && !colTok)) {
			record('error', 'Usage: !tag <~id> #tag1 [#tag2] [@collection]')
			onChange()
			return
		}
		if (!live) {
			record('info', 'Offline preview: !tag requires a running Hyperia sidecar.')
			onChange()
			return
		}
		try {
			const body = {id_or_url: idTok, add}
			if (colTok) body.collection = colTok.slice(1).toLowerCase()
			const r = await postApi('/api/web-index/tag', body, timeout(8000))
			const d = await r.json().catch(() => ({}))
			if (!r.ok || !d.ok || !d.record) throw new PublicError(d.error || 'Tag update failed.')
			record('info', `Updated: ${formatWebRecordLine(d.record)}`)
		} catch (err) {
			record('error', single(err?.message || 'Could not update tags.'))
		}
		onChange()
	}
	async function loadWebArchiveChoices(query = '') {
		const baseHistory = await options('web', live).catch(() => [])
		const histUrls = Array.isArray(baseHistory)
			? baseHistory.map(e => (typeof e === 'string' ? e : e?.value || '')).filter(Boolean)
			: []
		if (!live) {
			state.web.items = []
			return baseHistory
		}
		try {
			const parts = []
			if (query.trim()) parts.push(query.trim())
			if (state.web.filter === 'bookmarks') parts.push('bookmarked:true')
			const qs = `/api/web-index/list?limit=60&tz_offset_mins=${tzOffsetMins()}` +
				(parts.length ? `&q=${encodeURIComponent(parts.join(' '))}` : '')
			const r = await fetchApi(qs, {signal: timeout(3500)})
			if (!r.ok) return baseHistory
			const d = await r.json().catch(() => ({}))
			const hits = Array.isArray(d.hits) ? d.hits : []
			state.web.items = hits
			if (!hits.length && !query.trim() && state.web.filter !== 'bookmarks') return baseHistory
			const seen = new Set()
			const out = []
			for (const rec of hits) {
				if (!rec?.url || seen.has(rec.url)) continue
				seen.add(rec.url)
				const tags = Array.isArray(rec.tags) && rec.tags.length ? ' ' + rec.tags.slice(0, 2).map(t => `#${t}`).join(' ') : ''
				const title = single(rec.title || rec.domain || rec.url).slice(0, 44)
				out.push({
					value: rec.url,
					label: `${rec.bookmarked ? '★ ' : ''}${title}${tags}`,
					group: rec.bookmarked ? '★ Bookmarked' : 'Saved & Crawled',
					badge: rec.bookmarked ? '★ Bookmarked' : `~${rec.id}`
				})
			}
			if (!query.trim() && state.web.filter === 'all') {
				for (const u of histUrls) {
					if (seen.has(u)) continue
					seen.add(u)
					out.push({value: u, label: u, group: 'Recent', badge: ''})
				}
			}
			return out
		} catch {
			return baseHistory
		}
	}
	async function toggleBookmarkSelectedWeb() {
		if (state.mode !== 'web') return
		const target = (state.choiceIndex >= 0 ? state.choices[state.choiceIndex] : state.input.trim()) || state.input.trim()
		if (!target) {
			state.notice = 'Select a saved page or type a URL to ★ bookmark.'
			onChange()
			return
		}
		if (!live) {
			state.notice = 'Offline preview: ★ Bookmark requires a running Hyperia sidecar.'
			onChange()
			return
		}
		const existing = (state.web.items || []).find(it => it.url === target)
		state.busy = true
		state.busyLabel = existing ? (existing.bookmarked ? 'Removing ★ bookmark…' : 'Marking ★ Bookmarked…') : `Saving & ★ bookmarking ${target}…`
		onChange()
		try {
			if (existing) {
				const r = await postApi('/api/web-index/bookmark', {id_or_url: existing.id}, timeout(8000))
				const d = await r.json().catch(() => ({}))
				if (!r.ok || !d.ok || !d.record) throw new PublicError(d.error || 'Bookmark toggle failed.')
				state.notice = d.record.bookmarked ? `★ Bookmarked: ${single(d.record.title || target)}` : `Removed ★ bookmark: ${single(d.record.title || target)}`
			} else {
				const r = await postApi('/api/web-index/save', {
					url: target,
					bookmark: true,
					workspace: (state.session.workspace || currentWs()) || null,
					allow_local: /^https?:\/\/(localhost|127\.0\.0\.1)\b/i.test(target)
				}, timeout(25000))
				const d = await r.json().catch(() => ({}))
				if (!r.ok || !d.ok || !d.record) throw new PublicError(d.error || 'Save & bookmark failed.')
				state.notice = `★ Bookmarked: ${single(d.record.title || target)} (~${d.record.id})`
			}
			const updated = await loadWebArchiveChoices('')
			applyChoicesList(updated)
		} catch (err) {
			state.notice = single(err?.message || 'Could not update bookmark.')
		} finally {
			state.busy = false
			state.busyLabel = ''
			onChange()
		}
	}
	function applyChoicesList(available) {
		if (!Array.isArray(available)) return
		const nextChoices = []
		const nextMeta = []
		for (const entry of available) {
			if (typeof entry === 'string') {
				if (entry && entry === single(entry)) {
					nextChoices.push(entry)
					nextMeta.push(null)
				}
			} else if (entry && typeof entry === 'object' && typeof entry.value === 'string') {
				const val = entry.value
				if (val && val === single(val)) {
					nextChoices.push(val)
					nextMeta.push({
						label: typeof entry.label === 'string' && entry.label ? single(entry.label) : val,
						group: typeof entry.group === 'string' ? single(entry.group) : '',
						badge: typeof entry.badge === 'string' ? single(entry.badge) : ''
					})
				}
			}
		}
		state.choices = nextChoices
		state.choiceMeta = nextMeta
		state.choiceIndex = state.choices.indexOf(state.input)
	}

	// Returns true when a chat slash or bang command was handled locally (zero LLM call).
	function handleSlashCommand(message) {
		const trimmed = message.trim()
		if (!trimmed.startsWith('/') && !trimmed.startsWith('!')) return false
		const [rawCmd, ...rest] = trimmed.split(/\s+/)
		const cmd = rawCmd.toLowerCase()
		const rawArg = rest.join(' ').trim()
		const arg = rawArg.toLowerCase()
		if (cmd === '!clear' || cmd === '/clear') {
			clearScreenPreservingSession()
			return true
		}
		if (cmd === '!history' || cmd === '/history') {
			if (arg === 'all' || arg === 'full' || arg === 'on') toggleHistoryView(true)
			else if (arg === 'cleared' || arg === 'normal' || arg === 'off') toggleHistoryView(false)
			else toggleHistoryView()
			return true
		}
		if (cmd === '!save') {
			void runBangSave(rawArg)
			return true
		}
		if (cmd === '!crawl') {
			void runBangCrawl(rawArg)
			return true
		}
		if (cmd === '!find' || cmd === '!search') {
			void runBangFind(rawArg, trimmed)
			return true
		}
		if (cmd === '!bookmarks' || cmd === '!bm') {
			const q = rawArg ? `bookmarked:true ${rawArg}` : 'bookmarked:true'
			void runBangFind(q, trimmed)
			return true
		}
		if (cmd === '!recent') {
			const n = Number(rawArg)
			const q = Number.isInteger(n) && n > 0 ? `^saved_at=desc _rows=${Math.min(50, n)}` : '^saved_at=desc _rows=12'
			void runBangFind(q, trimmed)
			return true
		}
		if (cmd === '!open') {
			void runBangOpen(rawArg)
			return true
		}
		if (cmd === '!tag') {
			void runBangTag(rawArg)
			return true
		}
		if (cmd === '!mail' || cmd === '/mail') {
			void wakeForMail('', '', true)
			return true
		}
		if (cmd === '!monitor' || cmd === '/monitor' || cmd === '/telemetry') {
			openMonitor('chat')
			return true
		}
		if (cmd === '!toolbox' || cmd === '/toolbox' || cmd === '!apps' || cmd === '/apps') {
			void openToolbox('chat')
			return true
		}
		if (cmd === '!ollaya' || cmd === '/ollaya') {
			void dispatchOllayaApp(rawArg)
			return true
		}
		if (cmd === '/model-config' || cmd === '!model-config') {
			openModelSettings(rawArg || state.config.savedModel || state.model, 'chat')
			return true
		}
		if (cmd === '!help' || cmd === '/help') {
			record('info', 'Commands: !toolbox · !apps · !ollaya <ask> · !monitor · !save [url] [#tag] [@col] · !crawl <url> [--links] [limit=25] · !find <query> · !bookmarks · !recent · !open <~id> · !tag <~id> #tag · !mail · !clear · !history (F4) · /sessions · /cd <dir> · /provider · /config · /hertz · /services · /update')
			onChange()
			return true
		}
		if (!trimmed.startsWith('/')) return false
		if (cmd === '/config' || cmd === '/settings') {
			void openConfigHub('chat')
			return true
		}
		if (cmd === '/provider' || cmd === '/model') {
			void openProviderConfig(arg, 'chat')
			return true
		}
		if (cmd === '/hertz' || cmd === '/radio') {
			void openHertzConfig('chat')
			return true
		}
		if (cmd === '/services') {
			void openServicesConfig('chat')
			return true
		}
		if (cmd === '/sessions' || cmd === '/session') {
			void openSessions('chat')
			return true
		}
		if (cmd === '/cd' || cmd === '/dir') {
			const dirArg = rest.join(' ').trim()
			if (!dirArg) {
				void openSessions('chat').then(() => {
					state.session.view = 'workspaces'
					onChange()
				})
				return true
			}
			void switchDirectory(dirArg).then(ok => {
				if (ok) {
					record('info', `Switched directory to ${state.session.workspaceLabel} (${state.session.count} saved ${state.session.count === 1 ? 'session' : 'sessions'}).`)
					onChange()
				}
			})
			return true
		}
		if (cmd === '/update' || cmd === '/updates') {
			void choose('update', '')
			return true
		}
		if (cmd === '/help') {
			record('info', 'Commands: !clear (clear screen, keep memory) · !history / F4 (toggle full history) · /sessions · /cd <dir> · /provider · /config · /hertz · /services · /update')
			onChange()
			return true
		}
		return false
	}

	async function preview(message, signal) {
		const antigravity = /antigravity|8766|auth|port|block|error|fail/i.test(message)
		const files = /file|directory|docker|build|logs?/i.test(message)
		await sleep(450, signal)
		if (antigravity || files) {
			record('tool', 'terminal_screen → ' + (antigravity ? 'Artificial Hippopotamus' : 'Unexpected Hawk'))
		} else record('tool', 'terminal_status → Protocol Hyperactive Unicorn')
		onChange()
		await sleep(700, signal)
		const reply = antigravity ? 'n8-merry-eel is using port 8766. Antigravity can’t start its OAuth callback on that port.' :
			files ? 'The shell in chonk.cpp lists docker-build.log beside the Dockerfile.' :
				'This is the offline preview. Try “' + example + '” or press Esc to pick a pane.'
		record('assistant', '')
		for (const word of reply.match(/\S+\s*/g)) {
			await sleep(63, signal)
			state.history.at(-1).text += word
			onChange()
		}
	}
	function syncWidgetField() {
		if (!widget || widget.kind !== 'form') return
		const f = widget.fields[widget.fieldIndex]
		if (f) f.value = state.input
	}
	function focusWidgetField(idx) {
		if (!widget || widget.kind !== 'form' || !widget.fields.length) return
		syncWidgetField()
		const n = widget.fields.length
		widget.fieldIndex = ((idx % n) + n) % n
		set(widget.fields[widget.fieldIndex].value || '')
	}
	function showWidget(event) {
		const data = event.input || {}
		const id = event.id || data.id || 'widget'
		if (state.mode !== 'chat') state.mode = 'chat'
		state.waiting = true
		if (event.kind === 'picker' && Array.isArray(data.options) && data.options.length > 0) {
			widget = {
				id,
				kind: 'picker',
				prompt: single(data.prompt || 'Choose an option'),
				options: data.options.map(opt => ({
					label: single(opt?.label ?? opt?.value ?? ''),
					value: opt?.value ?? opt?.label ?? ''
				})),
				selected: 0,
				sending: false
			}
			set('')
			state.notice = '↑↓ select or type option number · Enter send · Esc dismiss'
		} else if (event.kind === 'button') {
			widget = {
				id,
				kind: 'button',
				label: single(data.label || 'Confirm'),
				hint: single(data.hint || ''),
				sending: false
			}
			set('')
			state.notice = 'Enter confirm · Esc dismiss'
		} else if (event.kind === 'input') {
			const inputKind = data.kind === 'password' ? 'password' : data.kind === 'number' ? 'number' : 'text'
			const masked = inputKind === 'password'
			const defVal = masked ? '' : single(data.default ?? '')
			widget = {
				id,
				kind: 'input',
				inputKind,
				masked,
				prompt: single(data.prompt || (masked ? 'Enter secret' : 'Input requested')),
				sending: false
			}
			set(defVal)
			state.notice = masked ? 'Masked input · Enter send · Esc dismiss' : 'Enter reply · Esc dismiss'
		} else if (event.kind === 'form' && Array.isArray(data.fields) && data.fields.length > 0) {
			const fields = data.fields.map((f, i) => {
				const fKind = f?.kind === 'password' ? 'password' : f?.kind === 'number' ? 'number' : 'text'
				return {
					id: String(f?.id || ('field_' + i)),
					label: single(f?.label || f?.id || ('Field ' + (i + 1))),
					kind: fKind,
					masked: fKind === 'password',
					placeholder: single(f?.placeholder || (fKind === 'password' ? 'Enter secret…' : 'Type value…')),
					value: fKind === 'password' ? '' : single(f?.default ?? '')
				}
			})
			widget = {
				id,
				kind: 'form',
				prompt: single(data.prompt || 'Fill form'),
				submitLabel: single(data.submit_label || 'Submit'),
				fields,
				fieldIndex: 0,
				sending: false
			}
			set(fields[0]?.value || '')
			state.notice = '↑↓/Tab field · Enter next/submit · Ctrl+S submit · Esc dismiss'
		} else {
			widget = {id, kind: 'unsupported', prompt: single(data.prompt || 'Widget'), sending: false}
			record('info', 'Unsupported widget (' + single(event.kind || 'unknown') + '). Esc dismisses it.')
			state.notice = 'Esc dismiss'
		}
		state.widget = widget
		state.scroll = 0
	}
	async function respond(dismissed = false) {
		if (!widget || widget.sending) return
		const current = widget
		let value = state.input
		let isDismissed = Boolean(dismissed)
		if (!isDismissed) {
			if (current.kind === 'picker') {
				const raw = state.input.trim()
				if (raw) {
					const index = Number(raw) - 1
					if (!Number.isInteger(index) || !current.options[index]) return
					value = current.options[index].value
				} else {
					const opt = current.options[current.selected]
					if (!opt) return
					value = opt.value
				}
			} else if (current.kind === 'button') {
				const raw = state.input.trim().toLowerCase()
				if (raw === 'n' || raw === 'no') {
					isDismissed = true
				} else if (raw === '' || raw === 'y' || raw === 'yes') {
					value = 'clicked'
				} else return
			} else if (current.kind === 'input') {
				if (current.inputKind === 'password') {
					value = state.input.trim()
				} else if (current.inputKind === 'number') {
					const trimmed = state.input.trim()
					const num = Number(trimmed)
					value = trimmed !== '' && Number.isFinite(num) ? num : trimmed
				} else {
					value = state.input
				}
			} else if (current.kind === 'form') {
				syncWidgetField()
				const obj = {}
				for (const f of current.fields) {
					if (f.kind === 'password') {
						obj[f.id] = String(f.value || '').trim()
					} else if (f.kind === 'number') {
						const trimmed = String(f.value || '').trim()
						const num = Number(trimmed)
						obj[f.id] = trimmed !== '' && Number.isFinite(num) ? num : trimmed
					} else {
						obj[f.id] = String(f.value || '')
					}
				}
				value = obj
			} else return
		}
		current.sending = true
		try {
			const payload = isDismissed ? {id: current.id, dismissed: true} : {id: current.id, value}
			const answer = await (await post('ui-response', payload)).json()
			if (!answer.ok) throw new Error()
			if (current !== widget) return
			const hadSecret = current.kind === 'input' ? Boolean(current.masked)
				: current.kind === 'form' ? current.fields.some(f => f.masked) : false
			if (current.kind === 'form') {
				for (const f of current.fields) {
					if (f.masked) f.value = ''
				}
			}
			set('')
			widget = null
			state.widget = null
			state.waiting = false
			if (isDismissed) record('info', 'Dismissed widget.')
			else if (hadSecret) record('info', 'Submitted secret securely.')
			state.notice = 'Esc stop'
		} catch {
			current.sending = false
			if (current === widget) state.notice = 'Widget reply failed · Esc dismiss'
		}
		onChange()
	}
	async function stream(message, job) {
		const signal = job.abort.signal
		const status = await check(AbortSignal.any([signal, timeout(3500)]))
		if (status === 'running') throw new PublicError('Ghost is already working in this pane. Press Esc to stop.')
		signal.throwIfAborted()
		state.notice = 'Esc stop'
		job.sent = true
		const ws = state.session.workspace || currentWs()
		const chatBody = ws ? {message, session_id: sid, workspace: ws} : {message, session_id: sid}
		if (state.session.v2) {
			chatBody.generation = Number(state.session.generation || 0)
			chatBody.idempotency_key = 'turn_' + Date.now().toString(36) + '_' + Math.random().toString(36).slice(2, 8)
		}
		const response = await post('chat', chatBody, signal)
		if (!response.headers.get('content-type')?.includes('text/event-stream')) throw new PublicError('Expected a Ghost event stream.')
		let sawText = false
		for await (const ev of events(response.body)) {
			if (job !== active || signal.aborted) return
			switch (ev.type) {
			case 'status':
				state.busyLabel = single(ev.text || 'Working…').slice(0, 80)
				break
			case 'thinking_start':
				state.busyLabel = 'Thinking…'
				appendThinking('')
				break
			case 'thinking_delta': {
				state.busyLabel = 'Thinking…'
				appendThinking(ev.text || '')
				break
			}
			case 'thinking_end':
				endThinking()
				state.busyLabel = 'Answering…'
				break
			case 'text_delta': {
				sawText = true
				state.busyLabel = ''
				appendAssistantChunk(ev.text || '')
				break
			}
			case 'tool_start':
				endThinking()
				state.busyLabel = 'Running ' + single(ev.name).slice(0, 40) + '…'
				record('tool', single(ev.name).slice(0, 120))
				break
			case 'tool_result': {
				// Sync active directory immediately (TUI + Electron pane directory picker)
				// when Ghost calls `change_directory`.
				if (ev.name === 'change_directory') {
					applyGhostChangeDirectory(ev.output)
				}
				// Enrich the matching tool line only with an allowlisted public target
				// (pane/door/profile/url origin); never echo arbitrary inputs or raw output.
				const target = safeToolTarget(ev.input)
				if (target) {
					const name = single(ev.name).slice(0, 120)
					for (let i = state.history.length - 1; i >= 0; i--) {
						const row = state.history[i]
						if (row.kind === 'tool' && row.text === name) {
							row.text = `${name} → ${target}`
							break
						}
					}
				}
				break
			}
			case 'show_widget':
				showWidget(ev)
				break
			case 'tool_mount':
				if (typeof onToolMount === 'function') {
					const name = single(ev.name || 'Widget')
					onToolMount({
						id: String(ev.id || ''),
						name,
						srcdoc: String(ev.srcdoc || ''),
						height: Number(ev.height || 240),
						exposes: Array.isArray(ev.exposes) ? ev.exposes : [],
						permits: Array.isArray(ev.permits) ? ev.permits : [],
						surface: String(ev.surface || 'inline'),
						agent_readable: Boolean(ev.agent_readable)
					})
					const surfaceTag = ev.surface === 'pane' ? ' (pane)' : ev.surface === 'split' ? ' (split)' : ''
					record('info', `Mounted widget: ${name}${surfaceTag}`)
				} else {
					record('info', 'HTML widget available in Hyperia.')
				}
				break
			case 'tool_mount_update':
				if (typeof onToolMountUpdate === 'function') {
					onToolMountUpdate({
						id: String(ev.id || ''),
						version: Number(ev.version || 0),
						data: ev.data ?? {}
					})
				}
				break
			case 'tui_block':
				endThinking()
				sawText = true
				record('tui_block', single(ev.title || 'Chart'), {
					chartKind: single(ev.kind || 'sparkline'),
					lines: Array.isArray(ev.lines) ? ev.lines.map(l => String(l)) : []
				})
				break
			case 'tui_widget':
				endThinking()
				sawText = true
				applyTuiWidget(ev)
				break
			case 'tools_changed':
				record('info', `🧩 Toolbox updated (gen ${ev.generation || '?'})${ev.summary ? ' · ' + single(ev.summary) : ''}`)
				break
			case 'retrying':
				state.busyLabel = 'Retrying…'
				record('info', 'Provider retrying…')
				break
			case 'watercooler':
				sawText = true
				handleWatercooler(ev)
				break
			case 'error':
				endThinking()
				throw new PublicError(single(ev.message || 'Ghost reported an error. Run /provider to check your config.').slice(0, 260))
			case 'done':
				endThinking()
				if (ev.stop_reason === 'error') {
					record('error', single(ev.message || 'Ghost turn ended with an error.').slice(0, 260))
				} else if (ev.stop_reason === 'watercooler') {
					if (!watercoolerNotice) handleWatercooler({summary: ev.message || 'Paused to check in with you'})
				} else if (ev.stop_reason === 'max_turns') {
					record('info', 'Reached 25 tool turns — send a follow-up to continue or summarize.')
				} else if (ev.stop_reason === 'max_tokens') {
					record('info', sawText
						? 'Response hit the output token limit — send "continue" to keep going.'
						: 'Model hit the output token limit while thinking — send "continue" or try a different model via /provider.')
				} else if (!sawText && state.history.at(-1)?.kind !== 'error') {
					record('info', 'Completed with no text output.')
				}
				return
			}
			onChange()
		}
		throw new PublicError(sawText ? 'Stream ended unexpectedly before completion.' : 'No response from Ghost.')
	}
	async function send(explicitMessage = '') {
		const isExplicit = typeof explicitMessage === 'string' && explicitMessage.trim().length > 0
		const message = isExplicit ? explicitMessage.trim() : (state.input.trim() || (!live ? example : ''))
		if (!message || active || state.busy) return
		if (!isExplicit) {
			set('')
			savedChat = ''
			if (handleSlashCommand(message)) return
		}
		watercoolerNotice = ''
		past.push(message)
		if (past.length > 75) past.shift()
		recall = past.length
		draft = ''
		record('user', message)
		state.busy = true
		state.scroll = 0
		state.notice = live ? 'Connecting to Ghost…' : 'Esc stop'
		const job = {abort: new AbortController(), sent: false}
		active = job
		onChange()
		try {
			if (live) await stream(message, job)
			else await preview(message, job.abort.signal)
		} catch (error) {
			if (!job.abort.signal.aborted) {
				record('error', error instanceof PublicError ? error.message : 'Hyperia unavailable or stream interrupted.')
			}
		} finally {
			if (active === job && !job.abort.signal.aborted) finish()
		}
	}
	function finish() {
		endThinking()
		active = null
		widget = null
		state.widget = null
		state.waiting = false
		set('')
		state.busy = false
		state.busyLabel = ''
		state.notice = watercoolerNotice || readyNotice
		flushPendingApprovals()
		onChange()
		if (state.mail.pendingWake && state.mail.unread > 0 && state.mode === 'chat' && !state.input.trim()) {
			const from = state.mail.lastFrom
			const subject = state.mail.lastSubject
			state.mail.pendingWake = false
			setTimeout(() => {
				if (!active && !state.busy && !widget && state.mail.unread > 0 && !state.input.trim()) {
					void wakeForMail(from, subject)
				}
			}, 120)
		}
	}
	function detach() {
		stopMonitor()
		const job = active
		if (!job) return
		job.abort.abort()
		active = null
		widget = null
		state.widget = null
		state.waiting = false
		state.busy = false
		state.busyLabel = ''
		onChange()
	}
	async function stop() {
		if (state.web.activeCrawlId) {
			const jid = state.web.activeCrawlId
			state.web.activeCrawlId = ''
			try {
				await postApi(`/api/web-index/crawl/${encodeURIComponent(jid)}/cancel`, {}, timeout(2000))
				record('info', 'Crawl cancelled.')
			} catch {
				record('info', 'Crawl cancel requested.')
			}
			state.busy = false
			state.busyLabel = ''
			onChange()
			return
		}
		const job = active
		if (!job) return
		if (job.stopping) return job.stopping
		job.abort.abort()
		job.stopping = (async () => {
			if (job.sent) {
				try {
					await post('stop', {session_id: sid}, timeout(1400))
					record('info', 'Stop requested. A running tool may still finish.')
				} catch { record('error', 'Stop unconfirmed. Check this Ghost session.') }
			} else record('info', 'Stopped.')
			finish()
		})()
		return job.stopping
	}
	const ADD_PROFILE_KEYS = ['name', 'executable', 'args', 'env']
	function syncAddField() {
		const ap = state.addProfile
		const k = ADD_PROFILE_KEYS[ap.fieldIndex]
		if (k) ap.fields[k] = state.input
	}
	function focusAddField(idx) {
		syncAddField()
		const next = ((idx % ADD_PROFILE_KEYS.length) + ADD_PROFILE_KEYS.length) % ADD_PROFILE_KEYS.length
		state.addProfile.fieldIndex = next
		set(state.addProfile.fields[ADD_PROFILE_KEYS[next]] || '')
		onChange()
	}
	/**
	 * @param {'agent' | 'shell'} [kind]
	 * @param {string} [defaultBaseShell]
	 * @param {any} [existing]
	 */
	function openAddProfile(kind = 'agent', defaultBaseShell = '', existing = null) {
		const k = kind === 'shell' ? 'shell' : 'agent'
		switchTo('add_profile')
		const envObj = existing?.env && typeof existing.env === 'object' ? existing.env : null
		const envStr = typeof existing?.env === 'string'
			? existing.env
			: envObj
				? Object.entries(envObj).map(([ek, ev]) => `${ek}=${ev}`).join(', ')
				: ''
		const initName = single(existing?.name || '')
		const initExec = single(existing?.executable || (k === 'shell' ? defaultBaseShell : '') || '')
		const initArgs = single(existing?.args || '')
		const origName = single(existing?.originalName || '')
		state.addProfile = {
			kind: k,
			returnMode: k,
			originalName: origName,
			canDelete: Boolean(existing?.canDelete && origName),
			confirmDelete: false,
			fieldIndex: 0,
			fields: {
				name: initName,
				executable: initExec,
				args: initArgs,
				env: single(envStr)
			},
			defaultBaseShell: k === 'shell' ? single(defaultBaseShell || '') : ''
		}
		set(initName)
		state.notice = origName
			? `Editing "${origName}" · ↑↓/Tab fields · Ctrl+S save · Ctrl+D delete`
			: k === 'agent'
				? 'Enter name + executable · ↑↓/Tab switches fields · Enter saves'
				: 'Enter name + shell/command · ↑↓/Tab switches fields · Enter saves'
		onChange()
	}
	async function openEditSelectedProfile() {
		if (state.mode !== 'shell' && state.mode !== 'agent') return
		const kind = state.mode
		const selected = (state.choiceIndex >= 0 ? state.choices[state.choiceIndex] : state.input.trim()) || ''
		if (!selected || selected.startsWith('+ add')) {
			return openAddProfile(kind, state.addProfile.defaultBaseShell || '')
		}
		try {
			const res = await open('load_profile', JSON.stringify({kind, name: selected}), live)
			if (state.mode !== 'add_profile' && res) {
				state.notice = single(res)
				onChange()
			}
		} catch (error) {
			state.notice = single(error?.message || `Could not edit "${selected}".`)
			onChange()
		}
	}
	async function deleteEditingProfile() {
		const ap = state.addProfile
		if (!ap.canDelete || !ap.originalName) {
			state.notice = 'Only saved profiles can be deleted here.'
			onChange()
			return
		}
		if (!ap.confirmDelete) {
			ap.confirmDelete = true
			state.notice = `Press Ctrl+D (or click Delete) again to remove "${ap.originalName}".`
			onChange()
			return
		}
		state.busy = true
		state.busyLabel = `Removing ${ap.originalName}…`
		state.notice = ''
		onChange()
		try {
			const res = await open('delete_profile', JSON.stringify({kind: ap.kind, name: ap.originalName}), live)
			state.busy = false
			state.busyLabel = ''
			await activate(ap.returnMode || ap.kind)
			state.notice = single(res || `Removed "${ap.originalName}".`)
		} catch (error) {
			state.busy = false
			state.busyLabel = ''
			ap.confirmDelete = false
			state.notice = single(error?.message || `Could not remove "${ap.originalName}".`)
		}
		onChange()
	}
	async function submitAddProfile() {
		syncAddField()
		const ap = state.addProfile
		const name = (ap.fields.name || '').trim()
		const executable = (ap.fields.executable || '').trim()
		const args = (ap.fields.args || '').trim()
		const envRaw = (ap.fields.env || '').trim()
		if (!name) {
			focusAddField(0)
			state.notice = 'Profile name is required.'
			onChange()
			return
		}
		if (!executable) {
			focusAddField(1)
			state.notice = ap.kind === 'agent'
				? 'Command or executable path is required (e.g. claude, agy, aider).'
				: 'Shell executable path is required.'
			onChange()
			return
		}
		const env = {}
		if (envRaw) {
			for (const entry of envRaw.split(/[,;\n]+/)) {
				const trimmed = entry.trim()
				if (!trimmed) continue
				const eq = trimmed.indexOf('=')
				if (eq <= 0) {
					focusAddField(3)
					state.notice = 'Env vars must be KEY=VALUE (comma-separated).'
					onChange()
					return
				}
				const ek = trimmed.slice(0, eq).trim()
				const ev = trimmed.slice(eq + 1).trim()
				if (!ek) {
					focusAddField(3)
					state.notice = 'Env vars must be KEY=VALUE (comma-separated).'
					onChange()
					return
				}
				env[ek] = ev
			}
		}
		const payload = {
			kind: ap.kind,
			name,
			originalName: ap.originalName || '',
			executable,
			args,
			env,
			defaultBaseShell: ap.defaultBaseShell || ''
		}
		state.busy = true
		state.busyLabel = `Saving ${name}…`
		state.notice = ''
		onChange()
		try {
			const res = await open('add_profile', JSON.stringify(payload), live)
			state.busy = false
			state.busyLabel = ''
			await activate(ap.returnMode || ap.kind)
			state.notice = single(res || `Saved ${ap.kind} "${name}".`)
		} catch (error) {
			state.busy = false
			state.busyLabel = ''
			state.notice = single(error?.message || `Could not save ${ap.kind}.`)
		}
		onChange()
	}
	async function activate(mode) {
		if (typeof mode === 'string' && mode.startsWith('toggle_think:')) {
			toggleThink(mode.slice(13))
			return
		}
		if (typeof mode === 'string' && mode.startsWith('close_tui_widget:')) {
			closeTuiWidget(mode.slice(17))
			return
		}
		if (typeof mode === 'string' && mode.startsWith('cycle_tui_widget_pos:')) {
			cycleTuiWidgetPos(mode.slice(21))
			return
		}
		if (mode === 'toggle_history') {
			toggleHistoryView()
			return
		}
		if (widget && !paste && typeof mode === 'string' && mode.startsWith('widget:')) {
			if (mode === 'widget:dismiss') return respond(true)
			if (mode === 'widget:confirm' && widget.kind === 'button') return respond(false)
			if (mode === 'widget:submit' && (widget.kind === 'input' || widget.kind === 'form')) return respond(false)
			if (mode.startsWith('widget:opt:') && widget.kind === 'picker') {
				const idx = Number(mode.slice(11))
				if (Number.isInteger(idx) && widget.options[idx]) {
					widget.selected = idx
					set('')
					return respond(false)
				}
			}
			if (mode.startsWith('widget:field:') && widget.kind === 'form') {
				const idx = Number(mode.slice(13))
				if (Number.isInteger(idx) && widget.fields[idx]) {
					focusWidgetField(idx)
					onChange()
				}
			}
			return
		}
		if (!mode || state.busy || widget || paste) return
		if (mode === 'pick') return switchTo('pick')
		if (mode === 'motion') { state.motion = !state.motion; return }
		if (mode === 'align') { state.menuAlign = state.menuAlign === 'center' ? 'left' : 'center'; return }
		if (mode === 'back') {
			if (state.mode === 'sessions') {
				const ret = state.session.returnMode || 'pick'
				if (ret === 'agent') return activate('agent')
				return switchTo(ret)
			}
			if (state.mode === 'add_profile') {
				return activate(state.addProfile.returnMode || 'pick')
			}
			if (state.mode === 'provider' && state.config.providerStep === 'models') {
				state.config.providerStep = 'providers'
				state.config.promptKind = ''
				set('')
				updateProviderNotice()
				onChange()
				return
			}
			if (state.mode === 'model_settings') {
				const ret = state.modelSettings?.returnMode || 'provider'
				if (ret === 'provider') {
					state.mode = 'provider'
					onChange()
					return
				}
				return switchTo(ret)
			}
			if (state.mode === 'monitor') {
				stopMonitor()
				return switchTo(state.monitor.returnMode || 'chat')
			}
			const ret = state.config.returnMode || 'pick'
			if (ret === 'config') return openConfigHub(state.config.hubReturnMode || 'pick')
			return switchTo(ret)
		}
		if (mode === 'sessions') return openSessions()
		if (mode === 'sessions:new') return createNewSession()
		if (mode === 'sessions:toggle') {
			state.session.view = state.session.view === 'sessions' ? 'workspaces' : 'sessions'
			state.session.index = 0
			set('')
			onChange()
			return
		}
		if (mode === 'ws_pin') return mutateSelectedWorkspace('pin')
		if (mode === 'ws_forget') return mutateSelectedWorkspace('forget')
		if (mode.startsWith('session:')) {
			const idx = Number(mode.slice(8))
			const rows = filteredSessionRows()
			if (rows[idx]) return resumeSelectedSession(rows[idx])
			return
		}
		if (mode.startsWith('ws:')) {
			const idx = Number(mode.slice(3))
			const rows = filteredSessionRows()
			if (rows[idx]) return selectWorkspaceInSessions(rows[idx])
			return
		}
		if (mode === 'add_agent') return openAddProfile('agent')
		if (mode === 'add_shell') return openAddProfile('shell', state.addProfile.defaultBaseShell || '')
		if (mode === 'edit_profile') return openEditSelectedProfile()
		if (mode === 'delete_profile') return deleteEditingProfile()
		if (mode.startsWith('addfield:')) return focusAddField(Number(mode.slice(9)))
		if (mode === 'save_add_profile') return submitAddProfile()
		if (mode === 'config') return openConfigHub(state.mode === 'chat' ? 'chat' : 'pick')
		if (mode === 'provider') return openProviderConfig('')
		if (mode === 'hertz') return openHertzConfig()
		if (mode === 'model_settings') {
			const m = state.config.models?.[state.config.modelIndex]?.id || state.config.savedModel || state.model
			return openModelSettings(m, state.mode === 'provider' ? 'provider' : 'chat')
		}
		if (mode === 'ms:save') { void saveModelSettings(false); return }
		if (mode === 'ms:reset') { void saveModelSettings(true); return }
		if (mode.startsWith('ms:field:')) {
			const idx = Number(mode.slice(9))
			if (Number.isInteger(idx) && idx >= 0 && idx < MODEL_SETTING_FIELDS.length) {
				state.modelSettings.index = idx
				cycleModelSetting(1)
			}
			return
		}
		if (mode === 'monitor') return openMonitor(state.mode === 'chat' ? 'chat' : 'pick')
		if (mode === 'monitor_refresh') {
			void refreshMonitor()
			return
		}
		if (mode === 'services') return openServicesConfig()
		if (mode === 'toggle_n8_danger') return toggleN8Danger()
		if (mode.startsWith('prov:')) return selectConfigProvider(mode.slice(5), true)
		if (mode === 'cycle_level') return cycleEffortLevel()
		if (mode === 'prov_action') return runProviderTerminalAction()
		if (mode.startsWith('model:')) {
			const idx = Number(mode.slice(6))
			const item = state.config.models[idx]
			if (item) {
				if (state.config.modelIndex === idx && (!state.input || state.input === item.id)) {
					return saveProviderChoice(item.id)
				}
				state.config.modelIndex = idx
				set(item.id)
				updateProviderNotice()
			}
			return
		}
		if (mode === 'apikey') {
			state.config.promptKind = 'apikey'
			set('')
			updateProviderNotice()
			return
		}
		if (mode === 'port') {
			state.config.promptKind = 'port'
			set(String(state.config.ollamaPort || 11434))
			updateProviderNotice()
			return
		}
		if (mode === 'save_provider') return saveProviderChoice()
		if (mode.startsWith('hertz_')) return runHertzAction(mode)
		if (mode === 'outside_dismiss') {
			if (state.config.serviceEditId) {
				state.config.serviceEditId = ''
				set('')
				state.notice = 'Cancelled.'
				onChange()
				return
			}
			if (state.config.promptKind) {
				state.config.promptKind = ''
				set('')
				onChange()
				return
			}
			return activate('back')
		}
		if (mode === 'services_toggle') {
			state.config.servicesOpen = state.config.servicesOpen === false
			if (!state.config.servicesOpen) {
				state.config.serviceExpanded = ''
				state.config.serviceEditId = ''
				set('')
			}
			const rows = buildConfigRows(state)
			const hdrIdx = rows.findIndex(r => r.kind === 'services_header')
			if (hdrIdx >= 0) state.config.selected = hdrIdx
			onChange()
			return
		}
		if (mode.startsWith('svc_toggle:')) {
			const sid = mode.slice(11)
			return toggleServiceExpanded(sid)
		}
		if (mode.startsWith('svc_field:')) {
			const parts = mode.slice(10).split(':')
			const sid = parts[0] || ''
			const fld = parts[1] || 'url'
			if (sid) {
				state.config.servicesOpen = true
				state.config.serviceExpanded = sid
				if (state.mode === 'config') {
					const rows = buildConfigRows(state)
					const idx = rows.findIndex(r => r.kind === 'svc_field' && r.service === sid && r.field === fld)
					if (idx >= 0) state.config.selected = idx
				} else if (state.mode === 'services') {
					const rows = buildServiceAccordionRows(state.config)
					const idx = rows.findIndex(r => r.kind === 'svc_field' && r.service === sid && r.field === fld)
					if (idx >= 0) state.config.serviceIndex = idx
				}
				return startEditServiceField(sid, fld)
			}
			return
		}
		if (mode === 'services_refresh') return state.mode === 'config' ? refreshServicesInPlace() : openServicesConfig(state.config.returnMode)
		if (mode === 'service_edit') {
			const rows = buildServiceAccordionRows(state.config)
			const r = rows[Math.max(0, Math.min(rows.length - 1, state.config.serviceIndex || 0))]
			if (r?.kind === 'svc_field') return startEditServiceField(r.service, r.field)
			if (r?.kind === 'service' && r.expandable) return toggleServiceExpanded(r.id)
			return startEditSelectedService()
		}
		if (mode === 'service_mode') return cycleSelectedServiceMode()
		if (mode === 'service_token') return startEditFerriculaToken()
		if (mode.startsWith('svc:')) {
			const sid = mode.slice(4)
			return toggleServiceExpanded(sid)
		}
		if (mode.startsWith('cfg:')) {
			const target = mode.slice(4)
			return activate(target)
		}
		if (mode === 'check_mail') {
			return wakeForMail('', '', true)
		}
		if (mode === 'configure') {
			if (inlineConfig) return openConfigHub(state.mode === 'chat' ? 'chat' : 'pick')
			return choose('configure', '')
		}
		if (state.mode !== 'pick' && state.mode !== 'chat' && !['config', 'provider', 'hertz', 'services', 'add_profile'].includes(state.mode)) {
			if (mode === 'web_bookmark') return toggleBookmarkSelectedWeb()
			if (mode === 'web_crawl') {
				const target = (state.choiceIndex >= 0 ? state.choices[state.choiceIndex] : state.input.trim()) || state.input.trim()
				if (!target) { state.notice = 'Type or select a URL to crawl.'; onChange(); return }
				switchTo('chat')
				return runBangCrawl(target)
			}
			if (mode === 'web_filter_toggle') {
				state.web.filter = state.web.filter === 'bookmarks' ? 'all' : 'bookmarks'
				state.loadingOptions = true
				onChange()
				try {
					const available = await loadWebArchiveChoices(state.input.trim() && !looksLikeUrl(state.input.trim()) ? state.input.trim() : '')
					applyChoicesList(available)
					state.notice = state.web.filter === 'bookmarks' ? 'Showing ★ Bookmarked pages · Tab for all' : 'Showing all saved, crawled & recent pages · Tab for ★ Bookmarks'
				} finally {
					state.loadingOptions = false
					onChange()
				}
				return
			}
			if (mode === 'submit') return choose()
			if (mode.startsWith('option:')) {
				const n = Number(mode.slice(7))
				if (state.choices[n]) {
					if (state.choiceIndex === n && state.input === state.choices[n]) return choose()
					set(state.choices[n]); state.choiceIndex = n
				}
				return
			}
		}
		if (mode === 'update') {
			if (live) {
				switchTo('chat')
				state.selected = 6
				return send('Check my installed Hyperia version against https://deepbluedynamics.com/api/hyperia/version and tell me if a newer version is available.')
			}
			return choose('update', '')
		}
		if (mode === 'dashboard') return choose(mode, '')
		if (mode === 'chat') {
			state.config.serviceEditId = ''
			state.config.promptKind = ''
			switchTo('chat')
			return
		}
		if (!modes.includes(mode)) return
		switchTo(mode)
		const id = generation
		if (mode === 'shell' || mode === 'agent') set(state[mode] || (live ? '' : initial[mode]))
		else if (mode === 'restore' && state.restore) set(state.restore)
		const initialText = state.input
		state.loadingOptions = true
		onChange()
		try {
			const available = mode === 'web' ? await loadWebArchiveChoices('') : await options(mode, live)
			if (id !== generation || state.mode !== mode || state.busy || !Array.isArray(available)) return
			applyChoicesList(available)
			if (state.input === initialText && state.choices.length &&
				((mode === 'restore' && !state.choices.includes(state.input)) || (live && mode !== 'web' && !state.choices.includes(state.input)))) set(state.choices[0])
			state.choiceIndex = state.choices.indexOf(state.input)
		} catch { /* An unavailable catalog never blocks a typed profile. */ } finally {
			if (id === generation) {
				state.loadingOptions = false
				onChange()
			}
		}
	}
	async function choose(mode = state.mode, value = state.input.trim()) {
		const update = mode === 'update'
		if (modes.includes(mode) && !update && !value) {
			state.notice = mode === 'restore' ? 'Enter a workspace name.' : mode === 'web' ? 'Enter a URL.' : 'Enter a profile.'
			return
		}
		if (update) {
			switchTo('chat')
			state.selected = 5
			record('user', 'Is there a newer version of Hyperia?')
			record('tool', 'Check installed and published versions')
		}
		state.busy = true
		state.busyLabel = update
			? 'Checking for updates…'
			: mode === 'restore'
				? `Restoring ${value}…`
				: live
					? (value ? `Opening ${value}…` : 'Opening…')
					: (value ? `Previewing ${value}…` : 'Previewing…')
		state.notice = ''
		onChange()
		try {
			const result = await open(mode, value, live)
			if (update) record('assistant', result)
			else if (state.mode !== 'add_profile') {
				if (mode === 'shell' || mode === 'agent') state[mode] = value
				if (mode === 'restore') state.restore = value
				if (result !== null && result !== undefined) {
					switchTo('pick')
					state.notice = single(result)
				}
			}
		} catch (error) {
			if (update) record('error', error.message || 'Could not check updates.')
			else state.notice = single(error.message || 'Could not open pane.')
		} finally {
			state.busy = false
			state.busyLabel = ''
			if (update) state.notice = readyNotice
			onChange()
		}
	}
	function edit(text, name, ctrl) {
		const {input, cursor} = state
		const before = input.slice(0, cursor), after = input.slice(cursor)
		if (ctrl && name === 'u') { set(''); return }
		if ((ctrl && name === 'a') || name === 'home') { state.cursor = 0; return }
		if ((ctrl && name === 'e') || name === 'end') { state.cursor = input.length; return }
		if (name === 'left' || name === 'backspace') {
			const p = segmenter.segment(input).containing(cursor - 1)?.index ?? 0
			if (name === 'left') state.cursor = p
			else set(input.slice(0, p) + after, p)
		} else if (name === 'right' || name === 'delete') {
			const p = cursor + (segmenter.segment(input).containing(cursor)?.segment.length || 0)
			if (name === 'right') state.cursor = p
			else set(before + input.slice(p), cursor)
		} else if (name === 'up' || name === 'down') {
			if (widget) return
			if (state.mode !== 'chat') {
				const n = state.choices.length
				if (n === 0) return
				const prev = state.choices.indexOf(input)
				const next = prev < 0 ? (name === 'up' ? n - 1 : 0) : (prev + (name === 'up' ? -1 : 1) + n) % n
				set(state.choices[next])
				return
			}
			if (recall === past.length) draft = input
			recall = clamp(recall + (name === 'up' ? -1 : 1), 0, past.length)
			set(past[recall] ?? draft)
		} else if (text && !ctrl && input.length + text.length <= 8192) {
			set(before + text + after, cursor + text.length)
		}
	}
	function key(ch, k = {}, page = 10) {
		const {name, ctrl, meta} = k
		const enter = name === 'return' || name === 'enter'
		if (name === 'paste-start') { paste = true; return }
		if (name === 'paste-end') { paste = false; return }
		if (paste) {
			if (state.busy && !widget) return
			if (widget) {
				if (widget.kind === 'input' || widget.kind === 'form' || widget.kind === 'picker') {
					if (!enter && name !== 'tab' && !ctrl && !meta && ch && !ch.includes('\x1b')) edit(single(ch))
					if (widget.kind === 'form') syncWidgetField()
				}
				return
			}
			if (state.mode === 'pick') switchTo('chat')
			if (enter || name === 'tab') edit(' ')
			else if (!ctrl && !meta && ch && !ch.includes('\x1b')) edit(single(ch))
			if (state.mode === 'add_profile') {
				syncAddField()
			} else if (state.mode === 'provider' && !state.config.promptKind) {
				computeProviderModels(state.config.provider, state.input)
				updateProviderNotice()
			} else {
				state.choiceIndex = state.choices.indexOf(state.input)
			}
			return
		}
		if (name === 'f2') { state.motion = !state.motion; return }
		if (name === 'f3') { state.menuAlign = state.menuAlign === 'center' ? 'left' : 'center'; return }
		if (name === 'f4' && state.mode === 'chat') { toggleHistoryView(); return }
		if (state.mode === 'chat' && (name === 'pageup' || name === 'pagedown')) {
			state.scroll = Math.max(0, state.scroll + (name === 'pageup' ? page : -page))
			return
		}
		if (state.busy && !widget) {
			if (name === 'escape') return stop()
			return
		}
		const text = !ctrl && !meta && ch && !ch.includes('\x1b') ? single(ch) : ''

		// ── Active inline Ghost widget (show_input / show_picker / show_button / show_form) ──
		if (widget) {
			if (name === 'escape') return respond(true)
			if (widget.kind === 'input') {
				if (enter) return respond(false)
				edit(text, name, ctrl)
				return
			}
			if (widget.kind === 'button') {
				if (enter) return respond(false)
				if (!state.input && text.toLowerCase() === 'y') return respond(false)
				if (!state.input && text.toLowerCase() === 'n') return respond(true)
				edit(text, name, ctrl)
				return
			}
			if (widget.kind === 'picker') {
				const n = widget.options.length
				if ((name === 'up' || name === 'down') && n > 0) {
					widget.selected = (widget.selected + (name === 'up' ? -1 : 1) + n) % n
					set('')
					return
				}
				if (enter) return respond(false)
				edit(text, name, ctrl)
				const typed = Number(state.input.trim())
				if (Number.isInteger(typed) && typed >= 1 && typed <= n) widget.selected = typed - 1
				return
			}
			if (widget.kind === 'form') {
				if (ctrl && name === 's') return respond(false)
				if (name === 'down' || (name === 'tab' && !k.shift)) {
					focusWidgetField(widget.fieldIndex + 1)
					return
				}
				if (name === 'up' || (name === 'tab' && k.shift)) {
					focusWidgetField(widget.fieldIndex - 1)
					return
				}
				if (enter) {
					syncWidgetField()
					if (widget.fieldIndex < widget.fields.length - 1) {
						focusWidgetField(widget.fieldIndex + 1)
						return
					}
					return respond(false)
				}
				edit(text, name, ctrl)
				syncWidgetField()
				return
			}
			return
		}

		// ── /config unified hub + collapsible Local Services accordion ───────
		if (state.mode === 'config') {
			if (state.config.serviceEditId) {
				if (name === 'escape') {
					state.config.serviceEditId = ''
					set('')
					state.notice = 'Cancelled.'
					onChange()
					return
				}
				if (enter) return saveServiceEdit()
				return edit(text, name, ctrl)
			}
			if (name === 'escape') return activate('back')
			const rows = buildConfigRows(state)
			const n = Math.max(1, rows.length)
			state.config.selected = Math.max(0, Math.min(n - 1, state.config.selected || 0))
			const cur = rows[state.config.selected]
			if (name === 'up' || (ctrl && name === 'p')) {
				state.config.selected = (state.config.selected + n - 1) % n
				onChange()
				return
			}
			if (name === 'down' || (ctrl && name === 'n')) {
				state.config.selected = (state.config.selected + 1) % n
				onChange()
				return
			}
			if (name === 'left') {
				if (cur?.kind === 'svc_field' || (cur?.kind === 'service' && cur.expanded)) {
					const sid = cur.kind === 'svc_field' ? cur.service : cur.id
					state.config.serviceExpanded = ''
					const nextRows = buildConfigRows(state)
					const idx = nextRows.findIndex(r => r.kind === 'service' && r.id === sid)
					if (idx >= 0) state.config.selected = idx
					onChange()
					return
				}
				if (cur?.kind === 'services_header' && cur.open) {
					return activate('services_toggle')
				}
			}
			if (name === 'right') {
				if (cur?.kind === 'services_header' && !cur.open) return activate('services_toggle')
				if (cur?.kind === 'service' && cur.expandable && !cur.expanded) return toggleServiceExpanded(cur.id)
			}
			if (enter || (ch === ' ' && (cur?.kind === 'toggle_danger' || cur?.kind === 'svc_field' && cur.cycle))) {
				if (!cur) return
				if (cur.kind === 'hub') return activate(cur.id)
				if (cur.kind === 'toggle_danger') return toggleN8Danger()
				if (cur.kind === 'services_header') return activate('services_toggle')
				if (cur.kind === 'service') return toggleServiceExpanded(cur.id)
				if (cur.kind === 'svc_field') return startEditServiceField(cur.service, cur.field)
				return
			}
			if (text === '1') return activate('provider')
			if (text === '2') return activate('hertz')
			if (text === '3') {
				state.config.servicesOpen = true
				const nextRows = buildConfigRows(state)
				const idx = nextRows.findIndex(r => r.kind === 'service')
				if (idx >= 0) state.config.selected = idx
				onChange()
				return
			}
			if (text.toLowerCase() === 'p') return activate('provider')
			if (text.toLowerCase() === 'h') return activate('hertz')
			if (text.toLowerCase() === 'd' || ch === ' ') return toggleN8Danger()
			if (text.toLowerCase() === 'r') return refreshServicesInPlace()
			if (text.toLowerCase() === 'm' && (cur?.kind === 'service' || cur?.kind === 'svc_field')) return cycleSelectedServiceMode()
			if (text.toLowerCase() === 't') return startEditFerriculaToken()
			if (text.toLowerCase() === 'e' && (cur?.kind === 'service' || cur?.kind === 'svc_field')) return startEditSelectedService()
			return
		}

		// ── /provider interactive view ───────────────────────────────────────
		if (state.mode === 'provider') {
			const c = state.config
			if (name === 'escape') {
				if (c.promptKind) { c.promptKind = ''; set(''); updateProviderNotice(); return }
				return activate('back')
			}
			if (c.providerStep === 'providers') {
				const list = c.providerList || []
				if ((name === 'up' || name === 'down' || name === 'pageup' || name === 'pagedown') && list.length) {
					const step = name === 'pageup' || name === 'pagedown' ? Math.max(1, page) : 1
					const dir = name === 'up' || name === 'pageup' ? -1 : 1
					c.providerIndex = name === 'pageup' || name === 'pagedown'
						? clamp(c.providerIndex + dir * step, 0, list.length - 1)
						: (c.providerIndex + dir + list.length) % list.length
					return
				}
				if (enter && list[c.providerIndex]) {
					return selectConfigProvider(list[c.providerIndex].id, true)
				}
				if (text.toLowerCase() === 'd' || ch === ' ') {
					return toggleN8Danger()
				}
				const num = Number(text)
				if (num >= 1 && num <= list.length) {
					return selectConfigProvider(list[num - 1].id, true)
				}
				return
			}
			if (enter) return saveProviderChoice()
			if (!c.promptKind) {
				if (ctrl && name === 'p' && c.provider === 'ollama') return activate('port')
				if (!state.input && text.toLowerCase() === 'l' && c.models[c.modelIndex]?.levels?.length) {
					return cycleEffortLevel()
				}
				if (!state.input && c.provider.startsWith('n8:') && (text.toLowerCase() === 'd' || ch === ' ')) {
					return toggleN8Danger()
				}
				if (!state.input && text.toLowerCase() === 'c' && c.models[c.modelIndex]?.id) {
					return openModelSettings(c.models[c.modelIndex].id, 'provider')
				}
				if (!state.input && (text.toLowerCase() === 'p' || text.toLowerCase() === 'b')) {
					return runProviderTerminalAction()
				}
				if (name === 'up' || name === 'down' || name === 'pageup' || name === 'pagedown') {
					const n = c.models.length
					if (n > 0) {
						const step = name === 'pageup' || name === 'pagedown' ? Math.max(1, page) : 1
						const dir = name === 'up' || name === 'pageup' ? -1 : 1
						c.modelIndex = name === 'pageup' || name === 'pagedown'
							? clamp(c.modelIndex + dir * step, 0, n - 1)
							: (c.modelIndex + dir + n) % n
						updateProviderNotice()
					}
					return
				}
			}
			edit(text, name, ctrl)
			if (!c.promptKind) {
				computeProviderModels(c.provider, state.input)
				updateProviderNotice()
			}
			return
		}

		// ── /hertz interactive view ──────────────────────────────────────────
		if (state.mode === 'hertz') {
			const c = state.config
			if (name === 'escape') {
				if (c.promptKind) { c.promptKind = ''; set(''); return }
				return activate('back')
			}
			if (c.promptKind === 'hertz_url') {
				if (enter) return runHertzAction('hertz_save_url')
				edit(text, name, ctrl)
				return
			}
			const low = text.toLowerCase()
			if (low === 'm') return runHertzAction('hertz_mint')
			if (low === 'r') return runHertzAction('hertz_rotate')
			if (low === 'c') return runHertzAction('hertz_copy_token')
			if (low === 'e') return runHertzAction('hertz_copy_env')
			if (low === 'b') return runHertzAction('hertz_bind')
			if (low === 'u') return runHertzAction('hertz_url')
			return
		}

		// ── /sessions view ───────────────────────────────────────────────────
		if (state.mode === 'sessions') {
			if (name === 'escape') return activate('back')
			if (name === 'tab') return activate('sessions:toggle')
			const rows = filteredSessionRows()
			if (name === 'up' || name === 'down' || name === 'pageup' || name === 'pagedown') {
				const n = rows.length
				if (n > 0) {
					const dir = name === 'up' || name === 'pageup' ? -1 : 1
					const step = name === 'pageup' || name === 'pagedown' ? Math.max(1, page) : 1
					state.session.index = name === 'pageup' || name === 'pagedown'
						? clamp(state.session.index + dir * step, 0, n - 1)
						: (state.session.index + dir + n) % n
				}
				return
			}
			if (enter) {
				const item = rows[state.session.index]
				if (state.session.view === 'workspaces') {
					const typedPath = state.input.trim()
					if (!item && typedPath) return switchDirectory(typedPath)
					if (item) return selectWorkspaceInSessions(item)
					return
				}
				if (!item) return createNewSession()
				return resumeSelectedSession(item)
			}
			if (!state.input && text.toLowerCase() === 'n') return createNewSession()
			if (!state.input && text.toLowerCase() === 'p') return mutateSelectedWorkspace('pin')
			if (!state.input && text.toLowerCase() === 'f') return mutateSelectedWorkspace('forget')
			edit(text, name, ctrl)
			state.session.index = 0
			return
		}

		// ── Per-model settings editor (`C` in /provider or /model-config) ────
		if (state.mode === 'model_settings') {
			const ms = state.modelSettings
			if (name === 'escape') return activate('back')
			if (name === 'up') {
				ms.index = (ms.index + MODEL_SETTING_FIELDS.length - 1) % MODEL_SETTING_FIELDS.length
				return
			}
			if (name === 'down' || name === 'tab') {
				ms.index = (ms.index + 1) % MODEL_SETTING_FIELDS.length
				return
			}
			if (enter || ch === ' ' || name === 'right') {
				cycleModelSetting(1)
				return
			}
			if (name === 'left') {
				cycleModelSetting(-1)
				return
			}
			if ((ctrl && name === 's') || text.toLowerCase() === 's') {
				void saveModelSettings(false)
				return
			}
			if (text.toLowerCase() === 'r') {
				void saveModelSettings(true)
				return
			}
			return
		}

		// ── Tier 2 live telemetry monitor (!monitor / /monitor) ──────────────
		if (state.mode === 'monitor') {
			if (name === 'escape' || text.toLowerCase() === 'q') {
				stopMonitor()
				return switchTo(state.monitor.returnMode || 'chat')
			}
			if (text.toLowerCase() === 'r') {
				void refreshMonitor()
				return
			}
			return
		}

		// ── Phase 5 Directory-Scoped Evolving Toolbox (/toolbox, !apps) ──────
		if (state.mode === 'toolbox') {
			if (name === 'escape' || text.toLowerCase() === 'q') {
				return switchTo(state.toolbox.returnMode || 'chat')
			}
			const apps = toolboxAppsList()
			if (name === 'down' || (ctrl && name === 'n')) {
				if (apps.length) state.toolbox.index = (state.toolbox.index + 1) % apps.length
				onChange()
				return
			}
			if (name === 'up' || (ctrl && name === 'p')) {
				if (apps.length) state.toolbox.index = (state.toolbox.index + apps.length - 1) % apps.length
				onChange()
				return
			}
			if (enter) {
				const app = apps[state.toolbox.index]
				if (app) void dispatchOllayaApp('', app.id)
				return
			}
			if (text.toLowerCase() === 'r') {
				void refreshToolbox()
				return
			}
			if (text.toLowerCase() === 'x') {
				void exportToolboxMcp()
				return
			}
			return
		}
		if (state.mode === 'services') {
			if (state.config.serviceEditId) {
				if (name === 'escape') {
					state.config.serviceEditId = ''
					set('')
					state.notice = 'Cancelled.'
					onChange()
					return
				}
				if (enter) return saveServiceEdit()
				return edit(text, name, ctrl)
			}
			if (name === 'escape') return activate('back')
			const rows = buildServiceAccordionRows(state.config)
			const n = Math.max(1, rows.length)
			state.config.serviceIndex = Math.max(0, Math.min(n - 1, state.config.serviceIndex || 0))
			const cur = rows[state.config.serviceIndex]
			if (name === 'down' || (ctrl && name === 'n')) {
				state.config.serviceIndex = (state.config.serviceIndex + 1) % n
				onChange()
				return
			}
			if (name === 'up' || (ctrl && name === 'p')) {
				state.config.serviceIndex = (state.config.serviceIndex + n - 1) % n
				onChange()
				return
			}
			if (name === 'left' && (cur?.kind === 'svc_field' || (cur?.kind === 'service' && cur.expanded))) {
				const sid = cur.kind === 'svc_field' ? cur.service : cur.id
				state.config.serviceExpanded = ''
				const nextRows = buildServiceAccordionRows(state.config)
				const idx = nextRows.findIndex(r => r.kind === 'service' && r.id === sid)
				if (idx >= 0) state.config.serviceIndex = idx
				onChange()
				return
			}
			if (name === 'right' && cur?.kind === 'service' && cur.expandable && !cur.expanded) {
				return toggleServiceExpanded(cur.id)
			}
			if (enter) {
				if (cur?.kind === 'svc_field') return startEditServiceField(cur.service, cur.field)
				if (cur?.kind === 'service' && cur.expandable) return toggleServiceExpanded(cur.id)
				return startEditSelectedService()
			}
			if (text.toLowerCase() === 'e') return startEditSelectedService()
			if (text.toLowerCase() === 'm') return cycleSelectedServiceMode()
			if (text.toLowerCase() === 't') return startEditFerriculaToken()
			if (text.toLowerCase() === 'r') return activate('services_refresh')
			return
		}
		// ── In-TUI Add Custom Agent / Shell form ─────────────────────────────
		if (state.mode === 'add_profile') {
			const ap = state.addProfile
			if (name === 'escape') return activate('back')
			if (ctrl && name === 's') return submitAddProfile()
			if (ctrl && name === 'd') return deleteEditingProfile()
			ap.confirmDelete = false
			if (name === 'down' || (name === 'tab' && !k.shift)) {
				focusAddField(ap.fieldIndex + 1)
				return
			}
			if (name === 'up' || (name === 'tab' && k.shift)) {
				focusAddField(ap.fieldIndex - 1)
				return
			}
			if (enter) {
				syncAddField()
				if (!ap.fields.name.trim()) {
					focusAddField(0)
					state.notice = 'Profile name is required.'
					onChange()
					return
				}
				if (ap.fieldIndex === 0 && !ap.originalName) {
					focusAddField(1)
					return
				}
				return submitAddProfile()
			}
			edit(text, name, ctrl)
			syncAddField()
			return
		}

		if (name === 'escape') {
			if (widget) return respond(true)
			switchTo('pick')
			return
		}
		if (enter && widget) return respond()
		if (state.mode === 'pick') {
			const shortcut = shortcuts[text.toLowerCase()]
			if (name === 'up' || name === 'left') state.selected = (state.selected + modes.length - 1) % modes.length
			else if (name === 'down' || name === 'right') state.selected = (state.selected + 1) % modes.length
			else if (name === 'tab') switchTo('chat')
			else if (enter || shortcut) return activate(shortcut || modes[state.selected])
			else if (text) { switchTo('chat'); edit(text) }
			return
		}
		if (state.mode === 'web' && ctrl && name === 'b') {
			return toggleBookmarkSelectedWeb()
		}
		if (state.mode === 'web' && ctrl && name === 'k') {
			return activate('web_crawl')
		}
		if (state.mode === 'web' && name === 'tab') {
			return activate('web_filter_toggle')
		}
		if ((state.mode === 'shell' || state.mode === 'agent') && ctrl && name === 'e') {
			return openEditSelectedProfile()
		}
		if ((state.mode === 'shell' || state.mode === 'agent') && ctrl && name === 'n') {
			return activate(state.mode === 'shell' ? 'add_shell' : 'add_agent')
		}
		if (state.mode !== 'chat' && (name === 'pageup' || name === 'pagedown')) {
			const n = state.choices.length
			if (n > 0) {
				const step = Math.max(1, page)
				const cur = state.choiceIndex >= 0 ? state.choiceIndex : 0
				const next = clamp(cur + (name === 'pageup' ? -step : step), 0, n - 1)
				set(state.choices[next])
				state.choiceIndex = next
			}
			return
		}
		if (enter && state.mode === 'web') {
			const raw = state.input.trim()
			if (live && raw && state.choiceIndex < 0 && !looksLikeUrl(raw)) {
				state.loadingOptions = true
				onChange()
				return loadWebArchiveChoices(raw).then(available => {
					applyChoicesList(available)
					state.notice = available.length ? `Matched ${available.length} saved/crawled page${available.length === 1 ? '' : 's'} for "${raw}"` : `No saved pages matched "${raw}"`
				}).finally(() => {
					state.loadingOptions = false
					onChange()
				})
			}
			return choose()
		}
		if (enter) return state.mode === 'chat' ? send() : choose()
		edit(text, name, ctrl)
		state.choiceIndex = state.choices.indexOf(state.input)
	}
	function setDefaults(patch = {}) {
		let changed = false
		for (const k of ['shell', 'agent', 'restore', 'restoreTitle']) {
			if (patch[k] !== undefined && state[k] !== patch[k]) {
				state[k] = patch[k]
				changed = true
			}
		}
		if (changed) onChange()
	}
	function wakeForMail(from = '', subject = '', manual = false) {
		if (active || state.busy || widget) {
			if (!manual) state.mail.pendingWake = true
			return
		}
		if (state.mode !== 'chat') switchTo('chat')
		const cleanFrom = single(from || '')
		const cleanSubj = single(subject || '')
		if (!manual) {
			const detail = cleanFrom
				? ` from ${cleanFrom}${cleanSubj ? ` — "${cleanSubj}"` : ''}`
				: (cleanSubj ? ` — "${cleanSubj}"` : '')
			record('info', `✉️ Mail arrived${detail} · waking Ghost…`)
		}
		const prompt = cleanFrom
			? `[Hyperia Mail] New unread mail arrived from ${cleanFrom}${cleanSubj ? ` (subject: "${cleanSubj}")` : ''}. Open the messaging door if needed, call msg_check to read it, and respond appropriately.`
			: '[Hyperia Mail] Check my unread mailbox (open the messaging door if needed, call msg_check) and summarize or respond to any unread messages.'
		return send(prompt)
	}
	function handleMailboxEvent(payload, allowAutoWake = false) {
		if (!payload || typeof payload !== 'object') return
		const nextUnread = Math.max(0, Math.floor(Number(payload.unread ?? state.mail.unread) || 0))
		state.mail.unread = nextUnread
		const incoming = Boolean(payload.incoming)
		const msgId = single(payload.messageId || '')
		const from = single(payload.from || '')
		const subject = single(payload.subject || '')
		if (incoming && (!msgId || msgId !== state.mail.lastMessageId)) {
			if (msgId) state.mail.lastMessageId = msgId
			if (from) state.mail.lastFrom = from
			if (subject) state.mail.lastSubject = subject
			if (allowAutoWake) {
				const canWakeNow =
					!active &&
					!state.busy &&
					!widget &&
					(state.mode === 'chat' || state.mode === 'pick') &&
					!state.input.trim()
				if (canWakeNow) {
					state.mail.pendingWake = false
					void wakeForMail(from, subject)
					return
				}
				state.mail.pendingWake = true
				state.notice = `✉️ New mail${from ? ` from ${from}` : ''}${subject ? `: "${subject.slice(0, 48)}"` : ''} · will check when free`
			}
		} else if (nextUnread === 0) {
			state.mail.pendingWake = false
		}
		onChange()
	}
	function notifyApproval(message, allowed = true) {
		const text = single(message || '')
		if (!text) return
		state.notice = text
		// Never splice an approval row into the middle of a streaming assistant turn;
		// buffer it and flush right after the turn completes.
		if (active || state.busy) {
			pendingApprovals.push({text, allowed})
		} else {
			record(allowed ? 'info' : 'error', text)
		}
		onChange()
	}
	return {state, key, connect, stop, detach, notifyApproval, handleMailboxEvent, activate, setDefaults, openAddProfile, syncWorkspace}
}
