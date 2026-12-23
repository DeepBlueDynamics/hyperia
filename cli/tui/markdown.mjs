// Zero-dependency TUI Markdown renderer for Hyperia Ghost chat.
// Produces styled cell-run rows: Array<Array<{text: string, fg?: string, bg?: string, bold?: boolean}>>
// Works identically in Node CLI and Electron xterm.js with zero external packages.

const isWordChar = ch => Boolean(ch && /[\p{L}\p{N}_]/u.test(ch))

function clipCells(str, maxW, cells) {
	const a = cells(str)
	if (a.length <= maxW) return str
	if (maxW <= 1) return a.slice(0, Math.max(0, maxW)).join('').replace(/\0/g, '')
	let last = maxW - 1
	if (a[last] === '\0') last--
	return a.slice(0, Math.max(0, last)).join('').replace(/\0/g, '') + '…'
}

function splitLongToken(token, maxW, cells) {
	const a = cells(token)
	if (a.length <= maxW) return [token]
	const out = []
	let i = 0
	const w = Math.max(1, maxW)
	while (i < a.length) {
		let end = Math.min(a.length, i + w)
		if (end < a.length && a[end] === '\0') end--
		if (end <= i) end = Math.min(a.length, i + 2)
		out.push(a.slice(i, end).join('').replace(/\0/g, ''))
		i = end
	}
	return out
}

/**
 * Parse inline Markdown (`code`, **bold**, *italic*, ~~strike~~, [label](url))
 * into flat styled runs. Streaming-safe (unclosed delimiters stay literal) and
 * preserves snake_case identifiers like `lux_int4` or `local_data.py`.
 */
export function parseInline(text, baseStyle, C) {
	const s = String(text ?? '')
	const runs = []
	const push = (str, style = baseStyle) => {
		if (!str) return
		const prev = runs[runs.length - 1]
		if (prev && prev.fg === style.fg && prev.bg === style.bg && Boolean(prev.bold) === Boolean(style.bold)) {
			prev.text += str
		} else {
			runs.push({text: str, fg: style.fg, bg: style.bg, bold: Boolean(style.bold)})
		}
	}

	let i = 0
	const n = s.length
	while (i < n) {
		const ch = s[i]

		// Backslash escape for punctuation
		if (ch === '\\' && i + 1 < n && /[*_`~[\]()\\#>-]/.test(s[i + 1])) {
			push(s[i + 1], baseStyle)
			i += 2
			continue
		}

		// Inline code: `...` or ``...``
		if (ch === '`') {
			let ticks = 1
			while (i + ticks < n && s[i + ticks] === '`') ticks++
			const fence = '`'.repeat(ticks)
			const close = s.indexOf(fence, i + ticks)
			if (close > i + ticks) {
				let inner = s.slice(i + ticks, close)
				if (ticks > 1 && inner.startsWith(' ') && inner.endsWith(' ') && inner.trim()) {
					inner = inner.slice(1, -1)
				}
				push(inner, {fg: C.gold, bg: C.field, bold: Boolean(baseStyle.bold)})
				i = close + ticks
				continue
			}
			push(fence, baseStyle)
			i += ticks
			continue
		}

		// Link: [label](url)
		if (ch === '[') {
			const closeBr = s.indexOf(']', i + 1)
			if (closeBr > i + 1 && s[closeBr + 1] === '(') {
				const closePar = s.indexOf(')', closeBr + 2)
				if (closePar > closeBr + 2) {
					const label = s.slice(i + 1, closeBr)
					const url = s.slice(closeBr + 2, closePar).trim()
					if (label && url && !/\s/.test(url)) {
						push(label, {fg: C.blue, bg: baseStyle.bg, bold: Boolean(baseStyle.bold)})
						if (/^https?:\/\//i.test(url) && !label.includes(url)) {
							const shortUrl = url.replace(/^https?:\/\//i, '').replace(/\/$/, '')
							if (!label.includes(shortUrl)) {
								push(` (${shortUrl})`, {fg: C.low, bg: baseStyle.bg, bold: false})
							}
						}
						i = closePar + 1
						continue
					}
				}
			}
		}

		// Bold: **...** or __...__ (underscore bold respects word boundaries)
		if ((ch === '*' && s[i + 1] === '*') || (ch === '_' && s[i + 1] === '_' && !isWordChar(s[i - 1]))) {
			const delim = ch + ch
			let close = s.indexOf(delim, i + 2)
			while (close > i + 2 && ch === '_' && isWordChar(s[close + 2])) {
				close = s.indexOf(delim, close + 2)
			}
			if (close > i + 2) {
				const inner = s.slice(i + 2, close)
				if (inner.trim()) {
					const nested = parseInline(inner, {fg: baseStyle.fg || C.ink, bg: baseStyle.bg, bold: true}, C)
					for (const r of nested) push(r.text, r)
					i = close + 2
					continue
				}
			}
		}

		// Strikethrough: ~~...~~
		if (ch === '~' && s[i + 1] === '~') {
			const close = s.indexOf('~~', i + 2)
			if (close > i + 2) {
				const inner = s.slice(i + 2, close)
				if (inner.trim()) {
					push(inner, {fg: C.low, bg: baseStyle.bg, bold: false})
					i = close + 2
					continue
				}
			}
		}

		// Italic: *...* or _..._ (never inside snake_case words, never `* ` bullet space)
		if (
			(ch === '*' && s[i + 1] !== '*' && s[i + 1] !== ' ' && s[i + 1] !== undefined)
			|| (ch === '_' && s[i + 1] !== '_' && s[i + 1] !== ' ' && !isWordChar(s[i - 1]))
		) {
			let close = s.indexOf(ch, i + 1)
			while (close > i + 1) {
				const prevC = s[close - 1]
				const nextC = s[close + 1]
				if (prevC !== ' ' && !(ch === '_' && isWordChar(nextC)) && !(ch === '*' && nextC === '*')) break
				close = s.indexOf(ch, close + 1)
			}
			if (close > i + 1) {
				const inner = s.slice(i + 1, close)
				if (inner.trim()) {
					const nested = parseInline(inner, {fg: C.purple, bg: baseStyle.bg, bold: Boolean(baseStyle.bold)}, C)
					for (const r of nested) push(r.text, r)
					i = close + 1
					continue
				}
			}
		}

		// Advance until next potential markdown trigger
		let j = i + 1
		while (j < n && !'\\`[*_~'.includes(s[j])) j++
		push(s.slice(i, j), baseStyle)
		i = j
	}
	return runs
}

function runsWidth(runs, cells) {
	let total = 0
	for (const r of runs) total += cells(r.text).length
	return total
}

function appendRun(line, run) {
	if (!run.text) return
	const prev = line[line.length - 1]
	if (prev && prev.fg === run.fg && prev.bg === run.bg && Boolean(prev.bold) === Boolean(run.bold)) {
		prev.text += run.text
	} else {
		line.push({text: run.text, fg: run.fg, bg: run.bg, bold: Boolean(run.bold)})
	}
}

/**
 * Word-wrap styled inline runs to `width` terminal cells with optional
 * hanging-indent prefixes (`firstPrefix` on row 0, `contPrefix` on wrapped rows).
 */
export function wrapRuns(runs, width, cells, firstPrefix = [], contPrefix = []) {
	const maxW = Math.max(4, width)
	const firstW = runsWidth(firstPrefix, cells)
	const contW = runsWidth(contPrefix, cells)
	const out = []
	let line = firstPrefix.map(r => ({...r}))
	let col = firstW

	const flush = () => {
		out.push(line)
		line = contPrefix.map(r => ({...r}))
		col = contW
	}

	// Tokenize runs into alternating whitespace and non-whitespace chunks while preserving style
	const tokens = []
	for (const r of runs) {
		const parts = r.text.split(/(\s+)/)
		for (const p of parts) {
			if (!p) continue
			tokens.push({text: p, ws: /^\s+$/.test(p), fg: r.fg, bg: r.bg, bold: r.bold})
		}
	}

	for (const tok of tokens) {
		const tokW = cells(tok.text).length
		if (tok.ws) {
			// Skip leading spaces right after a wrap
			const minCol = out.length === 0 ? firstW : contW
			if (col === minCol) continue
			if (col + tokW <= maxW) {
				appendRun(line, tok)
				col += tokW
			} else {
				flush()
			}
			continue
		}

		const availHere = maxW - col
		if (tokW <= availHere) {
			appendRun(line, tok)
			col += tokW
			continue
		}

		const minCol = out.length === 0 ? firstW : contW
		const lineAvail = Math.max(1, maxW - contW)
		if (col > minCol && tokW <= lineAvail) {
			flush()
			appendRun(line, tok)
			col += tokW
			continue
		}

		// Oversized single token (URL / path / hash): split cleanly at cell boundaries
		if (col > minCol) flush()
		const chunks = splitLongToken(tok.text, Math.max(1, maxW - col), cells)
		for (let ci = 0; ci < chunks.length; ci++) {
			if (ci > 0) flush()
			const piece = chunks[ci]
			appendRun(line, {text: piece, fg: tok.fg, bg: tok.bg, bold: tok.bold})
			col += cells(piece).length
		}
	}

	if (line.length || out.length === 0) out.push(line)
	return out
}

function isTableSeparator(line) {
	const t = line.trim()
	if (!t.includes('|') || !t.includes('-')) return false
	return /^\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)+\|?$/.test(t)
}

function splitTableRow(line) {
	let t = line.trim()
	if (t.startsWith('|')) t = t.slice(1)
	if (t.endsWith('|')) t = t.slice(0, -1)
	return t.split('|').map(c => c.trim())
}

function stripInlinePlain(text, C) {
	return parseInline(text, {fg: C.ink}, C).map(r => r.text).join('')
}

function renderTable(headerLine, bodyLines, width, C, cells) {
	const headers = splitTableRow(headerLine).map(c => stripInlinePlain(c, C))
	const rows = bodyLines.map(l => splitTableRow(l).map(c => stripInlinePlain(c, C)))
	const colCount = Math.max(headers.length, ...rows.map(r => r.length), 1)
	const padCols = arr => Array.from({length: colCount}, (_, idx) => arr[idx] ?? '')
	const normHeader = padCols(headers)
	const normRows = rows.map(padCols)

	// Natural column widths
	const colWidths = Array.from({length: colCount}, (_, ci) => {
		let best = Math.max(1, cells(normHeader[ci]).length)
		for (const r of normRows) best = Math.max(best, cells(r[ci]).length)
		return best
	})

	// Fit inside `width`: frame uses (3 * colCount + 1) chars: `│ ` + cell + ` ` ... + `│`
	const overhead = colCount * 3 + 1
	const budget = Math.max(colCount * 2, width - overhead)
	let total = colWidths.reduce((a, b) => a + b, 0)
	while (total > budget) {
		let widest = 0
		for (let i = 1; i < colWidths.length; i++) {
			if (colWidths[i] > colWidths[widest]) widest = i
		}
		if (colWidths[widest] <= 2) break
		colWidths[widest]--
		total--
	}

	const hRule = (l, m, r) => [{text: l + colWidths.map(w => '─'.repeat(w + 2)).join(m) + r, fg: C.line}]
	const renderRow = (vals, isHeader) => {
		const runs = [{text: '│', fg: C.line}]
		for (let ci = 0; ci < colCount; ci++) {
			const val = clipCells(vals[ci], colWidths[ci], cells)
			const pad = Math.max(0, colWidths[ci] - cells(val).length)
			runs.push({text: ' ', fg: C.ink})
			runs.push({text: val, fg: isHeader ? C.mint : C.ink, bold: isHeader})
			if (pad > 0) runs.push({text: ' '.repeat(pad), fg: C.ink})
			runs.push({text: ' │', fg: C.line})
		}
		return runs
	}

	const out = [
		hRule('┌', '┬', '┐'),
		renderRow(normHeader, true),
		hRule('├', '┼', '┤')
	]
	for (const r of normRows) out.push(renderRow(r, false))
	out.push(hRule('└', '┴', '┘'))
	return out
}

/**
 * Render a Markdown string into an array of styled TUI rows (`Array<Run>`).
 * Every row fits strictly within `width` cells.
 */
export function renderMarkdownLines(rawText, width, C, cells) {
	const w = Math.max(8, width)
	const src = String(rawText ?? '').replace(/\r\n/g, '\n')
	if (!src) return [[{text: '', fg: C.ink}]]

	const lines = src.split('\n')
	const out = []
	let i = 0

	while (i < lines.length) {
		const line = lines[i]
		const trimmed = line.trim()

		// Collapse redundant blank lines
		if (!trimmed) {
			if (out.length > 0 && out[out.length - 1].length > 0) out.push([])
			i++
			continue
		}

		// Fenced code block: ```lang ... ```
		const fenceMatch = /^(`{3,}|~{3,})\s*([^\s`~]*)/.exec(trimmed)
		if (fenceMatch) {
			const fenceChar = fenceMatch[1][0]
			const fenceLen = fenceMatch[1].length
			const lang = fenceMatch[2] || ''
			const innerW = Math.max(4, w - 3)
			const headerLbl = lang ? ` ${lang} ` : ''
			const topFill = Math.max(1, Math.min(innerW + 1, w - 2) - cells(headerLbl).length - 1)
			out.push([
				{text: '╭─', fg: C.line},
				...(headerLbl ? [{text: headerLbl, fg: C.blue, bold: true}] : []),
				{text: '─'.repeat(Math.max(1, topFill)), fg: C.line}
			])
			i++
			while (i < lines.length) {
				const cl = lines[i]
				const closeRe = new RegExp(`^\\s*${fenceChar === '`' ? '`' : '~'}{${fenceLen},}\\s*$`)
				if (closeRe.test(cl)) {
					i++
					break
				}
				const chunks = cl.length ? splitLongToken(cl, innerW, cells) : ['']
				for (const ch of chunks) {
					const pad = Math.max(0, innerW - cells(ch).length)
					out.push([
						{text: '│', fg: C.line},
						{text: ' ' + ch + ' '.repeat(pad), fg: C.mint, bg: C.field}
					])
				}
				i++
			}
			out.push([{text: '╰' + '─'.repeat(Math.max(2, Math.min(w - 1, innerW + 2))), fg: C.line}])
			continue
		}

		// Markdown pipe table (header row + separator row + 0..N body rows)
		if (line.includes('|') && i + 1 < lines.length && isTableSeparator(lines[i + 1])) {
			const headerLine = line
			i += 2
			const bodyLines = []
			while (i < lines.length && lines[i].trim() && lines[i].includes('|')) {
				bodyLines.push(lines[i])
				i++
			}
			out.push(...renderTable(headerLine, bodyLines, w, C, cells))
			continue
		}

		// Horizontal rule: ---, ***, ___
		if (/^([-*_])(?:\s*\1){2,}\s*$/.test(trimmed)) {
			out.push([{text: '─'.repeat(Math.max(4, Math.min(w, 48))), fg: C.line}])
			i++
			continue
		}

		// Headings: # .. ####
		const hMatch = /^(#{1,6})\s+(.*)$/.exec(trimmed)
		if (hMatch) {
			const lvl = hMatch[1].length
			const headingFg = lvl === 1 ? C.mint : lvl === 2 ? C.blue : lvl === 3 ? C.purple : C.gold
			const runs = parseInline(hMatch[2].trim(), {fg: headingFg, bold: true}, C)
			const prefix = lvl === 1 ? [{text: '▎ ', fg: C.mint, bold: true}] : []
			const cont = lvl === 1 ? [{text: '  ', fg: C.ink}] : []
			out.push(...wrapRuns(runs, w, cells, prefix, cont))
			i++
			continue
		}

		// Blockquote: > ...
		const qMatch = /^>\s?(.*)$/.exec(trimmed)
		if (qMatch) {
			const runs = parseInline(qMatch[1], {fg: C.dim}, C)
			const pfx = [{text: '▎ ', fg: C.purple}]
			out.push(...wrapRuns(runs, w, cells, pfx, pfx))
			i++
			continue
		}

		// Task list: - [x] / - [ ]
		const taskMatch = /^(\s*)[-*+]\s+\[([ xX])\]\s+(.*)$/.exec(line)
		if (taskMatch) {
			const indent = ' '.repeat(Math.min(6, Math.floor(taskMatch[1].length / 2) * 2))
			const checked = taskMatch[2].toLowerCase() === 'x'
			const marker = checked ? '✓ ' : '☐ '
			const runs = parseInline(taskMatch[3], {fg: checked ? C.dim : C.ink}, C)
			out.push(...wrapRuns(
				runs,
				w,
				cells,
				[{text: indent, fg: C.ink}, {text: marker, fg: checked ? C.green : C.dim, bold: checked}],
				[{text: indent + '  ', fg: C.ink}]
			))
			i++
			continue
		}

		// Unordered bullet list: - / * / +
		const ulMatch = /^(\s*)[-*+]\s+(.*)$/.exec(line)
		if (ulMatch) {
			const depth = Math.min(3, Math.floor(ulMatch[1].length / 2))
			const indent = '  '.repeat(depth)
			const bullet = depth === 0 ? '• ' : '◦ '
			const runs = parseInline(ulMatch[2], {fg: C.ink}, C)
			out.push(...wrapRuns(
				runs,
				w,
				cells,
				[{text: indent, fg: C.ink}, {text: bullet, fg: C.mint}],
				[{text: indent + '  ', fg: C.ink}]
			))
			i++
			continue
		}

		// Ordered numbered list: 1. / 2)
		const olMatch = /^(\s*)(\d+)[.)]\s+(.*)$/.exec(line)
		if (olMatch) {
			const depth = Math.min(3, Math.floor(olMatch[1].length / 2))
			const indent = '  '.repeat(depth)
			const numLbl = `${olMatch[2]}. `
			const runs = parseInline(olMatch[3], {fg: C.ink}, C)
			out.push(...wrapRuns(
				runs,
				w,
				cells,
				[{text: indent, fg: C.ink}, {text: numLbl, fg: C.gold, bold: true}],
				[{text: indent + ' '.repeat(numLbl.length), fg: C.ink}]
			))
			i++
			continue
		}

		// Standard paragraph line
		const runs = parseInline(line, {fg: C.ink}, C)
		out.push(...wrapRuns(runs, w, cells))
		i++
	}

	// Trim trailing empty spacer rows
	while (out.length > 1 && out[out.length - 1].length === 0) out.pop()
	return out.length ? out : [[{text: '', fg: C.ink}]]
}
