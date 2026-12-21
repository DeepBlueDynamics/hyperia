import test from 'node:test'
import assert from 'node:assert/strict'
import http from 'node:http'
import {controller} from './controller.mjs'
import {frame, hitTest} from './screen.mjs'

function rowText(grid, y) {
	return Array.from(grid[y], cell => cell?.[0] ?? ' ').join('').trimEnd()
}

function allText(grid) {
	return grid.map((_, y) => rowText(grid, y)).join('\n')
}

async function startMockSidecar(handlers = {}) {
	const server = http.createServer((req, res) => {
		const url = new URL(req.url, 'http://127.0.0.1')
		let raw = ''
		req.on('data', c => { raw += c })
		req.on('end', () => {
			let body = null
			try { body = raw ? JSON.parse(raw) : null } catch {}
			if (handlers.onRequest) {
				const handled = handlers.onRequest(req, res, url, body)
				if (handled !== false) return
			}
			res.writeHead(200, {'Content-Type': 'application/json'})
			res.end(JSON.stringify({ok: true}))
		})
	})
	await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
	const addr = server.address()
	return {
		origin: `http://127.0.0.1:${addr.port}`,
		close: () => {
			try { server.closeAllConnections?.() } catch {}
			return new Promise(resolve => server.close(resolve))
		}
	}
}

test('Phase 3 Tier 1 tui_block renders inline sparkline & table in chat transcript', () => {
	const app = controller({live: false})
	app.activate('chat')
	app.state.history.push({
		kind: 'tui_block',
		text: 'CPU Load',
		chartKind: 'sparkline',
		lines: ['▁▃▅█▆▄', 'latest 48.0 % · min 10.0 · max 80.0']
	})
	const {grid} = frame(app.state, 90, 26, 0)
	const txt = allText(grid)
	assert.match(txt, /CPU Load/)
	assert.match(txt, /▁▃▅█▆▄/)
	assert.match(txt, /latest 48\.0 %/)
})

test('Phase 3 Tier 2 !monitor loads telemetry summary, renders OTLP sparklines, and exits cleanly on q/Esc', async () => {
	let queryCalls = 0
	const mock = await startMockSidecar({
		onRequest(req, res, url) {
			if (url.pathname === '/api/telemetry/query' && req.method === 'POST') {
				queryCalls++
				res.writeHead(200, {'Content-Type': 'application/json'})
				res.end(JSON.stringify({
					ok: true,
					kind: 'summary',
					window: {tokens_in: 1200, tokens_out: 340, tokens_cache: 80, file_edits: 5, lines_added: 42, lines_removed: 7, net_inbound_bytes: 2048, net_outbound_bytes: 1024},
					panes: {'pane-a1': {file_edits: 5, lines_added: 42, lines_removed: 7, tokens_in: 1200, tokens_out: 340}},
					metrics: {
						total_stored: 3,
						matched: 3,
						series: [{name: 'cpu.utilization', unit: '%', service: 'claude-code', count: 3, latest: 64.5, min: 20, max: 80, avg: 54.8, series: [20, 80, 64.5]}]
					},
					lume: {available: true, version: 'lume 0.16.3', source: 'env'}
				}))
				return true
			}
			return false
		}
	})
	const app = controller({live: true, sidecarOrigin: mock.origin, motion: false})
	try {
		app.activate('chat')
		for (const ch of '!monitor') app.key(ch, {name: ch})
		app.key('\r', {name: 'return'})
		assert.equal(app.state.mode, 'monitor')
		for (let i = 0; i < 40 && !app.state.monitor.data; i++) {
			await new Promise(r => setTimeout(r, 20))
		}
		assert.ok(queryCalls >= 1)
		const {grid} = frame(app.state, 110, 28, 0)
		const txt = allText(grid)
		assert.match(txt, /Live Telemetry Monitor/)
		assert.match(txt, /lume 0\.16\.3/)
		assert.match(txt, /cpu\.utilization/)
		assert.match(txt, /64\.5 %/)
		assert.match(txt, /pane-a1/)

		// Exit monitor via 'q' and confirm clean return to chat
		app.key('q', {name: 'q'})
		assert.equal(app.state.mode, 'chat')
	} finally {
		app.detach()
		await mock.close()
	}
})

test('Phase 3 Tier 3 tool_mount passes surface & agent_readable, tool_mount_update fires callback, and [Thinking: prefix is stripped', async () => {
	const mounted = []
	const updates = []
	const mock = await startMockSidecar({
		onRequest(req, res, url) {
			if (url.pathname === '/api/ghost/debug') {
				res.writeHead(200, {'Content-Type': 'application/json'})
				res.end(JSON.stringify({state: 'idle', provider: 'ollama', model: 'test-model', ollama_reachable: true, model_installed: true}))
				return true
			}
			if (url.pathname === '/api/ghost/chat' && req.method === 'POST') {
				res.writeHead(200, {'Content-Type': 'text/event-stream'})
				const events = [
					{type: 'thinking_delta', id: 'th1', text: '[Thinking: checking metrics'},
					{type: 'thinking_end', id: 'th1'},
					{type: 'tool_mount', id: 'm-123', name: 'Live Dash', srcdoc: '<h1>ok</h1>', height: 300, exposes: ['cpu'], permits: ['refresh'], surface: 'pane', agent_readable: true},
					{type: 'tool_mount_update', id: 'm-123', version: 2, data: {cpu: 77}},
					{type: 'tui_block', title: 'Tokens', kind: 'bar', lines: ['in  ████  120']},
					{type: 'done', stop_reason: 'end_turn', turns: 1}
				]
				for (const e of events) res.write(`data: ${JSON.stringify(e)}\n\n`)
				res.end()
				return true
			}
			return false
		}
	})
	const app = controller({
		live: true,
		sidecarOrigin: mock.origin,
		motion: false,
		onToolMount: m => mounted.push(m),
		onToolMountUpdate: u => updates.push(u)
	})
	try {
		await app.activate('chat')
		for (const ch of 'show dash') await app.key(ch, {name: ch})
		await app.key('\r', {name: 'return'})
		assert.equal(mounted.length, 1)
		assert.equal(mounted[0].id, 'm-123')
		assert.equal(mounted[0].surface, 'pane')
		assert.equal(mounted[0].agent_readable, true)
		assert.equal(updates.length, 1)
		assert.equal(updates[0].version, 2)
		assert.equal(updates[0].data.cpu, 77)
		const thinkRow = app.state.history.find(h => h.kind === 'thinking')
		assert.ok(thinkRow && !thinkRow.text.includes('[Thinking:'))
		const blockRow = app.state.history.find(h => h.kind === 'tui_block')
		assert.ok(blockRow && blockRow.text === 'Tokens')
	} finally {
		app.detach()
		await mock.close()
	}
})

test('Per-model settings UI edits and saves model_settings via /api/agent/config, and mid-stream approval does not split assistant reply', async () => {
	let savedPayload = null
	let streamRelease = null
	const mock = await startMockSidecar({
		onRequest(req, res, url, body) {
			if (url.pathname === '/api/agent/config' && req.method === 'GET') {
				res.writeHead(200, {'Content-Type': 'application/json'})
				res.end(JSON.stringify({
					ok: true,
					provider: 'ollama',
					model: 'glm-5.3-flash:cloud',
					keys: {},
					model_settings: {'glm-5.3-flash:cloud': {think: false}}
				}))
				return true
			}
			if (url.pathname === '/api/agent/config' && req.method === 'POST') {
				savedPayload = body
				res.writeHead(200, {'Content-Type': 'application/json'})
				res.end(JSON.stringify({ok: true}))
				return true
			}
			if (url.pathname === '/api/ghost/debug') {
				res.writeHead(200, {'Content-Type': 'application/json'})
				res.end(JSON.stringify({state: 'idle', provider: 'ollama', model: 'glm-5.3-flash:cloud', ollama_reachable: true, model_installed: true}))
				return true
			}
			if (url.pathname === '/api/ghost/chat' && req.method === 'POST') {
				res.writeHead(200, {'Content-Type': 'text/event-stream'})
				res.write(`data: ${JSON.stringify({type: 'text_delta', text: 'First half '})}\n\n`)
				streamRelease = () => {
					res.write(`data: ${JSON.stringify({type: 'text_delta', text: 'second half.'})}\n\n`)
					res.write(`data: ${JSON.stringify({type: 'done', stop_reason: 'end_turn', turns: 1})}\n\n`)
					res.end()
				}
				return true
			}
			return false
		}
	})
	const app = controller({live: true, sidecarOrigin: mock.origin, motion: false})
	try {
		// 1. Mid-stream approval must NOT split the streaming assistant reply
		await app.activate('chat')
		for (const ch of 'hello') await app.key(ch, {name: ch})
		const turnPromise = app.key('\r', {name: 'return'})
		for (let i = 0; i < 40 && !streamRelease; i++) await new Promise(r => setTimeout(r, 15))
		assert.ok(streamRelease, 'stream started')
		app.notifyApproval('[Hyperia] Your request was approved', true)
		streamRelease()
		await turnPromise
		const assistantRows = app.state.history.filter(h => h.kind === 'assistant')
		assert.equal(assistantRows.length, 1, 'assistant message must remain intact without mid-stream split')
		assert.equal(assistantRows[0].text, 'First half second half.')
		assert.ok(app.state.history.some(h => h.kind === 'info' && h.text.includes('approved')), 'deferred approval flushed after turn')

		// 2. Per-model settings view via /model-config
		for (const ch of '/model-config glm-5.3-flash:cloud') await app.key(ch, {name: ch})
		await app.key('\r', {name: 'return'})
		assert.equal(app.state.mode, 'model_settings')
		assert.equal(app.state.modelSettings.model, 'glm-5.3-flash:cloud')
		// Cycle Thinking (null -> true -> false)
		await app.key('\r', {name: 'return'})
		await app.key('\r', {name: 'return'})
		assert.equal(app.state.modelSettings.values.think, false)
		// Render screen and check label
		const {grid} = frame(app.state, 100, 26, 0)
		const txt = allText(grid)
		assert.match(txt, /Model Settings · glm-5\.3-flash:cloud/)
		assert.match(txt, /Thinking \/ Reasoning/)
		assert.match(txt, /\[off\]/)
		// Save via S
		await app.key('s', {name: 's'})
		for (let i = 0; i < 30 && !savedPayload; i++) await new Promise(r => setTimeout(r, 15))
		assert.deepEqual(savedPayload, {model_settings: {'glm-5.3-flash:cloud': {think: false}}})
	} finally {
		app.detach()
		await mock.close()
	}
})

test('Refactored TUI widgets: inline chat apps update in place and floating TUI overlays anchor across 8 positions without overlapping the prompt shelf', async () => {
	const mock = await startMockSidecar({
		onRequest(req, res, url) {
			if (url.pathname === '/api/ghost/debug') {
				res.writeHead(200, {'Content-Type': 'application/json'})
				res.end(JSON.stringify({state: 'idle', provider: 'ollama', model: 'test-model', ollama_reachable: true, model_installed: true}))
				return true
			}
			if (url.pathname === '/api/ghost/chat' && req.method === 'POST') {
				res.writeHead(200, {'Content-Type': 'text/event-stream'})
				const events = [
					{type: 'tui_widget', id: 'app-1', action: 'upsert', title: 'Deploy Status', placement: 'inline', lines: ['Step 1: building…']},
					{type: 'tui_widget', id: 'app-1', action: 'upsert', title: 'Deploy Status', placement: 'inline', lines: ['Step 2: live ✓']},
					{type: 'tui_widget', id: 'clk-1', action: 'upsert', title: 'Clock', placement: 'float', position: 'top-right', lines: ['{{time_12}}', '{{iso_date}} · New Braunfels 74°F']},
					{type: 'tui_widget', id: 'cpu-1', action: 'upsert', title: 'CPU', placement: 'float', position: 'bottom-right', lines: ['▁▃▅█ 68%']},
					{type: 'done', stop_reason: 'end_turn', turns: 1}
				]
				for (const e of events) res.write(`data: ${JSON.stringify(e)}\n\n`)
				res.end()
				return true
			}
			return false
		}
	})
	const app = controller({live: true, sidecarOrigin: mock.origin, motion: false})
	try {
		await app.activate('chat')
		for (const ch of 'show widgets') await app.key(ch, {name: ch})
		await app.key('\r', {name: 'return'})

		// Inline chat app updated in place (only 1 tui_app row, with updated content)
		const inlineApps = app.state.history.filter(h => h.kind === 'tui_app')
		assert.equal(inlineApps.length, 1)
		assert.equal(inlineApps[0].id, 'app-1')
		assert.deepEqual(inlineApps[0].lines, ['Step 2: live ✓'])

		// Two floating widgets mounted cleanly at top-right and bottom-right
		assert.equal(app.state.floatingWidgets.length, 2)
		const cols = 100, rows = 28
		const {grid, hits} = frame(app.state, cols, rows, 0)
		const txt = allText(grid)
		assert.match(txt, /Deploy Status/)
		assert.match(txt, /Step 2: live ✓/)
		assert.match(txt, /Clock/)
		assert.match(txt, /\d{1,2}:\d{2}:\d{2}\s+[AP]M/)
		assert.match(txt, /\d{4}-\d{2}-\d{2}/)
		assert.doesNotMatch(txt, /\{\{time_12\}\}|\{\{iso_date\}\}/)
		assert.match(txt, /New Braunfels 74°F/)
		assert.match(txt, /CPU/)
		assert.match(txt, /▁▃▅█ 68%/)

		// Prompt shelf at bottom (rows - 6 .. rows - 1) must stay intact and unobstructed
		const promptRow = rowText(grid, rows - 3)
		assert.match(promptRow, /❯/)
		assert.doesNotMatch(promptRow, /Clock|CPU/)

		// Cycle floating widget position via clickable ⌖ hit target
		const cycleHit = hits.find(h => h.id === 'cycle_tui_widget_pos:clk-1')
		assert.ok(cycleHit, 'expected clickable position-cycle control on floating widget')
		assert.equal(hitTest(app.state, cols, rows, cycleHit.x, cycleHit.y), 'cycle_tui_widget_pos:clk-1')
		await app.activate(cycleHit.id)
		assert.equal(app.state.floatingWidgets.find(w => w.id === 'clk-1')?.position, 'right-middle')

		// Test every single anchor position renders cleanly without throwing or touching prompt shelf
		for (const pos of ['top-left', 'top-middle', 'top-right', 'right-middle', 'bottom-right', 'bottom-middle', 'bottom-left', 'left-middle']) {
			app.state.floatingWidgets[0].position = pos
			const rendered = frame(app.state, cols, rows, 0)
			assert.match(rowText(rendered.grid, rows - 3), /❯/, `prompt intact at ${pos}`)
			assert.match(allText(rendered.grid), /Clock/, `widget visible at ${pos}`)
		}

		// Close floating widget via clickable × hit target
		const closeHit = frame(app.state, cols, rows, 0).hits.find(h => h.id === 'close_tui_widget:clk-1')
		assert.ok(closeHit, 'expected clickable close control on floating widget')
		await app.activate(closeHit.id)
		assert.equal(app.state.floatingWidgets.length, 1)
		assert.equal(app.state.floatingWidgets[0].id, 'cpu-1')
	} finally {
		app.detach()
		await mock.close()
	}
})

