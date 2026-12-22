import test from 'node:test'
import assert from 'node:assert/strict'
import {createServer} from 'node:http'
import {once} from 'node:events'
import {controller} from './controller.mjs'
import {frame, hitTest, providerLabel} from './screen.mjs'

const press = (app, name, ctrl = false) => app.key('', {name, ctrl})
const type = (app, text) => { for (const c of text) app.key(c, {name: c.toLowerCase()}) }
const textOf = grid => grid.map(r => r.map(c => c?.[0] || ' ').join('')).join('\n')

async function mockSidecar(t) {
	const posts = []
	let saved = {provider: 'ollama', model: 'qwen3:14b', n8_danger: false, keys: {}, services: {ollama: {port: 11434}}}
	const server = createServer(async (req, res) => {
		let raw = ''
		for await (const part of req) raw += part
		const body = raw ? JSON.parse(raw) : null
		const pathname = new URL(req.url, 'http://127.0.0.1').pathname
		if (req.method === 'POST') posts.push([pathname, body])
		res.setHeader('content-type', 'application/json')
		if (pathname === '/api/ghost/debug') {
			return res.end(JSON.stringify({
				state: 'idle',
				provider: saved.provider,
				model: saved.model,
				ollama_reachable: true,
				model_installed: saved.provider === 'ollama' ? saved.model === 'qwen3:8b' : null,
				installed_models: ['qwen3:8b']
			}))
		}
		if (pathname === '/api/agent/config' && req.method === 'GET') {
			return res.end(JSON.stringify({ok: true, configured: true, ...saved}))
		}
		if (pathname === '/api/agent/config' && req.method === 'POST') {
			if (body.provider) saved.provider = body.provider
			if (body.model) saved.model = body.model
			if (typeof body.n8_danger === 'boolean') saved.n8_danger = body.n8_danger
			return res.end(JSON.stringify({ok: true}))
		}
		if (pathname === '/api/agent/models') {
			return res.end(JSON.stringify({
				ok: true,
				providers: {
					ollama: {
						models: [
							{id: 'qwen3:8b', label: 'qwen3:8b (installed)', installed: true, cloud: false},
							{id: 'gemma4:cloud', label: 'gemma4:cloud (cloud)', installed: false, cloud: true},
							{id: 'qwen3:14b', label: 'qwen3:14b (not pulled)', installed: false, cloud: false}
						]
					}
				}
			}))
		}
		if (req.url === '/api/n8/providers') {
			return res.end(JSON.stringify({
				ok: true,
				installed: true,
				path: 'n8',
				providers: ['antigravity', 'codex', 'opencode2'],
				provider_models: {
					antigravity: [
						{id: 'gemini-helium-low', base: 'gemini-helium', label: 'Gemini Helium (Low)', levels: ['low', 'medium', 'high', 'xhigh']},
						{id: 'gemini-4-hydrogen-low', base: 'gemini-4-hydrogen', label: 'Gemini Hydrogen (Low)', levels: ['low', 'medium', 'high', 'xhigh']},
						{id: 'default', label: 'Provider default (n8 configured)'}
					],
					codex: [{id: 'gpt-5-mini', label: 'GPT-5 Mini (fast / cheap)'}],
					opencode2: [{id: 'default', label: 'Provider default (n8 configured)'}]
				},
				local_agents: []
			}))
		}
		if (req.url === '/api/agent/services') {
			return res.end(JSON.stringify({ok: true, services: {ollama: {running: true, container: 'daemon'}, nemesis8: {running: true, containers: ['n8-merry-eel']}}}))
		}
		if (req.url === '/api/radio/setup') {
			return res.end(JSON.stringify({ok: true, has_token: false, bind_active: '127.0.0.1', bind_configured: '127.0.0.1', port: 9800, lan_ip: '192.168.1.25'}))
		}
		if (pathname === '/api/radio/setup/token' && req.method === 'POST') {
			return res.end(JSON.stringify({
				ok: true,
				scope: 'radio',
				token: 'hyp_agent_67f1160ebedec46dab25c999cd4903112233445566778899aabbccddeeff0011',
				env_snippet: 'HYPERIA_URL=http://192.168.1.25:9800\nHYPERIA_AGENT_TOKEN=hyp_agent_67f1160ebedec46dab25c999cd4903112233445566778899aabbccddeeff0011',
				ssh_tunnel_cmd: 'ssh -N -R 9800:127.0.0.1:9800 pi@host'
			}))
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

test('/config shows Ghost Provider & Model, vertical provider list, Ollama cloud pull, and Antigravity level cycling', async t => {
	const {origin, getSaved} = await mockSidecar(t)
	const runCmds = []
	const app = controller({
		live: true,
		inlineConfig: true,
		sidecarOrigin: origin,
		open: async (mode, value) => {
			if (mode === 'run_command') {
				runCmds.push(value)
				return `Ran ${value}`
			}
			return null
		}
	})
	await app.connect()
	assert.match(app.state.notice, /qwen3:14b.*not pulled/)

	// Clicking [C] opens /config hub with "Ghost Provider & Model", n8 --danger checkbox, and NO web config link
	await app.key('c')
	assert.equal(app.state.mode, 'config')
	const cfgOut = textOf(frame(app.state, 80, 24).grid)
	assert.match(cfgOut, /Ghost Provider & Model/)
	assert.match(cfgOut, /Hertz \/ Radio/)
	assert.match(cfgOut, /Services/)
	assert.match(cfgOut, /\[ \] Nemesis8 --danger/)
	assert.doesNotMatch(cfgOut, /Open web config|\/agent\/config/)

	// Toggling D checks the n8 --danger box and persists n8_danger: true
	await app.key('d')
	assert.equal(app.state.config.n8Danger, true)
	assert.equal(getSaved().n8_danger, true)
	assert.match(textOf(frame(app.state, 80, 24).grid), /\[✓\] Nemesis8 --danger/)
	await app.key('d')
	assert.equal(app.state.config.n8Danger, false)
	assert.equal(getSaved().n8_danger, false)

	// Pressing 1 opens vertical Ghost Provider list
	await app.key('1')
	assert.equal(app.state.mode, 'provider')
	assert.equal(app.state.config.providerStep, 'providers')
	const listOut = textOf(frame(app.state, 86, 28).grid)
	assert.match(listOut, /\[1\] Ollama \(Local & Cloud\)/)
	assert.match(listOut, /\[2\] Antigravity \(n8\)/)
	assert.match(listOut, /\[4\] Opencode2 \(n8\)/)
	assert.match(listOut, /not built · n8 build --claude/)

	// Open Ollama (1) — pre-selects unpulled local model (qwen3:14b), P triggers `ollama pull`,
	// while moving up to gemma4:cloud marks it ready without blocking as "not pulled"
	await app.key('1')
	assert.equal(app.state.config.providerStep, 'models')
	assert.equal(app.state.config.provider, 'ollama')
	assert.equal(app.state.config.models[app.state.config.modelIndex].id, 'qwen3:14b')
	await app.key('p')
	assert.deepEqual(runCmds, ['ollama pull qwen3:14b'])
	press(app, 'up')
	assert.equal(app.state.config.models[app.state.config.modelIndex].id, 'gemma4:cloud')
	assert.match(app.state.notice, /Ollama Cloud model — ready to use/)

	// Esc back to vertical provider list, pick Antigravity (2), cycle level low -> medium, save
	await press(app, 'escape')
	assert.equal(app.state.config.providerStep, 'providers')
	await app.key('2')
	assert.equal(app.state.config.provider, 'n8:antigravity')
	assert.equal(app.state.config.models[0].id, 'gemini-helium-low')
	await app.key('l')
	assert.equal(app.state.config.effortLevel, 'medium')
	assert.equal(app.state.config.models[0].id, 'gemini-helium-medium')
	await press(app, 'return')
	assert.equal(getSaved().provider, 'n8:antigravity')
	assert.equal(getSaved().model, 'gemini-helium-medium')
	assert.equal(providerLabel(app.state.provider), 'Antigravity (n8)')
	assert.equal(app.state.mode, 'pick')
})

test('Chat slash commands /provider, /hertz, /services and clickable model badge work locally', async t => {
	const {origin} = await mockSidecar(t)
	const copied = []
	const app = controller({live: true, inlineConfig: true, sidecarOrigin: origin, copyText: txt => copied.push(txt)})
	await app.connect()

	// Model badge on shelf is clickable and targets 'provider'
	const {hits} = frame(app.state, 80, 24, 0, true)
	const badge = hits.find(h => h.id === 'provider')
	assert.ok(badge, 'model badge on shelf should be clickable')
	assert.equal(hitTest(app.state, 80, 24, badge.x + 1, badge.y), 'provider')

	// Slash command /hertz from chat mints radio snippet in-TUI without truncating the token
	press(app, 'tab')
	type(app, '/hertz')
	await press(app, 'return')
	assert.equal(app.state.mode, 'hertz')
	await app.key('m')
	const fullTok = 'hyp_agent_67f1160ebedec46dab25c999cd4903112233445566778899aabbccddeeff0011'
	const hzOutWide = textOf(frame(app.state, 120, 30).grid)
	assert.ok(hzOutWide.includes('HYPERIA_AGENT_TOKEN=' + fullTok), 'full radio token must not be truncated on wide pane')
	assert.match(hzOutWide, /Copy token/)
	assert.match(hzOutWide, /ssh -N -R/)
	// Pressing C copies the exact raw token; pressing E copies the full .env snippet
	await app.key('c')
	assert.equal(copied.at(-1), fullTok)
	await app.key('e')
	assert.ok(copied.at(-1).includes('HYPERIA_AGENT_TOKEN=' + fullTok))
	await press(app, 'escape')
	assert.equal(app.state.mode, 'chat')
	type(app, '/services')
	await press(app, 'return')
	await new Promise(r => setTimeout(r, 30))
	assert.equal(app.state.mode, 'services')
	const svcOut = textOf(frame(app.state, 96, 26).grid)
	assert.match(svcOut, /Nemesis8/)
	assert.match(svcOut, /Ollama/)
	assert.match(svcOut, /Ollaya/)
	assert.match(svcOut, /Grub Crawler/)
	assert.match(svcOut, /Ferricula \/ Steve/)
	assert.doesNotMatch(svcOut, /Transcription/i)

	// Move down to Ollaya (index 2), cycle mode with M, then edit URL with E, type custom port & save
	press(app, 'down')
	press(app, 'down')
	await app.key('m')
	assert.equal(app.state.config.services.ollaya.mode, 'fast_path')
	await app.key('e')
	assert.equal(app.state.config.serviceEditId, 'ollaya')
	assert.equal(app.state.input, 'http://127.0.0.1:11435', 'Ollaya default port must be 11435')
	// Backspace last digit and type '6' to confirm live editing works cleanly
	await press(app, 'backspace')
	type(app, '6')
	assert.equal(app.state.input, 'http://127.0.0.1:11436')
	await press(app, 'return')
	assert.equal(app.state.config.serviceEditId, '')
})

test('Unified /config accordion expands Ferricula inline (URL, Mode, masked Token), and click-outside / bottom chat bar escape menus', async t => {
	const {origin, posts} = await mockSidecar(t)
	const app = controller({live: true, inlineConfig: true, sidecarOrigin: origin})
	await app.connect()

	// Enter /config from chat so stepping back returns to chat
	press(app, 'tab')
	assert.equal(app.state.mode, 'chat')
	type(app, '/config')
	await press(app, 'return')
	await new Promise(r => setTimeout(r, 30))
	assert.equal(app.state.mode, 'config')

	// Services section starts open inline in /config (no duplicate disappearing screen)
	const cfgGrid = frame(app.state, 100, 30).grid
	const cfgText = textOf(cfgGrid)
	assert.match(cfgText, /▾ \[3\] Services/)
	assert.match(cfgText, /Ferricula \/ Steve/)

	// Clicking [2] Hertz / Radio via cfg:hertz hit target opens Hertz Pi Setup (regression: target was undefined)
	const cfgHits = frame(app.state, 100, 30, 0, true).hits
	const hertzHit = cfgHits.find(h => h.id === 'cfg:hertz')
	assert.ok(hertzHit, 'cfg:hertz hit target must exist in /config')
	await app.activate(hertzHit.id)
	assert.equal(app.state.mode, 'hertz', 'clicking [2] Hertz / Radio in /config must open /hertz')
	await app.activate('back')
	assert.equal(app.state.mode, 'config')

	// Walk down with arrows straight to Ferricula / Steve and hit Enter to expand URL, Mode, Operator Token inline
	for (let i = 0; i < 8; i++) press(app, 'down')
	await press(app, 'return')
	assert.equal(app.state.config.serviceExpanded, 'ferricula')
	const expText = textOf(frame(app.state, 100, 30).grid)
	assert.match(expText, /URL/)
	assert.match(expText, /Mode/)
	assert.match(expText, /Operator Token/)

	// Down to Mode -> Enter cycles off -> talk_only
	press(app, 'down')
	await press(app, 'return')
	assert.equal(app.state.config.services.ferricula.mode, 'talk_only')

	// Down to Operator Token -> Enter opens masked inline edit, renders bullets, saves via POST /api/agent/config
	press(app, 'down')
	await press(app, 'return')
	assert.equal(app.state.config.serviceEditId, 'ferricula_token')
	type(app, 'secret123')
	const maskedText = textOf(frame(app.state, 100, 30).grid)
	assert.match(maskedText, /•••••••••/)
	assert.doesNotMatch(maskedText, /secret123/)

	// Clicking empty starfield outside menu while editing cancels just the edit first
	const outsideHit = hitTest(app.state, 100, 30, 0, 5)
	assert.equal(outsideHit, 'outside_dismiss')
	await app.activate(outsideHit)
	assert.equal(app.state.mode, 'config')
	assert.equal(app.state.config.serviceEditId, '')

	// Re-open token edit, paste and submit cleanly
	await press(app, 'return')
	type(app, 'tok_live_abc')
	await press(app, 'return')
	assert.ok(posts.some(([p, b]) => p === '/api/agent/config' && b?.ferricula?.token === 'tok_live_abc'))

	// Clicking empty starfield again steps back out of /config to chat
	await app.activate(hitTest(app.state, 100, 30, 0, 5))
	assert.equal(app.state.mode, 'chat')

	// Re-enter /config and click the bottom chat bar directly to jump straight to Hyperia chat
	type(app, '/config')
	await press(app, 'return')
	assert.equal(app.state.mode, 'config')
	const {hits} = frame(app.state, 100, 30, 0, true)
	const chatBar = hits.find(h => h.id === 'chat')
	assert.ok(chatBar, 'bottom chat prompt bar must be clickable from /config')
	await app.activate(hitTest(app.state, 100, 30, chatBar.x + 2, chatBar.y))
	assert.equal(app.state.mode, 'chat')
})

