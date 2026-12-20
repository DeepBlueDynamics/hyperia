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

test('Ghost approval wake-up records notice in transcript and /cd rotates session when prior dir had messages', async () => {
	const app = controller({
		motion: false,
		sessionId: 'pane-alpha',
		getWorkspace: () => '/workspace/hyperia'
	})
	app.notifyApproval('[Hyperia] Your request was approved (message:agent:nemesis8/n8-nimble-weasel).', true)
	assert.equal(app.state.history.at(-1)?.kind, 'info')
	assert.ok(app.state.history.at(-1)?.text.includes('approved'))
	assert.ok(app.state.notice.includes('approved'))

	// Switching directory after history exists rotates sid so old dir history stays isolated
	const prevSid = app.state.session.id
	await app.activate('chat')
	for (const ch of '/cd /workspace/dbd-site') await app.key(ch, {name: ch})
	await enter(app)
	assert.equal(app.state.session.workspaceLabel, 'dbd-site')
	assert.notEqual(app.state.session.id, prevSid)
})
