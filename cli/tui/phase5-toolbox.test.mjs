import test from 'node:test'
import assert from 'node:assert/strict'
import http from 'node:http'
import {controller} from './controller.mjs'
import {frame} from './screen.mjs'

function rowText(grid, y) {
	return Array.from(grid[y], cell => cell?.[0] ?? ' ').join('').trimEnd()
}

function allText(grid) {
	return grid.map((_, y) => rowText(grid, y)).join('\n')
}

async function startMockSidecar(onRequest) {
	const server = http.createServer((req, res) => {
		const url = new URL(req.url, 'http://127.0.0.1')
		let raw = ''
		req.on('data', c => { raw += c })
		req.on('end', () => {
			let body = null
			try { body = raw ? JSON.parse(raw) : null } catch {}
			if (onRequest(req, res, url, body) !== false) return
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

test('Phase 5: /toolbox lists directory fn_* + saved apps, launches floating app on Enter, and exports Project MCP on X', async () => {
	let toolboxFetches = 0
	let exportCalls = 0
	let dispatchCalls = []

	const mock = await startMockSidecar((req, res, url, body) => {
		if (url.pathname === '/api/toolbox' && req.method === 'GET') {
			toolboxFetches++
			res.writeHead(200, {'Content-Type': 'application/json'})
			res.end(JSON.stringify({
				ok: true,
				toolbox: {
					workspace_id: 'ws_demo',
					generation: 4,
					evolve_worker_available: true,
					functions: [
						{name: 'fn_port_conflicts', description: 'Detect port conflicts from logs', rev: 2, scope: 'workspace', cases: 2}
					],
					apps: [
						{id: 'clock_float', name: 'Live Clock', description: 'Top-right ticking clock', kind: 'tui_float', default_position: 'top-right', scope: 'workspace', rev: 1, requires: []}
					],
					global_functions: [],
					global_apps: []
				}
			}))
			return true
		}
		if (url.pathname === '/api/toolbox/export-mcp' && req.method === 'POST') {
			exportCalls++
			res.writeHead(200, {'Content-Type': 'application/json'})
			res.end(JSON.stringify({ok: true, manifest_path: '/home/user/.hyperia/evolve/exports/ws_demo.mcp.json'}))
			return true
		}
		if (url.pathname === '/api/toolbox/ollaya-dispatch' && req.method === 'POST') {
			dispatchCalls.push(body)
			res.writeHead(200, {'Content-Type': 'application/json'})
			res.end(JSON.stringify({
				ok: true,
				matched: true,
				backend: 'explicit',
				app: {
					id: 'clock_float',
					name: 'Live Clock',
					kind: 'tui_float',
					default_position: 'top-right',
					lines: ['{{time_12}}', '{{date}}']
				}
			}))
			return true
		}
		return false
	})

	const app = controller({live: true, sidecarOrigin: mock.origin, motion: false})
	try {
		app.activate('chat')
		for (const ch of '/toolbox') app.key(ch, {name: ch})
		app.key('\r', {name: 'return'})
		assert.equal(app.state.mode, 'toolbox')
		for (let i = 0; i < 40 && !app.state.toolbox.data; i++) {
			await new Promise(r => setTimeout(r, 15))
		}
		assert.ok(toolboxFetches >= 1)
		const {grid} = frame(app.state, 110, 28, 0)
		const txt = allText(grid)
		assert.match(txt, /Directory Toolbox/)
		assert.match(txt, /evolve-mcp ready/)
		assert.match(txt, /fn_port_conflicts@v2/)
		assert.match(txt, /Live Clock/)

		// Press X to export Project MCP descriptor
		app.key('x', {name: 'x'})
		for (let i = 0; i < 40 && exportCalls === 0; i++) {
			await new Promise(r => setTimeout(r, 15))
		}
		assert.equal(exportCalls, 1)
		assert.match(app.state.notice, /Exported Project MCP/)

		// Press Enter to launch highlighted saved app
		app.key('\r', {name: 'return'})
		for (let i = 0; i < 40 && dispatchCalls.length === 0; i++) {
			await new Promise(r => setTimeout(r, 15))
		}
		assert.equal(dispatchCalls.length, 1)
		assert.equal(dispatchCalls[0].app_id, 'clock_float')
		assert.equal(app.state.mode, 'chat')
		assert.equal(app.state.floatingWidgets.length, 1)
		assert.equal(app.state.floatingWidgets[0].id, 'clock_float')
		assert.equal(app.state.floatingWidgets[0].position, 'top-right')
	} finally {
		app.detach()
		await mock.close()
	}
})

test('Phase 5: !ollaya offline dispatch mounts matched WebPane app and tools_changed SSE records notice', async () => {
	const mounted = []
	const mock = await startMockSidecar((req, res, url, body) => {
		if (url.pathname === '/api/toolbox/ollaya-dispatch' && req.method === 'POST') {
			assert.equal(body.utterance, 'show ops board')
			res.writeHead(200, {'Content-Type': 'application/json'})
			res.end(JSON.stringify({
				ok: true,
				matched: true,
				backend: 'ollaya',
				mount_id: 'm-ops-1',
				app: {
					id: 'ops_board',
					name: 'Ops Board',
					kind: 'web_pane',
					srcdoc: '<html><body>Ops</body></html>',
					exposes: ['telemetry.summary'],
					permits: [],
					agent_readable: false
				}
			}))
			return true
		}
		if (url.pathname === '/api/ghost/debug') {
			res.writeHead(200, {'Content-Type': 'application/json'})
			res.end(JSON.stringify({state: 'idle', provider: 'ollama', model: 'test-model', ollama_reachable: true, model_installed: true}))
			return true
		}
		if (url.pathname === '/api/ghost/chat' && req.method === 'POST') {
			res.writeHead(200, {'Content-Type': 'text/event-stream'})
			res.write(`data: ${JSON.stringify({type: 'tools_changed', workspace_id: 'ws_1', generation: 5, summary: 'published fn_demo@v1'})}\n\n`)
			res.write(`data: ${JSON.stringify({type: 'text_delta', text: 'Done.'})}\n\n`)
			res.write(`data: ${JSON.stringify({type: 'done', stop_reason: 'end_turn', turns: 1})}\n\n`)
			res.end()
			return true
		}
		return false
	})

	const app = controller({
		live: true,
		sidecarOrigin: mock.origin,
		motion: false,
		onToolMount: payload => mounted.push(payload)
	})
	try {
		app.activate('chat')
		for (const ch of '!ollaya show ops board') app.key(ch, {name: ch})
		app.key('\r', {name: 'return'})
		for (let i = 0; i < 40 && mounted.length === 0; i++) {
			await new Promise(r => setTimeout(r, 15))
		}
		assert.equal(mounted.length, 1)
		assert.equal(mounted[0].id, 'm-ops-1')
		assert.equal(mounted[0].surface, 'pane')
		assert.equal(mounted[0].agent_readable, false)
		assert.ok(app.state.history.some(h => /Ops Board/.test(h.text || '')))

		// Trigger a chat turn that emits tools_changed SSE
		for (const ch of 'evolve helper') app.key(ch, {name: ch})
		app.key('\r', {name: 'return'})
		for (let i = 0; i < 60 && !app.state.history.some(h => /Toolbox updated/.test(h.text || '')); i++) {
			await new Promise(r => setTimeout(r, 15))
		}
		assert.ok(app.state.history.some(h => /Toolbox updated \(gen 5\).*fn_demo@v1/.test(h.text || '')))
	} finally {
		app.detach()
		await mock.close()
	}
})
