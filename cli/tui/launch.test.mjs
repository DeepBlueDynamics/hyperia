import {test, beforeEach, afterEach} from 'node:test'
import assert from 'node:assert/strict'
import {choices, launch, parameters} from './launch.mjs'
import {PUBLISHED_VERSION_URL} from './release.mjs'

// Every test replaces fetch. Unexpected traffic always fails, even if caught.
const env = process.env
const originalFetch = globalThis.fetch
const local = 'http://127.0.0.1:9843'
const published = PUBLISHED_VERSION_URL
let calls, queue
beforeEach(() => {
	process.env = {...env, HYPERIA_MCP_URL: local + '/mcp/', HYPERIA_AGENT_TOKEN: 'mock-pane', HYPERIA_CLI_TOKEN: 'mock-cli'}
	calls = []
	queue = []
	globalThis.fetch = async (url, init) => {
		calls.push({url: String(url), ...init})
		assert.ok(queue.length, 'unexpected fetch')
		return queue.shift()
	}
})
afterEach(() => {
	process.env = env
	globalThis.fetch = originalFetch
	assert.equal(queue.length, 0)
	for (const request of calls) assert.equal(request.redirect, 'error')
})

function reply(body, status = 200) {
	queue.push(new Response(typeof body === 'string' ? body : JSON.stringify(body), {status}))
}
const rpc = result => ({id: 1, jsonrpc: '2.0', result})
const content = data => ({content: [{type: 'text', text: typeof data === 'string' ? data : JSON.stringify(data)}]})
const result = data => reply(rpc(content(data)))
const params = i => JSON.parse(calls[i].body).params

test('preview is offline, including updates and all menus', async () => {
	process.env.HYPERIA_MCP_URL = 'https://example.invalid/mcp'
	for (const mode of ['shell', 'agent', 'restore', 'web']) {
		const names = await choices(mode, false)
		assert.ok(names.length)
		assert.match(await launch(mode, names[0], false), /Preview only/)
	}
	for (const mode of ['dashboard', 'update']) assert.match(await launch(mode, '', false), /Preview only/)
	await assert.rejects(launch('configure', '', false), /\/config/)
	assert.deepEqual(await choices('update', true), [])
	assert.equal(calls.length, 0)
})

test('dashboard opens Overwatch on the actual local sidecar, using pane then CLI token', async () => {
	result({paneId: 'demo'})
	reply('event: message\ndata: ' + JSON.stringify(rpc(content({paneId: 'demo2'}))) + '\n\n')
	await launch('dashboard', 'https://ignored.invalid', true)
	delete process.env.HYPERIA_AGENT_TOKEN
	await launch('dashboard', '', true)
	for (const i of [0, 1]) {
		assert.equal(calls[i].url, local + '/mcp')
		assert.equal(calls[i].method, 'POST')
		assert.equal(calls[i].headers.Authorization, 'Bearer ' + (i === 0 ? 'mock-pane' : 'mock-cli'))
		assert.deepEqual(params(i), {name: 'terminal_split', arguments: {url: local + '/dashboard'}})
	}
	await assert.rejects(launch('configure', '', true), /\/config/)
})

test('workspace restore uses a name only, separate from saved tabs', async () => {
	result({workspaces: [{name: 'chonk.cpp', valid: true}, {name: 'broken', valid: false}, {name: 'x'}, {name: 'x'}]})
	assert.deepEqual(await choices('restore', true), ['chonk.cpp', 'x'])
	assert.deepEqual(params(0), {name: 'workspace_list', arguments: {}})
	result({ok: true, restored: {windows: 1}})
	assert.match(await launch('restore', ' chonk.cpp ', true), /new windows/)
	assert.deepEqual(params(1), {name: 'workspace_restore', arguments: {name: 'chonk.cpp'}})
	for (const name of ['', '..', 'a/b', 'x\\y', 'file?', 'z'.repeat(101)]) await assert.rejects(launch('restore', name, true), /workspace/)
	assert.equal(calls.length, 2)
})

test('rank relevant profiles first and keep custom profiles, never send shell commands', async () => {
	const profiles = [{name: 'Team', shell: 'C:\\bin\\codex.exe'}, {name: 'Bash'}, {name: 'Claude Code'},
		{name: 'PowerShell 7'}, {name: 'Assistant', kind: 'agent'}, {name: 'Assistant', kind: 'agent'}, {name: 'bad\x1b'}, {name: ''}]
	const data = {profiles, defaultProfile: 'PowerShell 7'}
	result(data)
	reply(rpc({structuredContent: data}))
	assert.deepEqual(await choices('shell', true), ['PowerShell 7', 'Bash', 'Team', 'Claude Code', 'Assistant'])
	assert.deepEqual(await choices('agent', true), ['Team', 'Claude Code', 'Assistant', 'PowerShell 7', 'Bash'])
	assert.deepEqual(params(0), {name: 'settings_list_profiles', arguments: {}})
	result({paneId: 'uuid'})
	await launch('agent', 'Custom $profile', true)
	assert.deepEqual(params(2), {name: 'terminal_split', arguments: {profile: 'Custom $profile'}})
})

test('web history is per process, successful only, unique, newest first and omits credentials', async () => {
	assert.deepEqual(await choices('web', true), [])
	for (const url of ['localhost:3000/docs', 'example.com', 'localhost:3000/docs', 'https://login.example/oauth?token=secret#secret']) {
		result({paneId: 'uuid'})
		assert.doesNotMatch(await launch('web', url, true), /secret/)
	}
	assert.deepEqual(params(3), {name: 'terminal_split', arguments: {url: 'https://login.example/oauth?token=secret#secret'}})
	for (const unsafe of ['file:///etc/passwd', 'javascript:alert(1)', 'https://foo:bar@host/', 'https://abc\x1b']) {
		assert.throws(() => parameters('web', unsafe))
	}
	result({error: 'blocked'})
	await assert.rejects(launch('web', 'failed.example', true), /blocked/)
	assert.deepEqual(await choices('web', true), ['https://login.example/', 'https://localhost:3000/docs', 'https://example.com/'])
})

test('reject remote or credential-bearing sidecar URLs before any I/O', async () => {
	for (const url of ['file:///mcp', 'https://localhost.bad.example/mcp', 'http://user@localhost/mcp', 'http://localhost/oops',
		'http://localhost?code=test', 'http://localhost/mcp#fragment', ':::']) {
		process.env.HYPERIA_MCP_URL = url
		await assert.rejects(launch('update', '', true), /local Hyperia/)
		await assert.rejects(launch('dashboard', '', true), /local Hyperia/)
		await assert.rejects(choices('agent', true), /local Hyperia/)
	}
	assert.equal(calls.length, 0)
})

test('read-only update queries deepbluedynamics.com and compares numeric components', async () => {
	assert.equal(published, 'https://deepbluedynamics.com/api/hyperia/version')
	for (const [running, latest, expected] of [
		[{version: 'v0.9.5'}, '0.10.1\n', /v0.10.1 available/],
		['v2.1', {ok: true, tag_name: 'v2.1.0', version: '2.1.0'}, /up to date/],
		[{version: '0.21.12'}, {ok: true, tag_name: 'v0.21.11', version: '0.21.11'}, /ahead/],
		['1.4.10', '1.4.9', /ahead/]
	]) {
		reply(running)
		reply(latest)
		assert.match(await launch('update', '', true), expected)
		assert.deepEqual(calls.slice(-2).map(r => r.url), [local + '/api/status', published])
	}
	for (const request of calls) {
		assert.equal(request.method || 'GET', 'GET')
		assert.equal(request.body, undefined)
		assert.equal(request.headers, undefined)
	}
})

test('invalid release never presented as an update, stop early for invalid local version', async () => {
	reply({version: 'broken'})
	await assert.rejects(launch('update', '', true), /Invalid installed/)
	assert.equal(calls.length, 1)
	for (const v of ['<!doctype html>', '0.1.1; exit', 'v1', '1.2.3.4', {}, {version: 42}]) {
		reply({version: 'v1.0'})
		reply(v)
		await assert.rejects(launch('update', '', true), /Invalid published/)
	}
})

test('fail closed on HTTP, RPC, tool, embedded service and malformed errors', async () => {
	reply('', 403)
	await assert.rejects(launch('shell', 'Bash', true), /doctor/)
	reply({id: 1, error: {message: 'RPC refused'}})
	await assert.rejects(choices('agent', true), /RPC refused/)
	reply(rpc({...content('Tool refused'), isError: true}))
	await assert.rejects(choices('restore', true), /Tool refused/)
	result({ok: false, message: 'permission denied'})
	await assert.rejects(launch('dashboard', '', true), /permission denied/)
	result('workspace not found')
	await assert.rejects(launch('restore', 'unknown', true), /workspace not found/)
	result({profiles: false})
	await assert.rejects(choices('shell', true), /Missing profiles/)
	reply('garbage')
	await assert.rejects(launch('shell', 'Bash', true), /Unrecognized/)
})

test('pending split is held, workspace restore must be requested again after consent', async () => {
	result({pending: true, ok: false})
	await assert.rejects(launch('shell', 'Bash', true), /Do not retry/)
	result({pending: true, ok: false})
	await assert.rejects(launch('restore', 'chonk.cpp', true), /request the workspace again/)
	assert.equal(calls.length, 2)
})
