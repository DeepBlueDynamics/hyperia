// The frame is a grid of terminal cells. All ambient art fits the same grid.
// Tap F2 to leave the space completely blank. No terminal image protocol.
const C = {
	ink: 'e9edf4', dim: '9aa4b6', low: '727d90', line: '343941', field: '101318',
	mint: '6cf8d4', blue: '81baff', purple: 'be9bff', gold: 'ffc579', red: 'ff8c8c', green: '3fb950', dark: '071115'
}
const CFG_PROVS = [
	{id: 'anthropic', key: '1', label: 'Anthropic', needKey: true},
	{id: 'openai', key: '2', label: 'OpenAI', needKey: true},
	{id: 'grok', key: '3', label: 'Grok', needKey: true},
	{id: 'gemini', key: '4', label: 'Gemini', needKey: true},
	{id: 'ollama', key: '5', label: 'Ollama', needKey: false}
]
const {floor, round, min, max, sin, cos} = Math
const clampIdx = (i, n) => max(0, min(n - 1, i))
const icons = ['◎', '›_', '✳', '▤'], titles = ['New Webpane', 'New Shell', 'New Agent', 'Saved Tabs']
const actions = ['web', 'shell', 'agent', 'restore', 'chat', 'update']
const PROVIDER_LABELS = {
	anthropic: 'Anthropic',
	openai: 'OpenAI',
	gemini: 'Gemini',
	grok: 'Grok',
	ollama: 'Ollama'
}
export function providerLabel(provider) {
	const key = String(provider || '').trim().toLowerCase()
	if (!key) return 'Hyperia'
	return PROVIDER_LABELS[key] || key.charAt(0).toUpperCase() + key.slice(1)
}
const safe = str => String(str ?? '').replace(/[\x00-\x09\x0b-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069]/gu, '')
const cells = s => Array.from(safe(s).replace(/\p{Mark}/gu, '').replace(/[\p{Extended_Pictographic}\u1100-\u115f\u2e80-\ua4cf\uac00-\ud7af\uf900-\ufaff\uff01-\uff60]/gu, c => /[✳✦⚡]/.test(c) ? c : c + '\x00'))
function clip(str, n) {
	const a = cells(str)
	if (a.length > n) {
		let last = n - 1
		if (a[last] === '\0') last--
		return a.slice(0, max(0, last)).join('').replace(/\0/g, '') + '…'
	}
	return str
}
const tone = (a, k) => a.map(x => round(min(255, max(0, x * k))).toString(16).padStart(2, '0')).join('')
const palette = [[29, 188, 175], [86, 254, 218], [38, 178, 241], [88, 119, 252], [183, 127, 255], [235, 142, 239]]
const ramp = Array.from({length: 48}, (_, i) => {
	const p = (i / 47) * 4.999, a = floor(p)
	const rgb = palette[a].map((v, j) => v + (palette[a + 1][j] - v) * (p - a))
	return Array.from({length: 18}, (_, l) => tone(rgb, (l + 1) / 15))
})
const masks = [1, 2, 4, 64, 8, 16, 32, 128]
const pix = [
	'   11111   ',
	'  1222221  ',
	' 122222231 ',
	'12222222231',
	'12200220031',
	'12200220031',
	'12222222231',
	'12422222241',
	'12222223331',
	'12331333131',
	' 11   11  1'
]
// The water is sampled at 2×4 dots per cell. Color and density vary separately.
function water(grid, w, y0, y1, t, working, small) {
	const h = y1 - y0
	if (h < 4 || w < 23) return
	const waveHeight = min(14, h * .65), span = w * 2, depth = round(waveHeight * 2.45)
	const center = h * .67
	const dots = new Uint8Array(w * h), levels = new Uint8Array(w * h), hues = new Uint8Array(w * h)
	const k = t * .54 + (working ? .22 * sin(5 * t) : 0)
	for (let ix = 0; ix < span; ix++) {
		const u = ix / span
		for (let j = 0; j < depth; j++) {
			const z = j / depth, a = u * 7.7 + k * .51 + z * 3.5
			const rise = sin(a) * .12 + sin(u * 10.2 - k * .62 - z * 2.2) * .085 + cos(u * 4.3 - z * 5 + k * .92) * .064
			const curl = .05 * sin(u * 13 + k * 1.4 + z * 5.1)
			const yp = center + waveHeight * ((z - .5) * .48 + (rise + curl) * (.68 + .65 * Math.abs(u - .5)))
			const iy = floor(yp * 4)
			if (iy < 0 || iy >= h * 4) continue
			const i = (iy >> 2) * w + (ix >> 1)
			const bloom = .60 + .40 * cos(z * 6.1 - u * 4 + k * .6)
			const level = (1 - Math.abs(z * 2 - 1) ** 2) * (.53 + .41 * bloom) * (.86 + .14 * sin(a + z * 10))
			const skip = (ix + j * 3) % 4
			if (skip === 0 || (level < .28 && (ix + j) % 2)) continue
			dots[i] |= masks[(ix % 2) * 4 + (iy % 4)]
			const v = round(level * 14 + (.6 + sin(j + ix * .28)) * .9)
			if (v >= levels[i]) {
				levels[i] = v
				hues[i] = max(0, min(47, round(2 + u * 42 + 4 * sin(k * .45 + z * 4) + 1.8 * cos(a))))
			}
		}
	}
	for (let i = 0; i < dots.length; i++) {
		if (!dots[i]) continue
		const col = ramp[hues[i]][min(17, round(levels[i] * (small ? .56 : working ? 1.12 : 1)))]
		grid[y0 + floor(i / w)][i % w] = [String.fromCharCode(0x2800 + dots[i]), col]
	}
	// A fixed set of stars with asynchronous twinkles, never noisy random redraws.
	for (let n = 1; n < w * h / 32; n++) {
		const x = floor((sin(n * 483.72) * .5 + .5) * (w - 1)), y = floor((cos(n * 39.11) * .5 + .5) * (h - 1))
		if (grid[y0 + y][x]) continue
		const f = (1 + sin(n * 313 + t * .93)) * .5
		grid[y0 + y][x] = [n % 13 === 0 ? '✦' : n % 5 === 0 ? '⋆' : '·', ramp[floor(x * 47 / w)][round(f * 7) + 1]]
	}
	if (h < 11 || w < 34 || small) return
	const x0 = round((w - 11) / 2 + 1.65 * sin(.75 * t))
	const top = round(max(0, center * 2 - waveHeight * .35 - 11 + 1.25 * sin(t * 1.85)))
	const blink = t % 5.5 > 3.82 && t % 5.5 < 4.06, ping = (t * 1.6) % 6
	const inks = ['', '8cffe3', '5bead4', '2aafbf', 'ffc292']
	for (let x = 0; x < 11; x++) for (let r = floor(top / 2); r <= floor((top + 10) / 2); r++) {
		const sample = y => {
			const j = y - top
			let a = pix[j]?.[x]
			if (a === '4' && !working) a = '2'
			if (a === '0' && blink && j === 4) a = '2'
			if (j === 10 && round(ping) % 2 === 1) a = pix[j]?.[10 - x]
			if (!a || a === ' ') return null
			if (a === '0') return C.dark
			return inks[Number(a)]
		}
		const up = sample(2 * r), down = sample(2 * r + 1)
		if (!up && !down) continue
		grid[y0 + r][x0 + x] = up && down ? ['▀', up, down] : up ? ['▀', up] : ['▄', down]
	}
	for (const [x, r] of [[x0 - 4, floor(top / 2) + 2], [x0 + 13, floor(top / 2)], [x0 + 15, floor(top / 2) + 3]]) {
		if (x >= 0 && x < w && r < h) grid[y0 + r][x] = [sin(t * 1.3 + x) > .25 ? '✦' : '·', x < x0 ? C.mint : C.purple]
	}
}
const wrapped = new WeakMap()
function messageLines(message, width) {
	const hit = wrapped.get(message)
	if (hit && hit.text === message.text && hit.width === width) return hit.lines
	const lines = words(message.text, width)
	wrapped.set(message, {lines, width, text: message.text})
	return lines
}
function words(str, width) {
	const result = []
	for (let para of safe(str).split('\n')) {
		let line = '', used = 0
		for (const part of para.split(/(\s+)/u)) {
			const size = cells(part).length
			if (used && used + size > width) { result.push(line); line = ''; used = 0 }
			if (!used && !part.trim()) continue
			for (const ch of part) {
				const add = cells(ch).length
				if (used + add > width) { result.push(line); line = ''; used = 0 }
				line += ch; used += add
			}
		}
		result.push(line)
	}
	return result
}
export function frame(s, columns, rows, t = 0, layoutOnly = false) {
	const w = max(1, min(floor(columns), 500)), h = max(1, min(floor(rows), 180))
	const grid = Array.from({length: h}, () => new Array(w))
	const hits = []
	const put = (x, y, str, fg = C.ink, bg, em = false) => {
		if (y < 0 || y >= h) return
		const chars = cells(str)
		for (let i = 0; i < chars.length; i++) {
			const j = x + i
			if (j < 0 || j >= w) continue
			const ch = chars[i]
			grid[y][j] = [ch === '\x00' ? '' : ch, fg, bg, em]
		}
	}
	const link = (x, y, width, id) => hits.push({x, y, width, id})
	const right = (y, str, fg = C.dim) => put(w - inset - cells(str).length, y, str, fg)
	const rule = (y, c = C.line) => put(inset, y, '─'.repeat(max(0, w - inset * 2)), c)
	const inset = w < 43 ? 1 : 2
	const tip = (x, y, key, label, on = false) => {
		put(x, y, '[' + key + ']', on ? C.mint : C.blue)
		put(x + key.length + 3, y, label, on ? C.mint : C.dim)
	}
	if (w < 22 || h < 8) {
		put(0, 0, clip('Hyperia · resize pane', w), C.mint)
		put(0, 1, clip('22×8 minimum', w), C.dim)
		if (h > 2) put(0, 2, 'Ctrl+C exit', C.dim)
		return {grid, hits}
	}
	const picker = s.mode === 'pick', chat = s.mode === 'chat'
	const cfgMode = s.mode === 'config' || s.mode === 'provider' || s.mode === 'hertz' || s.mode === 'services'
	const edit = !chat && !picker && !cfgMode
	const selected = s.selected ?? 4
	const large = h >= 27 && w >= 41
	const shelf = h >= 16 ? 6 : h >= 11 ? 4 : 3
	const base = h - shelf
	const help = h - 1, inputY = h - (shelf === 6 ? 3 : 2)
	const bodyWidth = min(w - inset * 2, 61)
	const start = floor((w - bodyWidth) / 2)
	let y = large ? 2 : 0
	const working = s.busy && !s.waiting
	if (picker) {
		const hasSpace = w >= 46
		const labelWidth = hasSpace ? 14 : 0
		const fieldStart = start + labelWidth
		const names = ['URL or history', s.shell || (s.live ? 'Choose shell…' : 'PowerShell 7'), s.agent || (s.live ? 'Choose agent…' : 'Claude Code'), s.restore || (s.live ? 'Restore in new windows' : 'chonk.cpp')]
		if (w > 57) names[0] = 'Browse history or type a URL'
		if (s.live && !s.restoreTitle) names[0] = 'Enter URL or browse recent'
		for (let j = 0; j < 4; j++) {
			const active = selected === j, key = 'WSAR'[j]
			const title = j === 3 && s.live && !s.restoreTitle ? 'Workspaces' : (j === 3 && s.restoreTitle ? s.restoreTitle : titles[j])
			const fg = [C.blue, C.mint, C.gold, C.purple][j]
			const x = fieldStart, end = start + bodyWidth, bg = active ? '12332f' : C.field
			if (hasSpace) put(start, y, title, active ? C.mint : C.dim)
			put(x, y, ' '.repeat(end - x), C.ink, bg)
			put(x + 1, y, icons[j], fg, bg, true)
			const value = hasSpace ? names[j] : (w >= 34 && j === 1 ? 'Shell · ' + names[j] : w >= 34 && j === 2 ? 'Agent · ' + names[j] : title)
			put(x + 4, y, clip(value, end - x - 9), j === 0 && !active ? C.dim : C.ink, bg)
			put(end - 4, y, '[' + key + ']', active ? C.mint : C.blue, bg)
			if (active) put(x, y, '▎', C.mint, bg)
			link(start, y, bodyWidth, actions[j])
			y += large ? 2 : 1
		}
		if (large) y++
		const links = bodyWidth >= 51 ? [['D', 'Dashboard', 'dashboard'], ['C', 'Configure', 'configure'], ['U', 'Check for updates', 'update']] :
			bodyWidth >= 35 ? [['D', 'Home', 'dashboard'], ['C', 'Config', 'configure'], ['U', 'Updates', 'update']] :
				[['U', 'Check updates', 'update']]
		let len = links.reduce((a, l) => a + l[1].length + 4, 0)
		let gap = max(1, min(4, floor((bodyWidth - len) / 2)))
		let x = floor((w - len - (links.length - 1) * gap) / 2)
		for (const [key, l, id] of links) {
			tip(x, y, key, l, selected === 5 && id === 'update')
			link(x, y, l.length + 4, id)
			x += l.length + 4 + gap
		}
		y += large ? 2 : 1
	} else if (edit) {
		const i = actions.indexOf(s.mode)
		const title = ['Open webpane', 'Shell profile', 'Agent profile', s.live ? 'Restore in new windows' : 'Restore a saved tab'][i]
		put(inset, y++, clip(title, w - inset * 2), C.mint, undefined, true)
		const options = s.choices || []
		const count = max(0, min(options.length, base - y - (s.notice ? 3 : 1), 8))
		const offset = max(0, min(options.length - count, (s.choiceIndex ?? 0) - count + 1))
		for (let n = offset; n < offset + count; n++) {
			const curr = s.choiceIndex === n
			link(inset, y, w - inset * 2, 'option:' + n)
			put(inset, y++, clip((curr ? '› ' : '  ') + options[n], w - inset * 2), curr ? C.mint : C.dim)
		}
		if (y < base - 1) put(inset, y++, clip(s.mode === 'restore' ? 'Enter a name to restore' : s.live ? 'Open beside the focused pane' : 'Preview beside the focused pane', w - inset * 2), C.low)
	} else if (cfgMode) {
		const c = s.config || {}
		const backLabel = s.mode === 'config' ? '‹ Esc  Picker' : (c.returnMode === 'config' ? '‹ Esc  Config' : '‹ Esc  Back')
		const rightTitle = s.mode === 'config' ? 'Hyperia  /  Config'
			: s.mode === 'provider' ? 'Hyperia  /  Provider'
				: s.mode === 'hertz' ? 'Hyperia  /  Hertz Pi'
					: 'Hyperia  /  Services'
		put(inset, 0, backLabel, C.dim)
		link(inset, 0, backLabel.length, 'back')
		if (w >= 44) right(0, rightTitle, C.dim)
		y = 2
		const availW = w - inset * 2
		if (s.mode === 'config') {
			const items = c.items || []
			const provSummary = (c.savedProvider || s.provider) ? providerLabel(c.savedProvider || s.provider) + ' / ' + (c.savedModel || s.model || '') : 'Unconfigured'
			const hzSummary = c.hertz ? ((c.hertz.has_token ? 'token set' : 'no token') + ' · ' + (c.hertz.bind_active || '127.0.0.1')) : 'Pi radio pairing'
			const svcSummary = c.services ? (c.services.ollama?.running ? 'Ollama ●' : 'Ollama ○') + (c.services.nemesis8?.running ? ' · n8 ●' : '') : 'Local daemons'
			const details = {provider: provSummary, hertz: hzSummary, services: svcSummary, webconfig: '/agent/config'}
			const boxW = min(availW, 61)
			const sx = floor((w - boxW) / 2)
			for (let i = 0; i < items.length && y < base - 1; i++) {
				const it = items[i], active = (c.selected ?? 0) === i
				const bg = active ? '12332f' : C.field
				put(sx, y, ' '.repeat(boxW), C.ink, bg)
				if (active) put(sx, y, '▎', C.mint, bg)
				put(sx + 2, y, '[' + it.key + ']', active ? C.mint : C.blue, bg)
				put(sx + 6, y, clip(it.label, max(8, boxW - 22)), active ? C.mint : C.ink, bg, active)
				const detail = details[it.id] || ''
				if (boxW >= 42 && detail) {
					const d = clip(detail, max(8, floor(boxW / 2) - 4))
					put(sx + boxW - cells(d).length - 1, y, d, C.dim, bg)
				}
				link(sx, y, boxW, 'cfg:' + it.id)
				y += large ? 2 : 1
			}
		} else if (s.mode === 'provider') {
			// Provider tabs strip
			let px = inset
			for (const p of CFG_PROVS) {
				const active = c.provider === p.id
				const st = c.keyStatus?.[p.id]
				const dotColor = st === 'ok' ? C.green : (st === 'payment' || st === 'error') ? C.gold : (p.needKey ? (c.keys?.[p.id] ? C.green : C.red) : (st === 'none' ? C.red : C.dim))
				const text = '[' + p.key + '] ' + p.label + ' '
				const width = text.length + 2
				if (px + width > w - inset && px > inset) { px = inset; y++ }
				if (y >= base - 2) break
				const bg = active ? '12332f' : undefined
				put(px, y, text, active ? C.mint : C.dim, bg, active)
				put(px + text.length, y, '●', dotColor, bg)
				link(px, y, width, 'prov:' + p.id)
				px += width + 1
			}
			y += 2
			// Action bar for active provider
			const def = CFG_PROVS.find(p => p.id === c.provider) || CFG_PROVS[4]
			if (y < base - 1) {
				let ax = inset
				if (def.needKey) {
					const has = !!(c.keys?.[def.id] || c.keyStatus?.[def.id] === 'ok')
					const lbl = has ? '[Ctrl+K] Update API key (set)' : '[Ctrl+K] Set API key'
					put(ax, y, lbl, has ? C.mint : C.gold)
					link(ax, y, lbl.length, 'apikey')
					ax += lbl.length + 3
				} else {
					const lbl = '[Ctrl+P] Port: ' + (c.ollamaPort || 11434)
					put(ax, y, lbl, C.blue)
					link(ax, y, lbl.length, 'port')
					ax += lbl.length + 3
				}
				const saveLbl = '[Enter] Save'
				if (ax + saveLbl.length <= w - inset) {
					put(ax, y, saveLbl, C.mint)
					link(ax, y, saveLbl.length, 'save_provider')
				}
				y += 2
			}
			// Scrollable model list
			const list = c.models || []
			const room = max(0, base - y - (s.notice ? 3 : 1))
			if (c.loading && !list.length && y < base - 1) {
				put(inset, y++, 'Loading models…', C.dim)
			} else if (!list.length && y < base - 1) {
				put(inset, y++, clip('No matching models — type any model ID below and press Enter to save.', availW), C.dim)
			} else if (room > 0) {
				const count = min(list.length, room, 10)
				const selIdx = clampIdx(c.modelIndex ?? 0, list.length)
				const offset = max(0, min(list.length - count, selIdx - floor(count / 2)))
				for (let i = offset; i < offset + count; i++) {
					const item = list[i], curr = i === selIdx
					const installed = /\(installed\)$/.test(item.label)
					const prefix = curr ? '› ' : '  '
					const line = clip(prefix + item.label, availW)
					put(inset, y, line, curr ? C.mint : (installed ? C.ink : C.dim), curr ? '12332f' : undefined, curr)
					link(inset, y, availW, 'model:' + i)
					y++
				}
			}
		} else if (s.mode === 'hertz') {
			const hData = c.hertz
			if (c.loading && !hData) {
				put(inset, y++, 'Loading Hertz / Radio Pi setup…', C.dim)
			} else {
				const rowsData = [
					['Radio token', hData?.has_token ? ('set (' + (hData.token_scope || 'radio') + ' scope)') : 'not minted', hData?.has_token ? C.green : C.gold],
					['Active bind', (hData?.bind_active || '127.0.0.1') + ':' + (hData?.port || 9800), hData?.needs_restart ? C.gold : C.mint],
					['Configured', (hData?.bind_configured || hData?.bind_active || '127.0.0.1') + (hData?.needs_restart ? ' (restart required)' : ''), hData?.needs_restart ? C.gold : C.dim],
					['LAN IP', hData?.lan_ip || 'auto', C.dim],
					['Hertz URL', hData?.hertz_url || '(not set)', C.dim]
				]
				for (const [k, v, col] of rowsData) {
					if (y >= base - 2) break
					put(inset, y, k.padEnd(13), C.dim)
					put(inset + 13, y, clip(v, max(4, availW - 13)), col)
					y++
				}
				y++
				if (y < base - 1) {
					const acts = [['M', 'Mint token', 'hertz_mint'], ['R', 'Rotate', 'hertz_rotate'], ['B', 'Toggle bind', 'hertz_bind'], ['U', 'Hertz URL', 'hertz_url']]
					let ax = inset
					for (const [k, lbl, id] of acts) {
						const len = k.length + lbl.length + 3
						if (ax + len > w - inset) break
						tip(ax, y, k, lbl, false)
						link(ax, y, len, id)
						ax += len + 2
					}
					y += 2
				}
				if (c.hertzSnippet && y < base - 1) {
					put(inset, y++, 'Pi .env snippet (drag to select & copy):', C.mint)
					for (const line of String(c.hertzSnippet).split(/\r?\n/)) {
						if (y >= base - 1) break
						if (line.trim()) put(inset, y++, clip(line, availW), C.ink)
					}
				}
				if (c.hertzSsh && y < base - 1) {
					put(inset, y++, 'SSH tunnel:', C.dim)
					if (y < base - 1) put(inset, y++, clip(c.hertzSsh, availW), C.blue)
				}
			}
		} else if (s.mode === 'services') {
			const sv = c.services || {}
			const list = [
				['Ollama', sv.ollama?.running, sv.ollama?.container || 'daemon', 'ollama serve'],
				['Nemesis8', sv.nemesis8?.running, (sv.nemesis8?.containers?.length || 0) + ' container(s)', 'deepbluedynamics.com/nemesis8'],
				['Transcription', sv.transcription?.running, sv.transcription?.container || '', 'port 8765']
			]
			for (const [name, up, detail, hintTxt] of list) {
				if (y >= base - 2) break
				put(inset, y, up ? '●' : '○', up ? C.green : C.low)
				put(inset + 2, y, name.padEnd(15), C.ink, undefined, true)
				put(inset + 17, y, clip(up ? ('running' + (detail ? ' · ' + detail : '')) : ('not detected · ' + hintTxt), max(6, availW - 17)), up ? C.mint : C.dim)
				y += 2
			}
			if (y < base - 1) {
				tip(inset, y, 'R', 'Refresh', false)
				link(inset, y, 11, 'services_refresh')
				y++
			}
		}
	} else {
		if (h >= 14) {
			put(inset, 0, '‹ Esc  Picker', C.dim)
			link(inset, 0, 13, 'pick')
			if (w >= 47) right(0, 'Hyperia  /  Ghost', C.dim)
			y = 1
		} else y = 0
	}
	const notice = s.notice && !(s.notice === 'Esc stop' && working) ? words(s.notice, w - inset * 2).slice(0, min(2, max(0, base - y))) : []
	let bottom = base - notice.length
	if (notice.length) notice.forEach((line, i) => put(inset, bottom + i, line, C.gold))
	const transcript = []
	if (chat) {
		const history = s.history || []
		for (const message of history) {
			const {kind} = message
			const [tag, fg, content] = ({
				user: ['❯', C.mint, C.ink], tool: ['↳', C.blue, C.dim], assistant: ['◆', C.mint, C.ink],
				error: ['!', C.red, C.red], info: ['·', C.purple, C.dim]
			})[kind] || ['·', C.low, C.dim]
			if (transcript.length && kind !== 'tool') transcript.push(null)
			for (const [i, line] of messageLines(message, w - inset * 2 - 3).entries()) transcript.push({tag: i ? '' : tag, fg, line, content})
		}
		if (working) transcript.push({tag: Array.from('⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏')[s.motion === false ? 0 : floor(t * 10) % 10], fg: C.mint, line: 'Working…', content: C.mint})
		if (transcript.length) transcript.push(null)
		const room = max(0, bottom - y)
		const scroll = max(0, min(s.scroll || 0, transcript.length - room)), end = transcript.length - scroll
		if (!layoutOnly && s.scroll !== scroll) s.scroll = scroll
		const lines = transcript.slice(max(0, end - room), end)
		bottom -= lines.length
		lines.forEach((row, i) => {
			if (!row) return
			put(inset, bottom + i, row.tag, row.fg)
			put(inset + 3, bottom + i, row.line, row.content)
		})
		if (scroll && h >= 14) right(0, '↑ ' + scroll + ' lines', C.gold)
	}
	if (!layoutOnly && s.motion !== false) water(grid, w, y, bottom, t, working, transcript.length > 0 && bottom - y < 14)
	if (shelf >= 4) {
		const header = shelf === 6 ? base + 1 : base
		const name = working && w >= 44 ? 'Hyperia · working' : 'Hyperia'
		put(inset, header, '◆ ' + name, C.mint, undefined, true)
		const provName = providerLabel(s.provider || 'ollama')
		const model = (!s.live ? 'Demo  ·  ' : '') + (['Checking…', 'Offline', 'Unconfigured'].includes(s.model) ? s.model : provName + (s.model ? ' / ' + s.model : ''))
		const clippedModel = clip(model, w - inset * 2 - name.length - 4)
		const modelLen = cells(clippedModel).length
		right(header, clippedModel, s.live ? C.mint : C.dim)
		if (s.live && modelLen > 0) link(w - inset - modelLen, header, modelLen, 'provider')
		if (shelf === 6) {
			rule(header + 1, chat || cfgMode ? '3e827a' : C.line)
			rule(inputY + 1)
		}
	}
	const cfgPromptKind = s.config?.promptKind || ''
	const hint = picker ? 'Ask Hyperia about this tab…'
		: chat ? 'Ask Hyperia… (/provider, /config, /help)'
			: s.mode === 'config' ? 'Pick 1–4 or click a section'
				: s.mode === 'provider' ? (cfgPromptKind === 'apikey' ? 'Paste API key (masked)…' : cfgPromptKind === 'port' ? '11434' : 'Filter models or type any model ID…')
					: s.mode === 'hertz' ? (cfgPromptKind === 'hertz_url' ? 'http://192.168.1.50:8770' : 'M mint · R rotate · B toggle bind · U set URL')
						: s.mode === 'services' ? 'R refresh · Esc back'
							: s.mode === 'web' ? 'https://' : s.mode === 'restore' ? 'Workspace name' : 'Profile name'
	const prompt = picker ? '[Tab]' : (edit || (s.mode === 'provider' && !working) || cfgPromptKind) ? '[Enter]' : ''
	const avail = w - 2 * inset - 2 - prompt.length - (prompt ? 1 : 0)
	put(inset, inputY, '❯', C.mint, undefined, true)
	if (picker) link(inset, inputY, w - inset * 2, 'chat')
	if (prompt) right(inputY, prompt, selected === 4 ? C.mint : C.blue)
	if (edit) link(w - inset - 7, inputY, 7, 'submit')
	if (s.mode === 'provider') link(w - inset - 7, inputY, 7, 'save_provider')
	const canType = chat || edit || s.mode === 'provider' || !!cfgPromptKind
	const focus = ((!picker && canType) || selected === 4) && !working
	const rawInput = (picker || !canType) ? '' : safe(s.input || '')
	const input = cfgPromptKind === 'apikey' ? '•'.repeat(cells(rawInput).length) : rawInput
	const idx = cells(input.slice(0, s.cursor ?? input.length)).length
	const offset = max(0, idx - avail + 1)
	const content = cells(input).slice(offset, offset + avail).join('').replace(/\0/g, '')
	if (!input) put(inset + 4, inputY, clip(hint, max(0, avail - 2)), C.dim)
	else put(inset + 2, inputY, content)
	if (focus) {
		const ch = cells(input)[idx] || ' '
		put(inset + 2 + idx - offset, inputY, ch, C.dark, C.mint)
	}
	const foot = w < 37
		? (picker ? '↑↓ pick   Tab ask' : cfgMode ? 'Enter save  Esc back' : edit ? 'Enter open  Esc back' : working ? 'Esc stop' : 'Enter send  Esc back')
		: picker ? '↑↓ select   Enter open   Tab ask'
			: s.mode === 'config' ? '↑↓ select   1-4 jump   Esc picker'
				: s.mode === 'provider' ? 'Tab provider   ↑↓ model   Ctrl+K key   Enter save   Esc back'
					: s.mode === 'hertz' ? 'M mint   R rotate   B bind   U url   Esc back'
						: s.mode === 'services' ? 'R refresh   Esc back'
							: edit ? '↑↓ choose   Enter open   Esc back'
								: working ? 'Esc interrupt'
									: 'Enter send   /provider   /config   Esc picker'
	const side = s.motion === false ? 'F2 effects off' : 'F2 effects on'
	if (w >= foot.length + side.length + 2 * inset + 2) {
		right(help, side, C.low)
		link(w - inset - side.length, help, side.length, 'motion')
	}
	put(inset, help, clip(foot, w - inset * 2), C.dim)
	return {grid, hits}
}
export function hitTest(state, w, h, x, y) {
	return frame(state, w, h, 0, true).hits.find(b => b.y === y && x >= b.x && x < b.x + b.width)?.id || null
}
const colors = new Map()
function rgb(c) {
	if (colors.has(c)) return colors.get(c)
	const v = parseInt(c, 16)
	const result = [v >> 16, (v >> 8) & 255, v & 255].join(';')
	if (colors.size < 5000) colors.set(c, result)
	return result
}
export function createRenderer() {
	let previous = []
	return {
		reset() { previous = [] },
		render(s, cols, rows, t = 0) {
			const {grid} = frame(s, cols, rows, t)
			const full = previous.length !== grid.length || previous[0]?.length !== grid[0]?.length
			let out = full ? '\x1b[0m\x1b[2J' : ''
			for (let j = 0; j < grid.length; j++) {
				const row = grid[j], old = previous[j]
				let fg, bg, em, x = 0
				for (let i = 0; i < row.length; i++) {
					const cur = row[i], prev = old?.[i]
					if (!cur && (full || !prev)) continue
					if (cur && prev && !full && cur[0] === prev[0] && cur[1] === prev[1] && cur[2] === prev[2] && cur[3] === prev[3]) continue
					const [char, c, b, bold] = cur || [' ']
					if (!char) continue
					if (!x || x !== i + 1) out += '\x1b[' + (j + 1) + ';' + (i + 1) + 'H'
					if (!x || fg !== c || bg !== b || em !== bold) {
						out += '\x1b[' + (bold ? '1' : '22') + ';' + (c ? '38;2;' + rgb(c) : '39') + ';' + (b ? '48;2;' + rgb(b) : '49') + 'm'
						fg = c; bg = b; em = bold
					}
					out += char
					x = i + 2
				}
			}
			previous = grid
			return out ? out + '\x1b[0m' : ''
		}
	}
}
const defaultRenderer = createRenderer()
export function resetFrame() { defaultRenderer.reset() }
export function render(s, cols, rows, t = 0) { return defaultRenderer.render(s, cols, rows, t) }
