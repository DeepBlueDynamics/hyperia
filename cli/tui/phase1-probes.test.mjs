import test from 'node:test'
import assert from 'node:assert/strict'
import {controller} from './controller.mjs'
import {frame} from './screen.mjs'
import {createVtDecoder} from './vt-input.mjs'

const enter = app => app.key('\r', {name: 'return'})
const chars = row => Array.from(row, cell => cell?.[0] ?? ' ').join('')
const rows = (s, w, h) => frame(s, w, h, 0).grid.map(chars)

test('P02: restore keeps a valid saved default selection instead of clobbering with row 0', async () => {
	const app = controller({initialState: {restore: 'dbd-site'}, options: async () => ['other', 'dbd-site']})
	await app.activate('restore')
	assert.equal(app.state.input, 'dbd-site')
	assert.equal(app.state.choiceIndex, 1)
})

test('P03: filtered model Enter saves highlighted model ID, not the partial filter text', async () => {
	const app = controller({inlineConfig: true})
	await app.activate('provider')
	await app.activate('prov:ollama')
	for (const ch of 'glm') await app.key(ch, {name: ch})
	const highlighted = app.state.config.models[app.state.config.modelIndex]?.id
	assert.ok(highlighted?.startsWith('glm-'), 'expected a glm-* model in catalog')
	await enter(app)
	assert.equal(app.state.model, highlighted)
})

test('P05 & P06: narrow 44x14 keeps Esc back link separate from title and 220x220 reserves all rows', async () => {
	const app = controller({options: async () => ['Claude Code', 'Codex'], motion: false})
	await app.activate('agent')

	const small = frame(app.state, 44, 14, 0)
	const smallLines = small.grid.map(chars)
	const hit = small.hits.find(h => h.id === 'pick')
	assert.ok(hit, 'missing pick back-link hit')
	assert.ok(smallLines[hit.y].slice(hit.x, hit.x + hit.width).includes('Esc'), 'back-link overwritten: ' + smallLines[0])
	assert.ok(smallLines.some(l => l.includes('Harness profile')), 'missing Harness profile title')

	assert.equal(rows(app.state, 220, 220).length, 220)
})

test('P08: stateful VT decoder preserves split bracketed paste without leaking Enter', () => {
	const whole = createVtDecoder().feed('\x1b[200~hello\nthere\x1b[201~').map(e => e.key?.name)
	const dec = createVtDecoder()
	const split = ['\x1b[20', '0~hello\nthere\x1b[201~'].flatMap(c => dec.feed(c)).map(e => e.key?.name)
	assert.deepEqual(split, whole)
	assert.equal(split[0], 'paste-start')
	assert.equal(split.at(-1), 'paste-end')
})

test('P11 & P12: incomplete SSE EOF and done(stop_reason=error) both surface explicit error rows', async () => {
	const origFetch = globalThis.fetch
	const replay = async frames => {
		globalThis.fetch = async url => {
			const path = new URL(url).pathname
			if (path.endsWith('/debug')) {
				return Response.json({state: 'idle', provider: 'ollama', model: 'test-model', ollama_reachable: true, model_installed: true})
			}
			if (path.endsWith('/chat')) {
				const bytes = new TextEncoder().encode(frames.map(e => 'data: ' + JSON.stringify(e) + '\r\n\r\n').join(''))
				const body = new ReadableStream({
					start(s) {
						s.enqueue(bytes)
						s.close()
					}
				})
				return new Response(body, {headers: {'Content-Type': 'text/event-stream'}})
			}
			return new Response('{}', {status: 404})
		}
		const app = controller({live: true, sidecarOrigin: 'http://localhost:9800'})
		await app.activate('chat')
		await app.key('hi', {name: 'h'})
		await enter(app)
		return app.state.history
	}
	try {
		const partial = await replay([{type: 'text_delta', text: 'partial answer'}])
		assert.ok(partial.some(m => m.kind === 'error'), 'incomplete EOF must record an error')

		const errDone = await replay([{type: 'text_delta', text: 'partial'}, {type: 'done', stop_reason: 'error', turns: 1}])
		assert.ok(errDone.some(m => m.kind === 'error'), 'done with stop_reason=error must record an error')
	} finally {
		globalThis.fetch = origFetch
	}
})

test('Main picker shows Harness and Sessions cards, Harness excludes sessions, and directory switching updates saved count', async () => {
	const app = controller({
		motion: false,
		getWorkspace: () => 'C:\\Users\\kordl\\Code\\DeepBlueDynamics\\dbd-site',
		options: async () => ['Claude Code']
	})
	// Main picker shows Harness card and Sessions card mapped to active directory
	const mainFrame = frame(app.state, 90, 32, 0)
	const mainLines = mainFrame.grid.map(chars)
	assert.ok(mainLines.some(l => l.includes('Harness')), 'missing Harness card in picker')
	assert.ok(mainLines.some(l => l.includes('Sessions') && l.includes('dbd-site') && l.includes('0 saved sessions')), 'missing Sessions card with directory count')
	assert.ok(mainFrame.hits.some(h => h.id === 'sessions'), 'missing clickable sessions card hit')

	// Harness menu is strictly for external harnesses (no Ghost session row inside Harness)
	await app.activate('agent')
	const harnessLines = frame(app.state, 90, 32, 0).grid.map(chars)
	assert.ok(harnessLines.some(l => l.includes('Harness profile')), 'missing Harness profile title')
	assert.ok(!harnessLines.some(l => l.includes('Sessions ▾')), 'Harness menu must not include Ghost sessions')

	// Sessions card opens Sessions view and supports quick directory switching
	await app.activate('sessions')
	assert.equal(app.state.mode, 'sessions')
	const sf = frame(app.state, 90, 32, 0)
	assert.ok(sf.grid.map(chars).some(l => l.includes('Sessions · dbd-site')))

	// /cd switches directory quickly and updates Sessions card label
	await app.activate('chat')
	for (const ch of '/cd /workspace/hyperia') await app.key(ch, {name: ch})
	await enter(app)
	assert.equal(app.state.session.workspaceLabel, 'hyperia')
	await app.activate('pick')
	const updatedLines = frame(app.state, 90, 32, 0).grid.map(chars)
	assert.ok(updatedLines.some(l => l.includes('Sessions') && l.includes('hyperia')), 'Sessions card must reflect switched directory')

	// detach() must clear local active state without posting /api/ghost/stop
	let stopCalled = false
	const origFetch = globalThis.fetch
	globalThis.fetch = async url => {
		if (String(url).includes('/stop')) stopCalled = true
		return new Response('{}', {status: 200})
	}
	try {
		app.detach()
		assert.equal(stopCalled, false)
	} finally {
		globalThis.fetch = origFetch
	}
})

test('Ghost approval wake-up records notice in transcript, /cd keeps continuous multi-workspace session, and change_directory syncs host picker', async () => {
	const workspaceChanges = []
	const app = controller({
		motion: false,
		sessionId: 'pane-alpha',
		getWorkspace: () => '/workspace/hyperia',
		onWorkspaceChange: ws => workspaceChanges.push(ws)
	})
	app.notifyApproval('[Hyperia] Your request was approved (message:agent:nemesis8/n8-nimble-weasel).', true)
	assert.equal(app.state.history.at(-1)?.kind, 'info')
	assert.ok(app.state.history.at(-1)?.text.includes('approved'))
	assert.ok(app.state.notice.includes('approved'))

	// Switching directory keeps the same continuous session_id (multi-workspace) and notifies host picker
	const prevSid = app.state.session.id
	await app.activate('chat')
	for (const ch of '/cd /workspace/dbd-site') await app.key(ch, {name: ch})
	await enter(app)
	assert.equal(app.state.session.workspaceLabel, 'dbd-site')
	assert.equal(app.state.session.id, prevSid)
	assert.equal(workspaceChanges.at(-1), '/workspace/dbd-site')

	// External sync from the pane header directory picker updates TUI state without echoing back
	const beforeSync = workspaceChanges.length
	app.syncWorkspace('/workspace/ferricula-alpha')
	assert.equal(app.state.session.workspace, '/workspace/ferricula-alpha')
	assert.equal(app.state.session.workspaceLabel, 'ferricula-alpha')
	assert.equal(workspaceChanges.length, beforeSync)

	// Ghost tool_result for `change_directory` updates TUI workspace list AND notifies host directory picker
	const origFetch = globalThis.fetch
	globalThis.fetch = async url => {
		const u = String(url)
		if (u.includes('/api/ghost/debug')) {
			return Response.json({state: 'idle', provider: 'ollama', model: 'test-model', ollama_reachable: true, model_installed: true})
		}
		if (u.includes('/api/ghost/v2/workspaces')) {
			return Response.json({
				workspaces: [
					{id: 'ws-new', label: 'chonk.cpp', display_path: 'D:\\Code\\research\\chonk.cpp', current: true, session_count: 2, active_count: 0}
				]
			})
		}
		if (u.includes('/api/ghost/chat')) {
			const sse = [
				`data: ${JSON.stringify({type: 'tool_start', name: 'change_directory', id: 'tc1'})}\n\n`,
				`data: ${JSON.stringify({type: 'tool_result', id: 'tc1', name: 'change_directory', input: {path: 'D:\\Code\\research\\chonk.cpp'}, output: JSON.stringify({ok: true, workspace: 'D:\\Code\\research\\chonk.cpp', label: 'chonk.cpp', session_count: 2, active_count: 0})})}\n\n`,
				`data: ${JSON.stringify({type: 'done', stop_reason: 'end_turn'})}\n\n`
			].join('')
			return new Response(sse, {status: 200, headers: {'content-type': 'text/event-stream'}})
		}
		return Response.json({ok: true})
	}
	try {
		const liveChanges = []
		const liveApp = controller({
			live: true,
			motion: false,
			sessionId: 'pane-beta',
			getWorkspace: () => 'D:\\Code\\research',
			onWorkspaceChange: ws => liveChanges.push(ws)
		})
		await liveApp.connect()
		await liveApp.activate('chat')
		for (const ch of 'switch to chonk.cpp') await liveApp.key(ch, {name: ch})
		await enter(liveApp)
		assert.equal(liveApp.state.session.workspace, 'D:\\Code\\research\\chonk.cpp')
		assert.equal(liveApp.state.session.workspaceLabel, 'chonk.cpp')
		assert.equal(liveChanges.at(-1), 'D:\\Code\\research\\chonk.cpp')
		assert.equal(liveApp.state.session.workspaces.find(w => w.current)?.display_path, 'D:\\Code\\research\\chonk.cpp')
	} finally {
		globalThis.fetch = origFetch
	}
})

test('Inline Ghost widgets support password show_input (masked), show_form, arrow-key show_picker, and Enter show_button', async () => {
	const uiReplies = []
	let activeWriter = null
	const origFetch = globalThis.fetch
	globalThis.fetch = async (url, init = {}) => {
		const u = String(url)
		if (u.includes('/api/ghost/debug')) {
			return Response.json({state: 'idle', provider: 'ollama', model: 'test-model', ollama_reachable: true, model_installed: true})
		}
		if (u.includes('/api/ghost/ui-response')) {
			uiReplies.push(JSON.parse(init.body))
			return new Response(JSON.stringify({ok: true}), {status: 200, headers: {'content-type': 'application/json'}})
		}
		if (u.includes('/api/ghost/chat')) {
			const stream = new ReadableStream({
				start(ctrl) {
					activeWriter = {
						send(obj) { ctrl.enqueue(new TextEncoder().encode(`data: ${JSON.stringify(obj)}\n\n`)) },
						close() { ctrl.close() }
					}
				}
			})
			return new Response(stream, {status: 200, headers: {'content-type': 'text/event-stream'}})
		}
		return new Response('{}', {status: 200, headers: {'content-type': 'application/json'}})
	}
	try {
		const app = controller({live: true, sidecarOrigin: 'http://127.0.0.1:9800', motion: false})
		await app.activate('chat')
		for (const ch of 'wire steve') await app.key(ch, {name: ch})
		const turn = enter(app)
		for (let i = 0; i < 40 && !activeWriter; i++) await new Promise(r => setTimeout(r, 5))
		assert.ok(activeWriter, 'chat SSE stream should open')

		// 1. show_input(kind="password"): renders masked bullets, supports bracketed paste, never leaks secret
		activeWriter.send({type: 'show_widget', id: 'steve_tok', kind: 'input', input: {id: 'steve_tok', prompt: 'Steve operator token', kind: 'password'}})
		for (let i = 0; i < 40 && !app.state.widget; i++) await new Promise(r => setTimeout(r, 5))
		assert.equal(app.state.widget?.kind, 'input')
		assert.equal(app.state.widget?.masked, true)
		await app.key('', {name: 'paste-start'})
		for (const ch of 'tok-secret-999') await app.key(ch, {name: ch})
		await app.key('\r', {name: 'return'})
		await app.key('', {name: 'paste-end'})
		const pwdFrame = frame(app.state, 96, 28, 0)
		const pwdText = pwdFrame.grid.map(chars).join('\n')
		assert.ok(pwdText.includes('Steve operator token'), 'widget prompt should render inline')
		assert.ok(pwdText.includes('••••••••••••••'), 'password input must render masked dots')
		assert.ok(!pwdText.includes('tok-secret-999'), 'plaintext password must never render anywhere in frame')
		await enter(app)
		assert.deepEqual(uiReplies.at(-1), {id: 'steve_tok', value: 'tok-secret-999'})
		assert.equal(app.state.widget, null)
		assert.equal(app.state.input, '')
		assert.ok(!app.state.history.some(h => String(h.text).includes('tok-secret-999')), 'secret must never leak into history')

		// 2. show_picker: arrow-key selection submits highlighted value
		activeWriter.send({type: 'show_widget', id: 'pick1', kind: 'picker', input: {prompt: 'Select target', options: [{label: 'Steve', value: 'steve'}, {label: 'Trek', value: 'trek'}]}})
		for (let i = 0; i < 40 && !app.state.widget; i++) await new Promise(r => setTimeout(r, 5))
		assert.equal(app.state.widget?.kind, 'picker')
		await app.key('', {name: 'down'})
		await enter(app)
		assert.deepEqual(uiReplies.at(-1), {id: 'pick1', value: 'trek'})

		// 3. show_button: Enter confirms directly without typing "yes"
		activeWriter.send({type: 'show_widget', id: 'btn1', kind: 'button', input: {label: 'Connect Steve', hint: 'Uses operator bearer token'}})
		for (let i = 0; i < 40 && !app.state.widget; i++) await new Promise(r => setTimeout(r, 5))
		const btnFrame = frame(app.state, 96, 28, 0)
		assert.ok(btnFrame.hits.some(h => h.id === 'widget:confirm'), 'button widget should expose clickable confirm target')
		await enter(app)
		assert.deepEqual(uiReplies.at(-1), {id: 'btn1', value: 'clicked'})

		// 4. show_form: multi-field form with text + masked password field
		activeWriter.send({
			type: 'show_widget',
			id: 'form1',
			kind: 'form',
			input: {
				prompt: 'Configure Ferricula',
				submit_label: 'Save',
				fields: [
					{id: 'url', label: 'URL', kind: 'text', default: 'http://127.0.0.1:18875'},
					{id: 'token', label: 'Token', kind: 'password'}
				]
			}
		})
		for (let i = 0; i < 40 && !app.state.widget; i++) await new Promise(r => setTimeout(r, 5))
		assert.equal(app.state.widget?.kind, 'form')
		assert.equal(app.state.input, 'http://127.0.0.1:18875')
		await app.key('', {name: 'tab'})
		for (const ch of 'op-pass-42') await app.key(ch, {name: ch})
		const formFrame = frame(app.state, 96, 28, 0)
		const formText = formFrame.grid.map(chars).join('\n')
		assert.ok(formText.includes('http://127.0.0.1:18875'), 'text field value should render')
		assert.ok(formText.includes('••••••••••'), 'password field in form must render masked')
		assert.ok(!formText.includes('op-pass-42'), 'password field plaintext must never render')
		await app.key('', {name: 's', ctrl: true})
		assert.deepEqual(uiReplies.at(-1), {id: 'form1', value: {url: 'http://127.0.0.1:18875', token: 'op-pass-42'}})
		assert.ok(!app.state.history.some(h => String(h.text).includes('op-pass-42')), 'form password must never leak into history')

		activeWriter.send({type: 'done', stop_reason: 'end_turn'})
		activeWriter.close()
		await turn
		assert.equal(app.state.busy, false)
	} finally {
		globalThis.fetch = origFetch
	}
})

test('Thinking fills in with 🧠 collapsed to 2 lines (click expands), tool calls show ⚙️ + emoji, watercooler explains reason, and !clear preserves memory with F4 full-history view', async () => {
	const resetCalls = []
	let activeWriter = null
	const origFetch = globalThis.fetch
	globalThis.fetch = async (url) => {
		const u = String(url)
		if (u.includes('/api/ghost/reset')) { resetCalls.push(u); return Response.json({ok: true}) }
		if (u.includes('/api/ghost/debug')) {
			return Response.json({state: 'idle', provider: 'ollama', model: 'test-model', ollama_reachable: true, model_installed: true})
		}
		if (u.includes('/api/ghost/chat')) {
			const stream = new ReadableStream({
				start(ctrl) {
					activeWriter = {
						send(obj) { ctrl.enqueue(new TextEncoder().encode(`data: ${JSON.stringify(obj)}\n\n`)) },
						close() { ctrl.close() }
					}
				}
			})
			return new Response(stream, {status: 200, headers: {'content-type': 'text/event-stream'}})
		}
		return Response.json({})
	}
	try {
		const app = controller({live: true, sidecarOrigin: 'http://127.0.0.1:9800', motion: false})
		await app.activate('chat')
		for (const ch of 'crawl hn') await app.key(ch, {name: ch})
		const turn = enter(app)
		for (let i = 0; i < 40 && !activeWriter; i++) await new Promise(r => setTimeout(r, 5))
		assert.ok(activeWriter)

		// Stream multi-line thinking into a collapsible 🧠 section
		activeWriter.send({type: 'thinking_start', id: 't1'})
		activeWriter.send({type: 'thinking_delta', id: 't1', text: 'First thought line about the crawler.\nSecond thought line checking links.\nThird thought line hidden while collapsed.\nFourth thought line also hidden.'})
		for (let i = 0; i < 40 && !app.state.history.some(h => h.kind === 'thinking' && h.text.includes('Fourth thought line')); i++) {
			await new Promise(r => setTimeout(r, 5))
		}
		// While streaming and collapsed, stay pinned to top 2 lines (no scrolling) and increment +N lines
		const streamingText = frame(app.state, 96, 30, 0).grid.map(chars).join('\n')
		assert.ok(streamingText.includes('First thought line'), 'streaming collapsed thinking stays pinned to line 1')
		assert.ok(streamingText.includes('Second thought line'), 'streaming collapsed thinking stays pinned to line 2')
		assert.ok(!streamingText.includes('Third thought line'), 'streaming collapsed thinking does not scroll to line 3')
		assert.ok(!streamingText.includes('Fourth thought line'), 'streaming collapsed thinking does not scroll to line 4')
		assert.ok(streamingText.includes('+2 lines'), 'streaming collapsed thinking increments hidden line counter')
		activeWriter.send({type: 'thinking_end', id: 't1'})
		// Stream a web tool call + a watercooler event with explicit reason
		activeWriter.send({type: 'tool_start', id: 'call1', name: 'web_pane_content'})
		activeWriter.send({type: 'tool_result', id: 'call1', name: 'web_pane_content', input: {url: 'https://news.ycombinator.com/'}, output: 'ok'})
		activeWriter.send({type: 'watercooler', summary: 'Fetched top stories, waiting on your go-ahead', tool_calls: 17, reason: 'High tool call volume (17 tool calls — pausing to sync up)'})
		activeWriter.send({type: 'done', stop_reason: 'watercooler', turns: 17})
		activeWriter.close()
		await turn

		// 1. Collapsed thinking shows 🧠, only 2 lines + expand hint, and click opens all 4 lines
		const collapsed = frame(app.state, 96, 30, 0)
		const collapsedText = collapsed.grid.map(chars).join('\n')
		assert.ok(collapsedText.includes('🧠'), 'thinking must show brain emoji')
		assert.ok(collapsedText.includes('First thought line'), 'line 1 visible when collapsed')
		assert.ok(collapsedText.includes('Second thought line'), 'line 2 visible when collapsed')
		assert.ok(!collapsedText.includes('Third thought line'), 'line 3 hidden while collapsed')
		assert.ok(collapsedText.includes('+2 lines'), 'collapsed thinking shows hidden line count')

		// Click the thinking block hit target to expand it
		const thinkHit = collapsed.hits.find(h => h.id.startsWith('toggle_think:'))
		assert.ok(thinkHit, 'thinking block must expose clickable toggle_think hit')
		await app.activate(thinkHit.id)
		const expandedText = frame(app.state, 96, 30, 0).grid.map(chars).join('\n')
		assert.ok(expandedText.includes('Third thought line'), 'clicking thinking expands hidden lines')
		assert.ok(expandedText.includes('Fourth thought line'), 'all thinking lines visible when expanded')
		assert.ok(expandedText.includes('collapse'), 'expanded thinking shows collapse hint')
		const fourthRow = expandedText.split('\n').find(l => l.includes('Fourth thought line')) || ''
		assert.ok(fourthRow.includes('collapse'), 'expanded thinking also shows collapse hint on the last line')

		// 2. Tool call uses ⚙️ gears + 🌐 globe for web tools
		assert.ok(collapsedText.includes('⚙️') || collapsedText.includes('⚙'), 'tool call uses gears tag')
		assert.ok(collapsedText.includes('🌐'), 'web tool call shows globe emoji')

		// 3. Watercooler clarifies why it paused and preserves reason in notice
		assert.ok(collapsedText.includes('☕'), 'watercooler uses coffee icon')
		assert.ok(collapsedText.includes('High tool call volume'), 'watercooler displays why it paused')
		assert.ok(app.state.notice.includes('High tool call volume'), 'watercooler notice stays visible waiting on user')

		// 4. !clear clears visible screen WITHOUT calling /api/ghost/reset (session memory preserved)
		for (const ch of '!clear') await app.key(ch, {name: ch})
		await enter(app)
		assert.equal(resetCalls.length, 0, '!clear must NOT reset sidecar session memory')
		const clearedFrame = frame(app.state, 96, 30, 0)
		const clearedText = clearedFrame.grid.map(chars).join('\n')
		assert.ok(!clearedText.includes('crawl hn'), 'cleared view hides prior messages')
		assert.ok(clearedFrame.hits.some(h => h.id === 'toggle_history'), 'cleared view exposes clickable F4 full history toggle')

		// 5. F4 toggles alternate full-history view showing prior messages + marked clear divider
		await app.key('', {name: 'f4'})
		assert.equal(app.state.showAllHistory, true)
		const fullText = frame(app.state, 96, 30, 0).grid.map(chars).join('\n')
		assert.ok(fullText.includes('crawl hn'), 'full history view restores pre-clear messages')
		assert.ok(fullText.includes('Screen cleared'), 'full history view marks !clear divider')
	} finally {
		globalThis.fetch = origFetch
	}
})

test('tool_mount SSE event invokes onToolMount callback with srcdoc and records mounted notice', async () => {
	const mounted = []
	let activeWriter = null
	const origFetch = globalThis.fetch
	globalThis.fetch = async (url) => {
		const u = String(url)
		if (u.includes('/api/ghost/debug')) {
			return Response.json({state: 'idle', provider: 'ollama', model: 'test-model', ollama_reachable: true, model_installed: true})
		}
		if (u.includes('/api/ghost/chat')) {
			const stream = new ReadableStream({
				start(ctrl) {
					activeWriter = {
						send(obj) { ctrl.enqueue(new TextEncoder().encode(`data: ${JSON.stringify(obj)}\n\n`)) },
						close() { ctrl.close() }
					}
				}
			})
			return new Response(stream, {status: 200, headers: {'content-type': 'text/event-stream'}})
		}
		return Response.json({})
	}
	try {
		const app = controller({
			live: true,
			sidecarOrigin: 'http://127.0.0.1:9800',
			motion: false,
			onToolMount: m => mounted.push(m)
		})
		await app.activate('chat')
		for (const ch of 'make a clock') await app.key(ch, {name: ch})
		const turn = enter(app)
		for (let i = 0; i < 40 && !activeWriter; i++) await new Promise(r => setTimeout(r, 5))
		activeWriter.send({type: 'tool_mount', id: 'm1', name: 'Live Clock', srcdoc: '<h1>12:00</h1>', height: 220, exposes: [], permits: []})
		activeWriter.send({type: 'done', stop_reason: 'end_turn'})
		activeWriter.close()
		await turn
		assert.equal(mounted.length, 1)
		assert.equal(mounted[0].name, 'Live Clock')
		assert.equal(mounted[0].srcdoc, '<h1>12:00</h1>')
		assert.ok(app.state.history.some(h => h.kind === 'info' && h.text.includes('Mounted widget: Live Clock')))
	} finally {
		globalThis.fetch = origFetch
	}
})

test('done with stop_reason max_tokens surfaces truncation guidance instead of silent completion', async () => {
	let activeWriter = null
	const origFetch = globalThis.fetch
	globalThis.fetch = async (url) => {
		const u = String(url)
		if (u.includes('/api/ghost/debug')) {
			return Response.json({state: 'idle', provider: 'ollama', model: 'glm-5.3-flash:cloud', ollama_reachable: true, model_installed: true})
		}
		if (u.includes('/api/ghost/chat')) {
			const stream = new ReadableStream({
				start(ctrl) {
					activeWriter = {
						send(obj) { ctrl.enqueue(new TextEncoder().encode(`data: ${JSON.stringify(obj)}\n\n`)) },
						close() { ctrl.close() }
					}
				}
			})
			return new Response(stream, {status: 200, headers: {'content-type': 'text/event-stream'}})
		}
		return Response.json({})
	}
	try {
		const app = controller({live: true, sidecarOrigin: 'http://127.0.0.1:9800', motion: false})
		await app.activate('chat')
		for (const ch of 'zip repo') await app.key(ch, {name: ch})
		const turn1 = enter(app)
		for (let i = 0; i < 40 && !activeWriter; i++) await new Promise(r => setTimeout(r, 5))
		activeWriter.send({type: 'thinking_start', id: 'th1'})
		activeWriter.send({type: 'thinking_delta', id: 'th1', text: 'long reasoning cut off'})
		activeWriter.send({type: 'thinking_end', id: 'th1'})
		activeWriter.send({type: 'done', stop_reason: 'max_tokens'})
		activeWriter.close()
		await turn1
		assert.ok(
			app.state.history.some(h => h.kind === 'info' && h.text.includes('output token limit while thinking')),
			'thinking-only truncation must explain output token limit'
		)
		assert.ok(
			!app.state.history.some(h => h.text === 'Completed with no text output.'),
			'must not fall back to generic Completed with no text output on max_tokens'
		)

		activeWriter = null
		for (const ch of 'continue') await app.key(ch, {name: ch})
		const turn2 = enter(app)
		for (let i = 0; i < 40 && !activeWriter; i++) await new Promise(r => setTimeout(r, 5))
		activeWriter.send({type: 'text_delta', text: 'Partial answer before cutoff'})
		activeWriter.send({type: 'done', stop_reason: 'max_tokens'})
		activeWriter.close()
		await turn2
		assert.ok(
			app.state.history.some(h => h.kind === 'info' && h.text.includes('Response hit the output token limit')),
			'partial-text truncation must still notify user'
		)
	} finally {
		globalThis.fetch = origFetch
	}
})

test('Phase 2: !save, !crawl, !find, !bookmarks, !open, !tag and Web pull-down ★ Bookmarks work end-to-end', async () => {
	const requests = []
	const openedUrls = []
	let bookmarkedState = true
	let crawlPolls = 0
	const origFetch = globalThis.fetch
	globalThis.fetch = async (url, init = {}) => {
		const u = String(url)
		const body = init.body ? JSON.parse(String(init.body)) : null
		requests.push({url: u, method: init.method || 'GET', body})
		if (u.includes('/api/ghost/debug')) {
			return Response.json({state: 'idle', provider: 'ollama', model: 'qwen3:8b', ollama_reachable: true, model_installed: true})
		}
		if (u.includes('/api/web-index/save')) {
			return Response.json({
				ok: true,
				created: true,
				unchanged: false,
				record: {
					id: 'a1b2c3d4',
					url: body.url || 'https://news.ycombinator.com',
					domain: 'news.ycombinator.com',
					title: 'Hacker News',
					bookmarked: true,
					tags: body.tags || [],
					collection: body.collection || null,
					word_count: 412
				}
			})
		}
		if (u.endsWith('/api/web-index/crawl')) {
			return Response.json({
				ok: true,
				job: {
					job_id: 'crawl_1',
					root_url: body.url,
					status: 'running',
					crawled: 1,
					saved: 1,
					unchanged: 0,
					errors: 0,
					limit: body.limit || 25,
					recent_titles: ['Hacker News (~a1b2c3d4)']
				}
			})
		}
		if (u.includes('/api/web-index/crawl/crawl_1') && !u.endsWith('/cancel')) {
			crawlPolls++
			return Response.json({
				ok: true,
				job: {
					job_id: 'crawl_1',
					root_url: 'https://news.ycombinator.com',
					status: 'done',
					crawled: 10,
					saved: 9,
					unchanged: 1,
					errors: 0,
					limit: 10,
					recent_titles: ['Hacker News (~a1b2c3d4)', 'Rust 2026 (~deadbeef)']
				}
			})
		}
		if (u.includes('/api/web-index/search') || u.includes('/api/web-index/list')) {
			return Response.json({
				ok: true,
				total: 1,
				hits: [{
					id: 'a1b2c3d4',
					url: 'https://news.ycombinator.com',
					domain: 'news.ycombinator.com',
					title: 'Hacker News',
					bookmarked: bookmarkedState,
					tags: ['hn', 'rust'],
					collection: 'reading'
				}]
			})
		}
		if (u.includes('/api/web-index/item/a1b2c3d4')) {
			return Response.json({
				ok: true,
				record: {id: 'a1b2c3d4', url: 'https://news.ycombinator.com', title: 'Hacker News', bookmarked: true}
			})
		}
		if (u.includes('/api/web-index/tag')) {
			return Response.json({
				ok: true,
				record: {id: 'a1b2c3d4', url: 'https://news.ycombinator.com', title: 'Hacker News', bookmarked: true, tags: ['hn', 'tools']}
			})
		}
		if (u.includes('/api/web-index/bookmark')) {
			bookmarkedState = !bookmarkedState
			return Response.json({
				ok: true,
				record: {id: 'a1b2c3d4', url: 'https://news.ycombinator.com', title: 'Hacker News', bookmarked: bookmarkedState}
			})
		}
		return Response.json({})
	}
	try {
		const app = controller({
			live: true,
			sidecarOrigin: 'http://127.0.0.1:9800',
			motion: false,
			options: async (mode) => (mode === 'web' ? ['https://example.org'] : []),
			open: async (mode, val) => {
				if (mode === 'web') openedUrls.push(val)
				return null
			}
		})
		await app.activate('chat')

		// 1. !save with #tag and @collection
		for (const ch of '!save https://news.ycombinator.com #hn @reading') await app.key(ch, {name: ch})
		await enter(app)
		for (let i = 0; i < 40 && app.state.busy; i++) await new Promise(r => setTimeout(r, 10))
		const saveReq = requests.find(r => r.url.includes('/api/web-index/save'))
		assert.ok(saveReq, '!save must POST /api/web-index/save')
		assert.deepEqual(saveReq.body.tags, ['hn'])
		assert.equal(saveReq.body.collection, 'reading')
		assert.equal(saveReq.body.bookmark, true)
		assert.ok(app.state.history.some(h => h.text.includes('★ Bookmarked: Hacker News (~a1b2c3d4)')))

		// 2. !crawl with --links and limit=10
		for (const ch of '!crawl https://news.ycombinator.com --links limit=10 #hn') await app.key(ch, {name: ch})
		await enter(app)
		for (let i = 0; i < 80 && app.state.busy; i++) await new Promise(r => setTimeout(r, 20))
		const crawlReq = requests.find(r => r.url.endsWith('/api/web-index/crawl'))
		assert.ok(crawlReq, '!crawl must POST /api/web-index/crawl')
		assert.equal(crawlReq.body.outbound_links, true)
		assert.equal(crawlReq.body.limit, 10)
		assert.ok(crawlPolls >= 1, '!crawl must poll live progress')
		assert.ok(app.state.history.some(h => h.text.includes('Crawl done: 9 saved, 1 unchanged')))

		// 3. !find, !open ~id, !tag
		for (const ch of '!find rust #hn +today') await app.key(ch, {name: ch})
		await enter(app)
		for (let i = 0; i < 40 && app.state.busy; i++) await new Promise(r => setTimeout(r, 10))
		assert.ok(app.state.history.some(h => h.kind === 'assistant' && h.text.includes('★ Hacker News (~a1b2c3d4)')))

		for (const ch of '!open ~a1b2c3d4') await app.key(ch, {name: ch})
		await enter(app)
		for (let i = 0; i < 20 && !openedUrls.length; i++) await new Promise(r => setTimeout(r, 10))
		assert.deepEqual(openedUrls, ['https://news.ycombinator.com'])

		for (const ch of '!tag ~a1b2c3d4 #tools') await app.key(ch, {name: ch})
		await enter(app)
		for (let i = 0; i < 20 && !requests.some(r => r.url.includes('/api/web-index/tag')); i++) await new Promise(r => setTimeout(r, 10))
		assert.ok(requests.some(r => r.url.includes('/api/web-index/tag')))

		// 4. Web pull-down shows ★ Bookmarked badge & Ctrl+B toggles bookmark
		await app.activate('web')
		const webScreen = frame(app.state, 100, 30, 0).grid.map(chars).join('\n')
		assert.ok(webScreen.includes('★ BOOKMARKED'), 'Web pull-down must show ★ Bookmarked group header')
		assert.ok(webScreen.includes('[Ctrl+B] ★ Bookmark'), 'Web pull-down must show bookmark action')
		await app.key('', {name: 'down'})
		await app.key('', {name: 'b', ctrl: true})
		for (let i = 0; i < 40 && app.state.busy; i++) await new Promise(r => setTimeout(r, 10))
		assert.ok(requests.some(r => r.url.includes('/api/web-index/bookmark')), 'Ctrl+B must toggle bookmark')
	} finally {
		globalThis.fetch = origFetch
	}
})

test('Intrinsic Ghost mailbox: renders clickable ✉ count badge and auto-activates on incoming mail without double-waking', async () => {
	const chatPrompts = []
	const origFetch = globalThis.fetch
	globalThis.fetch = async (url, init = {}) => {
		const u = String(url)
		if (u.includes('/api/ghost/debug')) {
			return Response.json({
				state: 'idle',
				provider: 'ollama',
				model: 'qwen3:8b',
				ollama_reachable: true,
				model_installed: true,
				unread_mail: 2
			})
		}
		if (u.includes('/api/ghost/chat')) {
			const body = init.body ? JSON.parse(String(init.body)) : {}
			chatPrompts.push(String(body.message || ''))
			const enc = new TextEncoder()
			const stream = new ReadableStream({
				start(ctrl) {
					ctrl.enqueue(enc.encode(`data: ${JSON.stringify({type: 'text_delta', text: 'Checked mail and replied.'})}\n\n`))
					ctrl.enqueue(enc.encode(`data: ${JSON.stringify({type: 'done', stop_reason: 'end_turn'})}\n\n`))
					ctrl.close()
				}
			})
			return new Response(stream, {status: 200, headers: {'content-type': 'text/event-stream'}})
		}
		return Response.json({})
	}
	try {
		const app = controller({live: true, sidecarOrigin: 'http://127.0.0.1:9800', motion: false})
		await app.connect()
		assert.equal(app.state.mail.unread, 2, 'connect() must hydrate unread_mail from /api/ghost/debug')

		// Picker & chat both render clickable ✉ 2 badge
		const pickFrame = frame(app.state, 96, 30, 0)
		assert.ok(pickFrame.grid.map(chars).join('\n').includes('✉ 2'), 'picker shelf must show ✉ 2 badge')
		assert.ok(pickFrame.hits.some(h => h.id === 'check_mail'), 'mailbox badge must be clickable')

		// Incoming mail event auto-activates Ghost from picker mode into chat and runs msg_check turn
		app.handleMailboxEvent({
			unread: 3,
			incoming: true,
			messageId: 'msg_test_1',
			from: 'nemesis8/n8-breezy-tapir',
			subject: 'Search check-in'
		}, true)
		for (let i = 0; i < 60 && (app.state.busy || chatPrompts.length === 0); i++) {
			await new Promise(r => setTimeout(r, 10))
		}
		assert.equal(app.state.mode, 'chat', 'incoming mail must activate Ghost into chat view')
		assert.equal(chatPrompts.length, 1, 'incoming mail must trigger exactly one auto-wake turn')
		assert.ok(chatPrompts[0].includes('msg_check'), 'wake prompt must instruct Ghost to call msg_check')
		assert.ok(chatPrompts[0].includes('nemesis8/n8-breezy-tapir'), 'wake prompt must name sender')

		// Duplicate messageId must NOT double-wake
		app.handleMailboxEvent({
			unread: 3,
			incoming: true,
			messageId: 'msg_test_1',
			from: 'nemesis8/n8-breezy-tapir',
			subject: 'Search check-in'
		}, true)
		await new Promise(r => setTimeout(r, 30))
		assert.equal(chatPrompts.length, 1, 'duplicate messageId must not double-wake')

		// When read clears unread to 0, badge drops to 0 cleanly
		app.handleMailboxEvent({unread: 0, incoming: false}, true)
		assert.equal(app.state.mail.unread, 0)
	} finally {
		globalThis.fetch = origFetch
	}
})

test('Thinking toggle uses non-colliding UUID IDs across split/remounts and scrolls long +198 line blocks into view', async () => {
	const longThought = Array.from({length: 200}, (_, i) => `Thought step ${i + 1}: checking details`).join('\n')
	// Simulate a pane split/remount preserving earlier history that already has a thinking block
	const origFetch = globalThis.fetch
	let activeWriter = null
	globalThis.fetch = async (url) => {
		const u = String(url)
		if (u.includes('/api/ghost/debug')) {
			return Response.json({state: 'idle', provider: 'ollama', model: 'test-model', ollama_reachable: true, model_installed: true})
		}
		if (u.includes('/api/ghost/chat')) {
			const stream = new ReadableStream({
				start(c) {
					const enc = new TextEncoder()
					activeWriter = {
						send(obj) { c.enqueue(enc.encode(`data: ${JSON.stringify(obj)}\n\n`)) },
						close() { c.close() }
					}
				}
			})
			return new Response(stream, {status: 200, headers: {'content-type': 'text/event-stream'}})
		}
		return Response.json({})
	}
	try {
		const app = controller({
			live: true,
			sidecarOrigin: 'http://127.0.0.1:9800',
			motion: false,
			initialState: {
				mode: 'chat',
				history: [
					{kind: 'thinking', id: 't1', text: 'Old pre-split thought line 1\nOld line 2\nOld line 3', expanded: false, streaming: false},
					{kind: 'assistant', text: 'Pre-split reply'}
				]
			}
		})
		for (const ch of 'inspect') await app.key(ch, {name: ch})
		const turn = enter(app)
		for (let i = 0; i < 40 && !activeWriter; i++) await new Promise(r => setTimeout(r, 5))
		assert.ok(activeWriter)
		activeWriter.send({type: 'thinking_start'})
		activeWriter.send({type: 'thinking_delta', text: longThought})
		activeWriter.send({type: 'thinking_end'})
		activeWriter.send({type: 'text_delta', text: Array.from({length: 12}, (_, i) => `Reply line ${i + 1}`).join('\n')})
		activeWriter.send({type: 'done', stop_reason: 'end_turn', turns: 1})
		activeWriter.close()
		await turn

		const thinkRows = app.state.history.filter(m => m.kind === 'thinking')
		assert.equal(thinkRows.length, 2)
		assert.notEqual(thinkRows[0].id, thinkRows[1].id, 'new thinking block must not collide with preserved history ID')
		assert.match(thinkRows[1].id, /^t-/, 'new thinking block uses non-colliding UUID/nonce ID')

		const before = frame(app.state, 96, 26, 0)
		const beforeText = before.grid.map(chars).join('\n')
		assert.ok(beforeText.includes('+198 lines'), 'collapsed 200-line thinking block must show +198 lines')

		const longHit = before.hits.find(h => h.id === 'toggle_think:' + thinkRows[1].id)
		assert.ok(longHit, 'second thinking block must expose its own unique toggle_think hit')
		await app.activate(longHit.id)
		assert.equal(thinkRows[0].expanded, false, 'clicking second thinking block must NOT toggle the earlier block')
		assert.equal(thinkRows[1].expanded, true, 'clicking second thinking block must expand the clicked block')

		const after = frame(app.state, 96, 26, 0)
		const afterText = after.grid.map(chars).join('\n')
		assert.ok(afterText.includes('Thought step 1:'), 'expanding a long thinking block keeps its start visible')
		assert.ok(afterText.includes('Thought step 5:'), 'expanded lines are immediately readable')
		assert.ok(afterText.includes('collapse'), 'expanded view shows ▾ collapse toggle')
		assert.ok(app.state.scroll > 0, 'viewport scrolled up to reveal the start of the 200-line block')

		await app.activate(longHit.id)
		assert.equal(thinkRows[1].expanded, false)
		assert.equal(app.state.scroll, 0, 'collapsing restores prior scroll position')
	} finally {
		globalThis.fetch = origFetch
	}
})
