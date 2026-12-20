import test from 'node:test'
import assert from 'node:assert/strict'
import {controller} from './ghost.mjs'
import {frame, render, hitTest, resetFrame, providerLabel} from './screen.mjs'

function asText(grid) {
	return grid.map(row => Array.from(row, cell => cell?.[0] ?? ' ').join('')).join('\n')
}

test('Picker, fields and prompt stay within the actual cell grid', () => {
	for (const [cols, rows] of [[21, 6], [22, 8], [24, 10], [37, 12], [45, 17], [48, 66], [54, 24], [86, 44], [120, 90], [176, 15]]) {
		for (const mode of ['pick', 'shell', 'chat', 'restore', 'web', 'agent', 'sessions', 'add_profile']) {
			const state = {...controller().state, mode, notice: 'Shared Ghost · tools can act without confirmation', choices: ['One', 'Two']}
			for (const t of [0, 1.2, 6.7]) {
				const {grid, hits} = frame(state, cols, rows, t)
				assert.equal(grid.length, rows)
				assert.ok(grid.every(row => row.length === cols))
				for (const target of hits) {
					assert.ok(target.x >= 0 && target.x + target.width <= cols && target.y >= 0 && target.y < rows, JSON.stringify([cols, rows, target]))
				}
				if (mode === 'pick' && cols >= 22) for (const k of 'WSHORU') assert.ok(asText(grid).includes('[' + k + ']'))
			}
		}
	}
})
test('Shelf header formats all configured providers cleanly', () => {
	assert.equal(providerLabel('anthropic'), 'Anthropic')
	assert.equal(providerLabel('openai'), 'OpenAI')
	assert.equal(providerLabel('gemini'), 'Gemini')
	assert.equal(providerLabel('grok'), 'Grok')
	assert.equal(providerLabel('ollama'), 'Ollama')
	const s = {...controller().state, live: true, provider: 'anthropic', model: 'claude-haiku-4-5'}
	assert.match(asText(frame(s, 86, 44).grid), /Anthropic \/ claude-haiku-4-5/)
})
test('Update target works with a click and preserves the prompt', async () => {
	const app = controller()
	const {grid, hits} = frame(app.state, 86, 44)
	assert.doesNotMatch(asText(grid), /install.ps1|iex|curl/)
	const target = hits.find(hit => hit.id === 'update')
	const name = hitTest(app.state, 86, 44, target.x + 3, target.y)
	assert.equal(name, 'update')
	await app.activate(name)
	assert.match(asText(frame(app.state, 86, 44).grid), /newer version of Hyperia/)
	assert.equal(app.state.mode, 'chat')
})
test('Animated area stops before the prompt, and never obscures transcript', () => {
	const s = controller().state
	s.mode = 'chat'
	s.history = [{kind: 'user', text: 'What is running?'}, {kind: 'assistant', text: 'Short answer.'}]
	const a = frame(s, 76, 46, 1), b = frame(s, 76, 46, 4)
	assert.notDeepEqual(a.grid, b.grid)
	assert.deepEqual(a.grid.slice(-10), b.grid.slice(-10))
	s.motion = false
	assert.deepEqual(frame(s, 76, 46, 1), frame(s, 76, 46, 4))
})
test('Mouse selects a profile, then submit confirms it', async () => {
	const a = controller()
	await a.activate('agent')
	const tap = id => {
		const {x, y} = frame(a.state, 80, 30).hits.find(item => item.id === id)
		return a.activate(hitTest(a.state, 80, 30, x, y))
	}
	await tap('option:1')
	assert.equal(a.state.input, 'Codex')
	await tap('submit')
	assert.match(a.state.notice, /Codex/)
	assert.equal(a.state.mode, 'pick')
	assert.match(asText(frame(a.state, 80, 30).grid), /Codex/)
})
test('Redraws are incremental, scrolling is bounded, resizes repaint', () => {
	const s = controller().state
	resetFrame()
	assert.match(render(s, 80, 24, 1), /\x1b\[2J/)
	assert.equal(render(s, 80, 24, 1), '')
	assert.doesNotMatch(render(s, 80, 24, 3), /\x1b\[2J/)
	assert.match(render(s, 40, 50, 3), /\x1b\[2J/)
	s.mode = 'chat'
	s.history = [{kind: 'assistant', text: 'row\n'.repeat(200) + 'Last line.'}]
	s.scroll = 9000
	const first = asText(frame(s, 60, 30).grid)
	assert.doesNotMatch(first, /Last line/)
	assert.ok(s.scroll < 200)
	s.scroll = 0
	assert.match(asText(frame(s, 60, 30).grid), /Last line/)
})
test('Grouped agent options render metal vs container sections without Built-in Hyperia', async () => {
	const a = controller({
		options: async () => [
			{value: 'Claude Code', label: 'Claude Code', group: 'Local (metal)', badge: '[metal]'},
			{value: 'Antigravity', label: 'Antigravity', group: 'Local (metal)', badge: '[metal]'},
			{value: 'n8: opencode2', label: 'n8: opencode2', group: 'Nemesis8 (container)', badge: '[container]'},
			{value: '+ add an agent', label: '+ add an agent', group: 'Custom', badge: ''}
		]
	})
	await a.activate('agent')
	const {grid, hits} = frame(a.state, 86, 36)
	const text = asText(grid)
	assert.match(text, /LOCAL \(METAL\)/)
	assert.match(text, /NEMESIS8 \(CONTAINER\)/)
	assert.match(text, /CUSTOM/)
	assert.doesNotMatch(text, /BUILT-IN/)
	assert.match(text, /\[metal\]/)
	assert.match(text, /\[container\]/)
	const opt2 = hits.find(h => h.id === 'option:2')
	assert.ok(opt2, 'expected hitbox for n8: opencode2')
	// Row above option:2 is the NEMESIS8 (CONTAINER) header — must not be clickable
	assert.equal(hitTest(a.state, 86, 36, opt2.x + 2, opt2.y - 1), null)
	await a.activate(hitTest(a.state, 86, 36, opt2.x + 2, opt2.y))
	assert.equal(a.state.input, 'n8: opencode2')
})
test('In-TUI Add Custom Agent form collects fields, validates, and saves without HTML modal', async () => {
	const saved = []
	const a = controller({
		options: async () => [
			{value: 'Claude Code', label: 'Claude Code', group: 'Local (metal)', badge: '[metal]'},
			...saved.map(s => ({value: s.name, label: s.name, group: 'Local (metal)', badge: '[metal]'})),
			{value: '+ add an agent', label: '+ add an agent', group: 'Custom', badge: ''}
		],
		open: async (mode, value) => {
			if (mode === 'agent' && value === '+ add an agent') {
				a.openAddProfile('agent')
				return null
			}
			if (mode === 'add_profile') {
				const payload = JSON.parse(value)
				saved.push(payload)
				return `Saved agent "${payload.name}".`
			}
			return null
		}
	})
	await a.activate('agent')
	// Select "+ add an agent" and press Enter
	await a.activate('option:1')
	await a.activate('submit')
	assert.equal(a.state.mode, 'add_profile')
	assert.equal(a.state.addProfile.kind, 'agent')
	assert.match(asText(frame(a.state, 86, 36).grid), /Add Custom Harness/)

	// Type name -> Enter advances to Executable
	for (const ch of 'Aider') a.key(ch, {name: ch.toLowerCase()})
	await a.key('\r', {name: 'return'})
	assert.equal(a.state.addProfile.fieldIndex, 1)

	// Type executable -> Tab to Arguments -> type args -> Tab to Env -> type KEY=VAL
	for (const ch of 'aider') a.key(ch, {name: ch.toLowerCase()})
	a.key('\t', {name: 'tab'})
	assert.equal(a.state.addProfile.fieldIndex, 2)
	for (const ch of '--model, sonnet') a.key(ch, {name: ch.toLowerCase()})
	a.key('\t', {name: 'tab'})
	assert.equal(a.state.addProfile.fieldIndex, 3)
	for (const ch of 'FOO=bar') a.key(ch, {name: ch.toLowerCase()})

	// Save via Enter -> returns to agent list with saved profile
	await a.key('\r', {name: 'return'})
	assert.equal(saved.length, 1)
	assert.deepEqual(saved[0], {
		kind: 'agent',
		name: 'Aider',
		originalName: '',
		executable: 'aider',
		args: '--model, sonnet',
		env: {FOO: 'bar'},
		defaultBaseShell: ''
	})
	assert.equal(a.state.mode, 'agent')
	assert.match(a.state.notice, /Saved agent "Aider"/)
	assert.ok(a.state.choices.includes('Aider'))
})
test('Background renders waves without ghost sprite and stars across full height', () => {
	const s = controller().state
	const {grid} = frame(s, 100, 44, 1.5)
	const fullText = asText(grid)
	assert.doesNotMatch(fullText, /[▀▄]/, 'ghost half-block sprite should be removed')
	assert.match(fullText, /[\u2801-\u28ff]/, 'braille waves should still render')
	const topBand = asText(grid.slice(0, 10))
	assert.match(topBand, /[·⋆✦]/, 'stars should extend into the top band of the pane')
})
test('In-pane picker hides beside-focused-pane text and renders animated themed progress loader', () => {
	const s = {...controller().state, live: true, inPane: true, mode: 'agent', choices: ['Claude Code']}
	const idleText = asText(frame(s, 86, 36, 0).grid)
	assert.doesNotMatch(idleText, /beside the focused pane/)

	const loadingState = {...s, choices: [], loadingOptions: true}
	const f0 = asText(frame(loadingState, 86, 36, 0).grid)
	const f1 = asText(frame(loadingState, 86, 36, 0.7).grid)
	assert.match(f0, /Detecting local & Nemesis8 harnesses/)
	assert.match(f0, /━/)
	assert.match(f0, /─/)
	assert.notEqual(f0, f1, 'progress bar should animate across frames')

	const chatBusy = {...controller().state, live: true, inPane: true, mode: 'chat', busy: true, busyLabel: 'Loading gemma4:12b into Ollama…'}
	const c0 = asText(frame(chatBusy, 86, 36, 0).grid)
	const c1 = asText(frame(chatBusy, 86, 36, 0.7).grid)
	assert.match(c0, /Loading gemma4:12b into Ollama/)
	assert.match(c0, /━/)
	assert.notEqual(c0, c1, 'chat progress bar should animate across frames')
})
test('Form and menu inputs render inline and never hijack the bottom Hyperia chat box', () => {
	const webState = {...controller().state, live: true, inPane: true, mode: 'web', input: 'https://example.org', cursor: 19}
	const {grid} = frame(webState, 86, 30, 0)
	const topBody = asText(grid.slice(0, 22))
	const bottomShelf = asText(grid.slice(-6))
	assert.match(topBody, /URL:.*https:\/\/example\.org/, 'URL input should render inline inside the web panel')
	assert.doesNotMatch(bottomShelf, /example\.org/, 'bottom Hyperia chat bar must not echo menu/form input')
})
test('Shell menu supports inline edit/delete of existing profiles and full-height scrolling', async () => {
	const profiles = new Map([
		['PowerShell 7', {name: 'PowerShell 7', executable: 'pwsh.exe', args: '-NoLogo', env: {TERM_PROGRAM: 'Hyperia'}}],
		['SSH Prod', {name: 'SSH Prod', executable: 'pwsh.exe', args: 'ssh prod', env: {}}]
	])
	const a = controller({
		options: async () => [...profiles.keys(), '+ add a shell'],
		open: async (mode, value) => {
			if (mode === 'load_profile') {
				const req = JSON.parse(value)
				const p = profiles.get(req.name)
				if (!p) return 'Not found'
				a.openAddProfile(req.kind, 'pwsh.exe', {...p, originalName: p.name, canDelete: true})
				return null
			}
			if (mode === 'add_profile') {
				const payload = JSON.parse(value)
				if (payload.originalName && payload.originalName !== payload.name) profiles.delete(payload.originalName)
				profiles.set(payload.name, {name: payload.name, executable: payload.executable, args: payload.args, env: payload.env})
				return `Saved shell "${payload.name}".`
			}
			if (mode === 'delete_profile') {
				const req = JSON.parse(value)
				profiles.delete(req.name)
				return `Removed "${req.name}".`
			}
			return null
		}
	})
	await a.activate('shell')
	// Select SSH Prod and press Ctrl+E -> opens inline Edit Shell Profile form pre-filled
	a.key('', {name: 'down'})
	assert.equal(a.state.input, 'SSH Prod')
	await a.key('', {name: 'e', ctrl: true})
	assert.equal(a.state.mode, 'add_profile')
	assert.equal(a.state.addProfile.originalName, 'SSH Prod')
	assert.equal(a.state.addProfile.fields.args, 'ssh prod')
	assert.match(asText(frame(a.state, 86, 30).grid), /Edit Shell Profile/)

	// Edit name -> Ctrl+S updates in place
	a.key('', {name: 'u', ctrl: true})
	for (const ch of 'SSH Staging') a.key(ch, {name: ch.toLowerCase()})
	await a.key('', {name: 's', ctrl: true})
	assert.equal(a.state.mode, 'shell')
	assert.ok(profiles.has('SSH Staging'))
	assert.ok(!profiles.has('SSH Prod'))

	// Re-open SSH Staging and delete via 2-step Ctrl+D
	await a.activate('option:1')
	await a.key('', {name: 'e', ctrl: true})
	await a.key('', {name: 'd', ctrl: true})
	assert.equal(a.state.addProfile.confirmDelete, true)
	assert.ok(profiles.has('SSH Staging'))
	await a.key('', {name: 'd', ctrl: true})
	assert.equal(a.state.mode, 'shell')
	assert.ok(!profiles.has('SSH Staging'))

	// Full-height utilization (20 shells on a tall 44-row pane should all render, no 8-row cap)
	const many = Array.from({length: 20}, (_, idx) => `Shell ${idx + 1}`)
	const tallState = {...controller().state, mode: 'shell', inPane: true, choices: many, choiceIndex: 0, input: many[0]}
	const tallText = asText(frame(tallState, 86, 44).grid)
	assert.match(tallText, /Shell 1\b/)
	assert.match(tallText, /Shell 20\b/, 'tall pane should use full height without 8-row cap')

	// Compact pane scrolls with ↑ / ↓ indicators
	const shortTextTop = asText(frame(tallState, 86, 18).grid)
	assert.match(shortTextTop, /↓ \d+ more/)
	const midState = {...tallState, choiceIndex: 10, input: many[10]}
	const shortTextMid = asText(frame(midState, 86, 18).grid)
	assert.match(shortTextMid, /↑ \d+ more/)
	assert.match(shortTextMid, /↓ \d+ more/)
})
