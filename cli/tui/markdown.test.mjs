import test from 'node:test'
import assert from 'node:assert/strict'
import {parseInline, renderMarkdownLines} from './markdown.mjs'
import {frame} from './screen.mjs'

const C = {
	ink: 'e9edf4', dim: '9aa4b6', low: '727d90', line: '343941', field: '101318',
	mint: '6cf8d4', blue: '81baff', purple: 'be9bff', gold: 'ffc579', red: 'ff8c8c', green: '3fb950', dark: '071115'
}
const cells = s => Array.from(String(s ?? ''))

test('parseInline renders bold, italic, code, links, strikethrough, and preserves snake_case identifiers', () => {
	const runs = parseInline('**Agent mesh**: run `n8 ps` on lux_int4 & local_data.py — *fast* [docs](https://deepbluedynamics.com)', {fg: C.ink}, C)
	const full = runs.map(r => r.text).join('')
	assert.ok(!full.includes('**'), 'raw bold markers must be stripped')
	assert.ok(!full.includes('`'), 'raw backticks must be stripped')
	assert.ok(full.includes('lux_int4'), 'snake_case underscores must be preserved verbatim')
	assert.ok(full.includes('local_data.py'), 'snake_case filenames must be preserved verbatim')
	assert.ok(runs.some(r => r.text === 'Agent mesh' && r.bold === true), 'bold text gets bold flag')
	assert.ok(runs.some(r => r.text === 'n8 ps' && r.fg === C.gold && r.bg === C.field), 'inline code gets gold+field chip')
	assert.ok(runs.some(r => r.text === 'fast' && r.fg === C.purple), 'italic gets purple accent')
	assert.ok(runs.some(r => r.text === 'docs' && r.fg === C.blue), 'link label gets blue accent')
})

test('renderMarkdownLines renders headings, bullet/numbered hanging indents, fenced code blocks, and tables within width', () => {
	const md = [
		'# Live Status',
		'',
		'- **nemesis8/rune** — owns `KICKOFF.md` and waits for your signal across a very long wrapped description line.',
		'1. First step with `code`',
		'2. Second step',
		'',
		'> Important note about `runs/3060`',
		'',
		'```bash',
		'n8 --danger --provider codex interactive',
		'```',
		'',
		'| Agent | Lane |',
		'| --- | --- |',
		'| rune | audit |',
		'| spry-mole | replay |'
	].join('\n')

	const rows = renderMarkdownLines(md, 48, C, cells)
	const plainLines = rows.map(r => r.map(x => x.text).join(''))

	// Width safety: every rendered line fits strictly within 48 cells
	for (const l of plainLines) {
		assert.ok(l.length <= 48, `line exceeded width 48 (${l.length}): ${l}`)
	}

	assert.ok(plainLines.some(l => l.includes('▎ Live Status')), 'H1 renders with accent bar and no #')
	assert.ok(!plainLines.some(l => l.includes('**')), 'no raw ** markers leak')
	assert.ok(plainLines.some(l => l.startsWith('• nemesis8/rune')), 'bullet list uses •')
	const bulletIdx = plainLines.findIndex(l => l.startsWith('• nemesis8/rune'))
	assert.ok(plainLines[bulletIdx + 1]?.startsWith('  '), 'wrapped bullet line uses hanging indent')
	assert.ok(plainLines.some(l => l.startsWith('1. First step')), 'ordered list preserves numbering')
	assert.ok(plainLines.some(l => l.startsWith('▎ Important note')), 'blockquote renders ▎ prefix')
	assert.ok(plainLines.some(l => l.includes('╭─ bash')), 'fenced code block renders language header')
	assert.ok(plainLines.some(l => l.includes('n8 --danger')), 'code line content preserved')
	assert.ok(plainLines.some(l => l.startsWith('┌') && l.includes('┬')), 'table renders Unicode top border')
	assert.ok(plainLines.some(l => l.includes('spry-mole') && l.includes('replay')), 'table renders body cells')
})

test('screen.mjs renders assistant markdown with bold/code styling and zero raw asterisks', () => {
	const state = {
		mode: 'chat',
		live: true,
		motion: false,
		provider: 'ollama',
		model: 'glm-5.3-flash:cloud',
		history: [
			{kind: 'user', text: 'status?'},
			{kind: 'assistant', text: '**Ready**: run `n8 ps` in `trawl`\n- **rune**: waiting'}
		]
	}
	const {grid} = frame(state, 90, 24, 0)
	const rowStr = r => Array.from(r, c => (c && c[0] ? c[0] : ' ')).join('')
	const text = grid.map(rowStr).join('\n')
	assert.ok(text.includes('Ready: run n8 ps in trawl'), 'assistant markdown rendered cleanly without ** or `')
	assert.ok(text.includes('• rune: waiting'), 'assistant bullet rendered with •')
	assert.ok(!text.includes('**Ready**'), 'raw ** markers do not appear in screen grid')
	// Verify bold cell flag is actually set on 'R' of 'Ready'
	const readyRow = grid.find(r => rowStr(r).includes('Ready:'))
	assert.ok(readyRow)
	const rIdx = rowStr(readyRow).indexOf('Ready:')
	assert.equal(readyRow[rIdx]?.[3], true, 'bold markdown cell must set bold=true in grid')
})
