import test from 'node:test'
import assert from 'node:assert/strict'
import {controller} from './ghost.mjs'
import {frame, render, hitTest, resetFrame, providerLabel} from './screen.mjs'

function asText(grid) {
	return grid.map(row => Array.from(row, cell => cell?.[0] ?? ' ').join('')).join('\n')
}

test('Picker, fields and prompt stay within the actual cell grid', () => {
	for (const [cols, rows] of [[21, 6], [22, 8], [24, 10], [37, 12], [45, 17], [48, 66], [54, 24], [86, 44], [120, 90], [176, 15]]) {
		for (const mode of ['pick', 'shell', 'chat', 'restore', 'web', 'agent']) {
			const state = {...controller().state, mode, notice: 'Shared Ghost · tools can act without confirmation', choices: ['One', 'Two']}
			for (const t of [0, 1.2, 6.7]) {
				const {grid, hits} = frame(state, cols, rows, t)
				assert.equal(grid.length, rows)
				assert.ok(grid.every(row => row.length === cols))
				for (const target of hits) {
					assert.ok(target.x >= 0 && target.x + target.width <= cols && target.y >= 0 && target.y < rows, JSON.stringify([cols, rows, target]))
				}
				if (mode === 'pick' && cols >= 22) for (const k of 'WSARU') assert.ok(asText(grid).includes('[' + k + ']'))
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
test('Grouped agent options render metal vs container sections and hit exact option indices', async () => {
	const a = controller({
		options: async () => [
			{value: 'Claude Code', label: 'Claude Code', group: 'Local (metal)', badge: '[metal]'},
			{value: 'Antigravity', label: 'Antigravity', group: 'Local (metal)', badge: '[metal]'},
			{value: 'n8: opencode2', label: 'n8: opencode2', group: 'Nemesis8 (container)', badge: '[container]'},
			{value: 'Hyperia', label: 'Hyperia', group: 'Built-in', badge: '[built-in]'}
		]
	})
	await a.activate('agent')
	const {grid, hits} = frame(a.state, 86, 36)
	const text = asText(grid)
	assert.match(text, /LOCAL \(METAL\)/)
	assert.match(text, /NEMESIS8 \(CONTAINER\)/)
	assert.match(text, /\[metal\]/)
	assert.match(text, /\[container\]/)
	const opt2 = hits.find(h => h.id === 'option:2')
	assert.ok(opt2, 'expected hitbox for n8: opencode2')
	// Row above option:2 is the NEMESIS8 (CONTAINER) header — must not be clickable
	assert.equal(hitTest(a.state, 86, 36, opt2.x + 2, opt2.y - 1), null)
	await a.activate(hitTest(a.state, 86, 36, opt2.x + 2, opt2.y))
	assert.equal(a.state.input, 'n8: opencode2')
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
