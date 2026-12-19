// Shared pure TUI controller for both Node (`hyperia tui`) and Electron xterm.js picker panes.
// Zero Node-only imports so it runs identically in Node 22+ and Electron's renderer.

const modes = ['web', 'shell', 'agent', 'restore', 'chat', 'update']
const shortcuts = {w: 'web', s: 'shell', a: 'agent', r: 'restore', u: 'update', d: 'dashboard', c: 'configure'}
const initial = {web: '', shell: 'PowerShell 7', agent: 'Claude Code', restore: '', chat: '', pick: ''}
const warning = 'Shared Ghost · tools can act without confirmation'
const example = 'What’s blocking Antigravity?'
const segmenter = new Intl.Segmenter(undefined, {granularity: 'grapheme'})

// Pure ANSI/VT control sequence stripper (equivalent to node:util stripVTControlCharacters).
const stripAnsi = value =>
	String(value ?? '').replace(/\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[PX^_][^\x1b]*\x1b\\|[@-Z\\-_])/g, '')

// Nothing returned by a model, tool or pasted input may control the terminal.
export const clean = value => stripAnsi(value).replace(/[\x00-\x09\x0b-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069]/g, '')
export const single = value => clean(value).replaceAll('\n', ' ')
const clamp = (n, min, max) => Math.max(min, Math.min(max, n))
const timeout = ms => AbortSignal.timeout(ms)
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
	for (const key of ['pane', 'pane_id', 'door', 'profile', 'to_label', 'title']) {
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
	/** @type {string | (() => string)} */
	sidecarOrigin = 'http://localhost:9800',
	/** @type {(mode: string, value: string, live: boolean) => Promise<string | null | undefined>} */
	open = async (_mode, _value, _live) => 'Preview only.',
	/** @type {(mode: string, live: boolean) => Promise<string[]>} */
	options = async (_mode, _live) => [],
	initialState = {},
	onChange = () => {}
} = {}) {
	const state = {
		mode: 'pick',
		selected: 4,
		input: '',
		cursor: 0,
		history: [],
		live,
		choices: [],
		choiceIndex: -1,
		provider: live ? '' : 'ollama',
		model: live ? 'Checking…' : 'qwen3:8b',
		busy: false,
		waiting: false,
		notice: live ? warning : '',
		motion,
		scroll: 0,
		...initialState
	}
	const resolveOrigin = () => (typeof sidecarOrigin === 'function' ? sidecarOrigin() : sidecarOrigin)
	const url = live ? resolveOrigin() + '/api/ghost/' : null
	let past = [], recall = 0, draft = '', savedChat = '', active = null, widget = null, paste = false, probe = 0
	let generation = 0, readyNotice = live ? warning : ''

	function record(kind, text) {
		state.history.push({kind, text: clean(text)})
		if (state.history.length > 160) state.history.splice(0, state.history.length - 160)
	}
	function set(text, at = text.length) {
		state.input = text
		state.cursor = at
	}
	function switchTo(mode) {
		generation++
		if (state.mode === 'chat') savedChat = state.input
		state.mode = mode
		if (mode !== 'pick') state.selected = modes.indexOf(mode)
		state.choices = []
		state.choiceIndex = -1
		state.scroll = 0
		state.notice = mode === 'chat' || mode === 'pick' ? readyNotice : ''
		set(mode === 'chat' ? savedChat : initial[mode])
	}
	async function fetchGhost(path, opts = {}) {
		const response = await fetch(url + path, {redirect: 'error', ...opts})
		if (!response.ok) throw new PublicError('Hyperia returned HTTP ' + response.status + '.')
		return response
	}
	const post = (path, body, signal = timeout(3000)) => fetchGhost(path, {
		method: 'POST', headers: {'content-type': 'application/json'}, body: JSON.stringify(body), signal,
	})
	async function check(signal) {
		const id = ++probe
		const dbg = await (await fetchGhost('debug', {signal})).json()
		const {state: status, provider, model} = dbg
		const prov = typeof provider === 'string' ? provider.trim().toLowerCase() : ''
		if (!prov || prov === 'none' || typeof model !== 'string' || !model.trim()) {
			if (id === probe) {
				state.provider = ''
				state.model = 'Unconfigured'
			}
			throw new PublicError('Configure a Hyperia provider and model first (press C for Configure).')
		}
		const cleanModel = single(model).slice(0, 100)
		if (id === probe) {
			state.provider = single(prov).slice(0, 40)
			state.model = cleanModel
			readyNotice = warning
		}
		if (prov === 'ollama' && dbg.ollama_reachable === false) {
			const msg = 'Ollama isn’t reachable. Start Ollama (`ollama serve`) or press C (Configure) to pick a cloud provider.'
			if (id === probe) readyNotice = msg
			throw new PublicError(msg)
		}
		if (prov === 'ollama' && dbg.model_installed === false) {
			const installed = Array.isArray(dbg.installed_models) ? dbg.installed_models.map(single).filter(Boolean) : []
			const avail = installed.length
				? ' Installed: ' + installed.slice(0, 5).join(', ') + '.'
				: ''
			const msg = `Model '${cleanModel}' isn’t pulled in Ollama. Fix: run \`ollama pull ${cleanModel}\` (or \`ollama pull qwen3:8b\`), or press C to pick one.${avail}`
			if (id === probe) readyNotice = msg
			throw new PublicError(msg)
		}
		return status
	}
	async function connect() {
		if (!live) return
		try {
			await check(timeout(3500))
		} catch (error) {
			if (probe > 1) return
			if (state.model === 'Checking…') state.model = 'Offline'
			readyNotice = error instanceof PublicError ? error.message : 'Cannot reach the Hyperia sidecar.'
			if (!state.busy && ['pick', 'chat'].includes(state.mode)) state.notice = readyNotice
		}
		onChange()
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
	function showWidget(event) {
		const data = event.input || {}
		const id = event.id || data.id
		widget = {id, kind: event.kind}
		state.waiting = true
		if (event.kind === 'picker' && Array.isArray(data.options)) {
			widget.options = data.options
			record('info', single(data.prompt || 'Choose an option'))
			data.options.forEach((opt, i) => record('info', (i + 1) + '. ' + single(opt.label || opt.value)))
			state.notice = 'Type an option number · Enter send · Esc dismiss'
		} else if (event.kind === 'button') {
			record('info', single(data.hint || '') + ' ' + single(data.label || 'Confirm'))
			state.notice = 'Type yes and press Enter · Esc dismiss'
		} else if (event.kind === 'input' && data.kind !== 'password') {
			record('info', single(data.prompt || 'Input requested'))
			state.notice = 'Enter reply · Esc dismiss · visible input only'
		} else {
			widget.kind = 'unsupported'
			record('info', 'This widget requires the Hyperia desktop UI. Esc dismisses it.')
			state.notice = 'Esc dismiss'
		}
		state.scroll = 0
	}
	async function respond(dismissed = false) {
		if (!widget || widget.sending) return
		const current = widget
		let value = state.input
		if (!dismissed) {
			if (current.kind === 'picker') {
				const index = Number(value) - 1
				if (!Number.isInteger(index) || !current.options[index]) return
				value = current.options[index].value
			} else if (current.kind === 'button') {
				if (value.toLowerCase() !== 'yes') return
				value = 'clicked'
			} else if (current.kind !== 'input') return
		}
		current.sending = true
		try {
			const payload = dismissed ? {id: current.id, dismissed: true} : {id: current.id, value}
			const answer = await (await post('ui-response', payload)).json()
			if (!answer.ok) throw new Error()
			if (current !== widget) return
			set('')
			widget = null
			state.waiting = false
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
		if (status === 'running') throw new PublicError('Shared Ghost is already working. Try again later.')
		signal.throwIfAborted()
		state.notice = 'Esc stop'
		job.sent = true
		const response = await post('chat', {message}, signal)
		if (!response.headers.get('content-type')?.includes('text/event-stream')) throw new PublicError('Expected a Ghost event stream.')
		for await (const ev of events(response.body)) {
			if (job !== active || signal.aborted) return
			switch (ev.type) {
			case 'text_delta': {
				if (state.history.at(-1)?.kind !== 'assistant') record('assistant', '')
				const last = state.history.at(-1)
				last.text = (last.text + clean(ev.text)).slice(-64000)
				break
			}
			case 'tool_start':
				record('tool', single(ev.name).slice(0, 120))
				break
			case 'tool_result': {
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
				record('info', 'HTML widget available in Hyperia.')
				break
			case 'retrying':
				record('info', 'Provider retrying…')
				break
			case 'watercooler':
				record('info', 'Ghost paused.')
				break
			case 'error':
				throw new PublicError(single(ev.message || 'Ghost reported an error. Check your configured provider in /agent/config.').slice(0, 180))
			case 'done':
				return
			}
			onChange()
		}
		// Hyperia can close after a single text_delta on a local command.
		if (state.history.at(-1)?.kind === 'user') throw new PublicError('No response from Ghost.')
	}
	async function send() {
		const message = state.input.trim() || (!live ? example : '')
		if (!message || active || state.busy) return
		set('')
		savedChat = ''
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
		active = null
		widget = null
		state.waiting = false
		set('')
		state.busy = false
		state.notice = readyNotice
		onChange()
	}
	async function stop() {
		const job = active
		if (!job) return
		if (job.stopping) return job.stopping
		job.abort.abort()
		job.stopping = (async () => {
			if (job.sent) {
				try {
					await post('stop', {}, timeout(1400))
					record('info', 'Stop requested. A running tool may still finish.')
				} catch { record('error', 'Stop unconfirmed. Check the shared Ghost session.') }
			} else record('info', 'Stopped.')
			finish()
		})()
		return job.stopping
	}
	async function activate(mode) {
		if (!mode || state.busy || widget || paste) return
		if (mode === 'pick') return switchTo('pick')
		if (mode === 'motion') { state.motion = !state.motion; return }
		if (state.mode !== 'pick' && state.mode !== 'chat') {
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
		if (mode === 'update' || mode === 'dashboard' || mode === 'configure') return choose(mode, '')
		if (!modes.includes(mode)) return
		switchTo(mode)
		if (mode === 'chat') return
		const id = generation
		if (mode === 'shell' || mode === 'agent') set(state[mode] || (live ? '' : initial[mode]))
		else if (mode === 'restore' && state.restore) set(state.restore)
		const initialText = state.input
		try {
			const available = await options(mode, live)
			if (id !== generation || state.mode !== mode || state.busy || !Array.isArray(available)) return
			state.choices = available.filter(s => typeof s === 'string' && s && s === single(s))
			if (state.input === initialText && state.choices.length &&
				(mode === 'restore' || (live && mode !== 'web' && !state.choices.includes(state.input)))) set(state.choices[0])
			state.choiceIndex = state.choices.indexOf(state.input)
			onChange()
		} catch { /* An unavailable catalog never blocks a typed profile. */ }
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
		state.notice = update ? 'Checking…' : live ? 'Opening…' : 'Previewing…'
		onChange()
		try {
			const result = await open(mode, value, live)
			if (update) record('assistant', result)
			else {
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
			if (state.mode === 'pick') switchTo('chat')
			if (enter || name === 'tab') edit(' ')
			else if (!ctrl && !meta && ch && !ch.includes('\x1b')) edit(single(ch))
			state.choiceIndex = state.choices.indexOf(state.input)
			return
		}
		if (name === 'f2') { state.motion = !state.motion; return }
		if (state.mode === 'chat' && (name === 'pageup' || name === 'pagedown')) {
			state.scroll = Math.max(0, state.scroll + (name === 'pageup' ? page : -page))
			return
		}
		if (state.busy && !widget) {
			if (name === 'escape') return stop()
			return
		}
		if (name === 'escape') {
			if (widget) return respond(true)
			switchTo('pick')
			return
		}
		if (enter && widget) return respond()
		const text = !ctrl && !meta && ch && !ch.includes('\x1b') ? single(ch) : ''
		if (state.mode === 'pick') {
			const shortcut = shortcuts[text.toLowerCase()]
			if (name === 'up' || name === 'left') state.selected = (state.selected + modes.length - 1) % modes.length
			else if (name === 'down' || name === 'right') state.selected = (state.selected + 1) % modes.length
			else if (name === 'tab') switchTo('chat')
			else if (enter || shortcut) return activate(shortcut || modes[state.selected])
			else if (text) { switchTo('chat'); edit(text) }
			return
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
	return {state, key, connect, stop, activate, setDefaults}
}
