import test from 'node:test'
import assert from 'node:assert/strict'
import {createServer} from 'node:http'
import {once} from 'node:events'
import {controller} from './controller.mjs'
import {frame, hitTest} from './screen.mjs'

const press = (app, name, ctrl = false) => app.key('', {name, ctrl})
const type = (app, text) => { for (const c of text) app.key(c, {name: c.toLowerCase()}) }
const textOf = grid => grid.map(r => r.map(c => c?.[0] || ' ').join('')).join('\n')

async function mockSidecar(t) {
	const posts = []
	let saved = {provider: 'ollama', model: 'glm-5.3-flash', keys: {anthropic: true, openai: false, grok: false, gemini: false}, services: {ollama: {port: 11434}}}
	const server = createServer(async (req, res) => {
		let raw = ''
		for await (const part of req) raw += part
		const body = raw ? JSON.parse(raw) : null
		if (req.method === 'POST') posts.push([req.url, body])
		res.setHeader('content-type', 'application/json')
		if (req.url === '/api/ghost/debug') {
			return res.end(JSON.stringify({
				state: 'idle',
				provider: saved.provider,
				model: saved.model,
				ollama_reachable: true,
				model_installed: saved.provider === 'ollama' ? saved.model === 'qwen3:8b' : null,
				installed_models: ['qwen3:8b']
			}))
		}
		if (req.url === '/api/agent/config' && req.method === 'GET') {
			return res.end(JSON.stringify({ok: true, configured: true, ...saved}))
		}
		if (req.url === '/api/agent/config' && req.method === 'POST') {
			if (body.provider) saved.provider = body.provider
			if (body.model) saved.model = body.model
			if (body.keys) {
				for (const [k, v] of Object.entries(body.keys)) saved.keys[k] = v !== '-'
			}
			return res.end(JSON.stringify({ok: true}))
		}
		if (req.url === '/api/agent/models') {
			return res.end(JSON.stringify({
				ok: true,
				providers: {
					ollama: {models: [{id: 'qwen3:8b', label: 'qwen3:8b (installed)'}, {id: 'gemma4:e4b', label: 'gemma4:e4b'}]},
					claude: {models: [{id: 'claude-haiku-4-5', label: 'claude-haiku-4-5'}, {id: 'claude-sonnet-4-6', label: 'claude-sonnet-4-6'}]}
				}
			}))
		}
		if (req.url === '/api/agent/keycheck') {
			return res.end(JSON.stringify({ok: true, providers: {anthropic: 'ok', openai: 'none', grok: 'none', gemini: 'none'}}))
		}
		if (req.url === '/api/agent/services') {
			return res.end(JSON.stringify({ok: true, services: {ollama: {running: true, container: 'daemon'}, nemesis8: {running: true, containers: ['n8-merry-eel']}}}))
		}
		if (req.url === '/api/radio/setup') {
			return res.end(JSON.stringify({ok: true, has_token: false, bind_active: '127.0.0.1', bind_configured: '127.0.0.1', port: 9800, lan_ip: '192.168.1.25'}))
		}
		if (req.url === '/api/radio/setup/token') {
			return res.end(JSON.stringify({ok: true, scope: 'radio', env_snippet: 'HYPERIA_URL=http://192.168.1.25:9800\nHYPERIA_TOKEN=hyp_agent_test', ssh_tunnel_cmd: 'ssh -N -R 9800:127.0.0.1:9800 pi@host'}))
		}
		if (req.url === '/api/radio/setup/config') {
			return res.end(JSON.stringify({ok: true, bind_configured: body.bind || '127.0.0.1', needs_restart: body.bind === '0.0.0.0'}))
		}
		res.writeHead(404)
		res.end()
	})
	server.listen(0, '127.0.0.1')
	await once(server, 'listening')
	t.after(() => { server.closeAllConnections(); server.close() })
	const origin = 'http://127.0.0.1:' + server.address().port
	return {origin, posts, getSaved: () => saved}
}

test('/config opens top-level hub, /provider switches model, masks API key, and updates shelf', async t => {
	const {origin, posts, getSaved} = await mockSidecar(t)
	const app = controller({live: true, inlineConfig: true, sidecarOrigin: origin})
	await app.connect()
	assert.match(app.state.notice, /ollama pull glm-5\.3-flash/)

	// Clicking [C] opens /config hub when inlineConfig is enabled
	await app.key('c')
	assert.equal(app.state.mode, 'config')
	const cfgOut = textOf(frame(app.state, 80, 24).grid)
	assert.match(cfgOut, /Provider & Model/)
	assert.match(cfgOut, /Hertz \/ Radio/)
	assert.match(cfgOut, /Services/)

	// Pressing 1 opens /provider inside TUI
	await app.key('1')
	assert.equal(app.state.mode, 'provider')
	assert.equal(app.state.config.provider, 'ollama')
	assert.equal(app.state.config.models[0].id, 'qwen3:8b')

	// Switch to Anthropic via [1] and test masked API key input
	await app.key('1')
	assert.equal(app.state.config.provider, 'anthropic')
	press(app, 'k', true)
	assert.equal(app.state.config.promptKind, 'apikey')
	type(app, 'sk-ant-secret123')
	const maskedScreen = textOf(frame(app.state, 80, 24).grid)
	assert.ok(!maskedScreen.includes('sk-ant-secret123'), 'API key must be masked on screen')
	assert.match(maskedScreen, /••••••/)
	await press(app, 'return')
	assert.ok(posts.some(([u, b]) => u === '/api/agent/config' && b.keys?.anthropic === 'sk-ant-secret123'))

	// Save custom model ID directly
	type(app, 'claude-opus-4-7')
	await press(app, 'return')
	assert.equal(getSaved().provider, 'anthropic')
	assert.equal(getSaved().model, 'claude-opus-4-7')
	assert.equal(app.state.provider, 'anthropic')
	assert.equal(app.state.model, 'claude-opus-4-7')
	assert.equal(app.state.mode, 'pick')
})

test('Chat slash commands /provider, /hertz, /services and clickable model badge work locally', async t => {
	const {origin} = await mockSidecar(t)
	const app = controller({live: true, inlineConfig: true, sidecarOrigin: origin})
	await app.connect()

	// Model badge on shelf is clickable and targets 'provider'
	const {hits} = frame(app.state, 80, 24, 0, true)
	const badge = hits.find(h => h.id === 'provider')
	assert.ok(badge, 'model badge on shelf should be clickable')
	assert.equal(hitTest(app.state, 80, 24, badge.x + 1, badge.y), 'provider')

	// Slash command /hertz from chat mints radio snippet in-TUI
	press(app, 'tab')
	type(app, '/hertz')
	await press(app, 'return')
	assert.equal(app.state.mode, 'hertz')
	await app.key('m')
	const hzOut = textOf(frame(app.state, 80, 26).grid)
	assert.match(hzOut, /HYPERIA_TOKEN=hyp_agent_test/)
	assert.match(hzOut, /ssh -N -R/)

	// Esc returns to chat, then /services works
	await press(app, 'escape')
	assert.equal(app.state.mode, 'chat')
	type(app, '/services')
	await press(app, 'return')
	assert.equal(app.state.mode, 'services')
	const svcOut = textOf(frame(app.state, 80, 24).grid)
	assert.match(svcOut, /Ollama/)
	assert.match(svcOut, /Nemesis8/)
})
