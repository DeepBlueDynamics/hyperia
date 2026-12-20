// Run with node --test cli/tui/ghost.test.mjs. No live models or Hyperia required.
import test from 'node:test'
import assert from 'node:assert/strict'
import {createServer} from 'node:http'
import {once} from 'node:events'
import {setTimeout as delay} from 'node:timers/promises'
import {controller} from './ghost.mjs'

const press = (app, name, ctrl = false) => app.key('', {name, ctrl})
const type = (app, text) => { for (const c of text) app.key(c, {name: c.toLowerCase()}) }

test('Picker navigation, text editing and simulated launch', async () => {
	const app = controller()
	const state = app.state
	assert.equal(state.selected, 5)
	press(app, 'down')
	assert.equal(state.selected, 6)
	press(app, 'down')
	assert.equal(state.selected, 0)
	await press(app, 'return')
	assert.equal(state.mode, 'web')
	type(app, 'example.org')
	press(app, 'left')
	press(app, 'backspace')
	type(app, 'r')
	assert.equal(state.input, 'example.org')
	await press(app, 'return')
	assert.equal(state.mode, 'pick')
	assert.match(state.notice, /example\.org/)
	await app.key('s')
	assert.equal(state.input, 'PowerShell 7')
	press(app, 'down')
	assert.equal(state.choiceIndex, 1)
	assert.equal(state.input, state.choices[1])
	press(app, 'u', true)
	assert.equal(state.input, '')
	type(app, 'a🐋b')
	press(app, 'left')
	press(app, 'backspace')
	assert.equal(state.input, 'ab')
	press(app, 'escape')
	await app.key('A')
	assert.equal(state.input, 'Claude Code')
	press(app, 'escape')
	await app.key('R')
	assert.equal(state.input, state.choices[0])
	assert.ok(state.input)
	await press(app, 'return')
	assert.match(state.notice, /Restore/)
	press(app, 'f2')
	assert.equal(state.motion, false)
})

test('Direct actions bypass chat and preserve transcript and draft', async () => {
	const calls = []
	const app = controller({open: async (...args) => { calls.push(args); return 'Action complete' }})
	press(app, 'tab')
	type(app, 'my question')
	press(app, 'escape')
	for (const key of ['d', 'c', 'u']) await app.key(key)
	assert.deepEqual(calls, [['dashboard', '', false], ['configure', '', false], ['update', '', false]])
	assert.equal(app.state.mode, 'chat')
	assert.equal(app.state.input, 'my question')
	assert.deepEqual(app.state.history.map(m => m.kind), ['user', 'tool', 'assistant'])
	assert.equal(app.state.history.at(-1).text, 'Action complete')
	press(app, 'escape')
	await app.activate('agent')
	assert.equal(app.state.mode, 'agent')
	press(app, 'escape')
	press(app, 'tab')
	assert.equal(app.state.history.length, 3)
	assert.equal(app.state.input, 'my question')
})

test('Delayed choices cannot replace a draft or the next mode', async () => {
	let resolve
	const app = controller({options: () => new Promise(r => { resolve = r })})
	const catalog = app.key('r')
	type(app, 'My project')
	resolve(['Other'])
	await catalog
	assert.equal(app.state.input, 'My project')
	press(app, 'escape')
	const source = app.key('s')
	press(app, 'escape')
	press(app, 'tab')
	resolve(['Wrong'])
	await source
	assert.deepEqual(app.state.choices, [])
})

test('Pasting a hotkey or a newline never auto-submits', () => {
	const app = controller()
	press(app, 'paste-start')
	type(app, 'who')
	press(app, 'return')
	type(app, 'owns 8766?')
	press(app, 'paste-end')
	assert.equal(app.state.mode, 'chat')
	assert.equal(app.state.input, 'who owns 8766?')
	assert.equal(app.state.busy, false)
})

test('Demo delivers the terminal example, retains chat, and can be interrupted', async () => {
	const app = controller()
	press(app, 'tab')
	type(app, 'Who owns port 8766?')
	await press(app, 'return')
	assert.equal(app.state.history[1].text, 'terminal_screen → Artificial Hippopotamus')
	assert.match(app.state.history[2].text, /n8-merry-eel.*8766/)
	press(app, 'escape')
	press(app, 'tab')
	press(app, 'up')
	assert.equal(app.state.input, 'Who owns port 8766?')
	const unfinished = press(app, 'return')
	await press(app, 'escape')
	await unfinished
	assert.equal(app.state.busy, false)
	assert.equal(app.state.history.at(-1).text, 'Stopped.')
})

async function standIn(t, chat, initialConfig = {provider: 'anthropic', model: 'claude-haiku-4-5', state: 'idle'}) {
	const calls = []
	const config = {...initialConfig}
	const server = createServer(async (req, res) => {
		let raw = ''
		for await (const part of req) raw += part
		const data = raw ? JSON.parse(raw) : null
		const parsedUrl = new URL(req.url, 'http://127.0.0.1')
		calls.push([parsedUrl.pathname, req.method, data, parsedUrl.searchParams.get('session_id')])
		if (parsedUrl.pathname === '/api/ghost/debug') return res.end(JSON.stringify(config))
		if (parsedUrl.pathname === '/api/ghost/stop') return res.end('ok')
		if (parsedUrl.pathname === '/api/ghost/ui-response') return res.end('{"ok":true}')
		if (parsedUrl.pathname === '/api/ghost/chat') {
			res.writeHead(200, {'content-type': 'text/event-stream'})
			res.flushHeaders()
			return chat(res, data)
		}
		res.writeHead(404)
		res.end()
	})
	server.listen(0, '127.0.0.1')
	await once(server, 'listening')
	t.after(() => { server.closeAllConnections(); server.close() })
	const prev = process.env.HYPERIA_MCP_URL
	process.env.HYPERIA_MCP_URL = 'http://127.0.0.1:' + server.address().port + '/mcp'
	t.after(() => {
		if (prev === undefined) delete process.env.HYPERIA_MCP_URL
		else process.env.HYPERIA_MCP_URL = prev
	})
	const app = controller({live: true, sessionId: 'pane-test-1', getWorkspace: () => '/workspace/hyperia'})
	await app.connect()
	press(app, 'tab')
	return {app, calls, config}
}
const sse = event => 'data: ' + JSON.stringify(event) + '\r\n\r\n'

test('Live chat supports all configured providers, parses fragmented SSE and filters controls', async t => {
	const {app, calls, config} = await standIn(t, (res, data) => {
		assert.deepEqual(data, {message: 'hello', session_id: 'pane-test-1', workspace: '/workspace/hyperia'})
		const payload = Buffer.from(': ping\r\n\r\n' + [
			{type: 'tool_start', name: 'terminal_screen', id: '1'},
			{type: 'tool_result', name: 'terminal_screen', output: 'PRIVATE OUTPUT', input: {secret: 'SECRET'}},
			{type: 'text_delta', text: '⭐ '},
			{type: 'text_delta', text: '\x1b[31mresult\x1b[0m'},
			{type: 'done'}
		].map(sse).join(''))
		const split = payload.indexOf('⭐') + 1
		res.write(payload.subarray(0, split))
		setTimeout(() => res.end(payload.subarray(split)), 20)
	})
	assert.equal(app.state.provider, 'anthropic')
	assert.equal(app.state.model, 'claude-haiku-4-5')
	assert.deepEqual(calls.map(c => c[0]), ['/api/ghost/debug'])
	assert.equal(calls[0][3], 'pane-test-1')
	await press(app, 'return')
	assert.equal(calls.length, 1)
	type(app, 'hello')
	await press(app, 'return')
	assert.deepEqual(app.state.history, [
		{kind: 'user', text: 'hello'},
		{kind: 'tool', text: 'terminal_screen'},
		{kind: 'assistant', text: '⭐ result'}
	])
	// Rejects unconfigured provider or concurrent running Ghost session
	for (const [provider, model, st] of [['none', '', 'idle'], ['openai', 'gpt-5-mini', 'running']]) {
		config.provider = provider
		config.model = model
		config.state = st
		type(app, 'do not submit')
		await press(app, 'return')
		assert.equal(app.state.history.at(-1).kind, 'error')
	}
	assert.equal(calls.filter(c => c[1] === 'POST').length, 1)
})

test('Live Update action asks the Ghost agent to check the installed version', async t => {
	let seenMessage = ''
	const {app} = await standIn(t, (res, data) => {
		seenMessage = data.message
		res.end(sse({type: 'text_delta', text: 'Hyperia v0.21.14 is up to date.'}) + sse({type: 'done'}))
	})
	press(app, 'escape')
	await app.activate('update')
	assert.equal(app.state.mode, 'chat')
	assert.match(seenMessage, /version/i)
	assert.match(seenMessage, /deepbluedynamics\.com\/api\/hyperia\/version/)
	assert.equal(app.state.history.at(-1).text, 'Hyperia v0.21.14 is up to date.')
})

test('Esc requests stop only on a turn initiated by this client', async t => {
	let connected
	const received = new Promise(resolve => { connected = resolve })
	const {app, calls} = await standIn(t, res => {
		res.write(sse({type: 'tool_start', name: 'terminal_status'}))
		connected()
	})
	type(app, 'status')
	const running = press(app, 'return')
	await received
	await press(app, 'escape')
	await running
	assert.equal(app.state.busy, false)
	const stops = calls.filter(c => c[0] === '/api/ghost/stop')
	assert.equal(stops.length, 1)
	assert.deepEqual(stops[0][2], {session_id: 'pane-test-1'})
	press(app, 'escape')
	assert.equal(app.state.mode, 'pick')
})

test('Interactive Ghost picker only submits the chosen value', async t => {
	let response
	const {app, calls} = await standIn(t, res => {
		response = res
		res.write(sse({type: 'show_widget', id: 'choice', kind: 'picker', input: {options: [
			{label: 'Option A', value: 'abc'}, {label: 'Option B', value: 'xyz'}
		]}}))
	})
	type(app, 'choose')
	const running = press(app, 'return')
	for (let n = 0; n < 100 && !app.state.notice.includes('option number'); n++) await delay(10)
	assert.match(app.state.notice, /option number/)
	type(app, '2')
	await press(app, 'return')
	assert.deepEqual(calls.at(-1).slice(0, 3), ['/api/ghost/ui-response', 'POST', {id: 'choice', value: 'xyz'}])
	response.end(sse({type: 'done'}))
	await running
	assert.equal(app.state.busy, false)
})
