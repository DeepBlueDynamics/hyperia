// The frame is a grid of terminal cells. All ambient art fits the same grid.
// Tap F2 to leave the space completely blank. No terminal image protocol.
import {renderMarkdownLines} from './markdown.mjs'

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
const icons = ['◎', '›_', '✳', '◈', '▤'], titles = ['New Webpane', 'New Shell', 'Harness', 'Sessions', 'Saved Tabs']
const actions = ['web', 'shell', 'agent', 'sessions', 'restore', 'chat', 'update']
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
	if (key.startsWith('n8:')) {
		const inner = key.slice(3)
		return (inner ? inner.charAt(0).toUpperCase() + inner.slice(1) : 'Nemesis8') + ' (n8)'
	}
	return PROVIDER_LABELS[key] || key.charAt(0).toUpperCase() + key.slice(1)
}
export function buildServiceAccordionRows(c = {}) {
	const sv = c.services || {}
	const grub = sv.grubcrawler || sv.grub || {}
	const n8 = sv.nemesis8 || {}
	const ol = sv.ollama || {}
	const oy = sv.ollaya || {}
	const fc = sv.ferricula || {}
	const expanded = c.serviceExpanded || ''
	const defs = [
		{
			id: 'nemesis8',
			name: 'Nemesis8',
			up: n8.running === true,
			expandable: false,
			status: n8.running
				? [n8.binary ? 'n8 CLI' : '', n8.mcp ? 'gateway :9801' : '', n8.v1_contract ? 'v1' : '', (n8.containers?.length || 0) + ' container(s)'].filter(Boolean).join(' · ') || 'ready'
				: 'not running · n8 serve --background',
			fields: []
		},
		{
			id: 'ollama',
			name: 'Ollama',
			up: ol.running === true,
			expandable: true,
			status: ol.running
				? `running · port ${ol.port || c.ollamaPort || 11434}`
				: `offline · port ${ol.port || c.ollamaPort || 11434}`,
			fields: [
				{kind: 'svc_field', service: 'ollama', field: 'port', editId: 'ollama', label: 'Port', value: String(ol.port || c.ollamaPort || 11434), masked: false}
			]
		},
		{
			id: 'ollaya',
			name: 'Ollaya',
			up: oy.running === true,
			expandable: true,
			status: oy.running
				? `running · ${oy.mode || 'offline_router'} · ${oy.url || 'http://127.0.0.1:11435'}`
				: (oy.url ? `offline · ${oy.mode || 'offline_router'} · ${oy.url}` : `not configured · ${oy.mode || 'offline_router'}`),
			fields: [
				{kind: 'svc_field', service: 'ollaya', field: 'url', editId: 'ollaya', label: 'URL', value: oy.url || 'http://127.0.0.1:11435', masked: false},
				{kind: 'svc_field', service: 'ollaya', field: 'mode', editId: '', label: 'Mode', value: oy.mode || 'offline_router', cycle: true}
			]
		},
		{
			id: 'grubcrawler',
			name: 'Grub Crawler',
			up: grub.running === true,
			expandable: true,
			status: grub.running
				? `running · ${grub.url || grub.container || 'container'} (active)`
				: (grub.url ? `offline · ${grub.url} · fallback: WebPane/HTTP` : 'not configured · internal WebPane/HTTP'),
			fields: [
				{kind: 'svc_field', service: 'grubcrawler', field: 'url', editId: 'grubcrawler', label: 'URL', value: grub.url || '(none — internal WebPane/HTTP)', masked: false}
			]
		},
		{
			id: 'ferricula',
			name: 'Ferricula / Steve',
			up: fc.running === true,
			expandable: true,
			status: `${fc.running ? 'running' : 'offline'} · ${fc.mode || 'off'}${fc.has_token ? ' · token ✓' : ' · no token'}${fc.url ? ' · ' + fc.url : ''}`,
			fields: [
				{kind: 'svc_field', service: 'ferricula', field: 'url', editId: 'ferricula', label: 'URL', value: fc.url || 'http://127.0.0.1:18875', masked: false},
				{kind: 'svc_field', service: 'ferricula', field: 'mode', editId: '', label: 'Mode', value: fc.mode || 'off', cycle: true},
				{kind: 'svc_field', service: 'ferricula', field: 'token', editId: 'ferricula_token', label: 'Operator Token', value: fc.has_token ? '● set (OS keyring) — Enter to replace' : '○ not set — Enter to paste', masked: true}
			]
		}
	]
	const out = []
	for (const d of defs) {
		const isExp = d.expandable && expanded === d.id
		out.push({kind: 'service', id: d.id, name: d.name, up: d.up, expandable: d.expandable, expanded: isExp, status: d.status})
		if (isExp) {
			for (const f of d.fields) out.push(f)
		}
	}
	return out
}
export function buildConfigRows(s = {}) {
	const c = s.config || {}
	const sv = c.services || {}
	const activeProv = c.savedProvider || s.provider || ''
	const provSummary = activeProv ? providerLabel(activeProv) + ' / ' + (c.savedModel || s.model || '') : 'Unconfigured'
	const hzSummary = c.hertz ? ((c.hertz.has_token ? 'token set' : 'no token') + ' · ' + (c.hertz.bind_active || '127.0.0.1')) : 'Pi radio pairing'
	const upCount = [sv.nemesis8?.running, sv.ollama?.running, sv.ollaya?.running, (sv.grubcrawler?.running || sv.grub?.running), sv.ferricula?.running].filter(Boolean).length
	const svcSummary = c.services ? `${upCount}/5 running` : 'checking…'
	const servicesOpen = c.servicesOpen !== false
	const rows = [
		{kind: 'hub', id: 'provider', key: '1', label: 'Ghost Provider & Model', detail: provSummary},
		{kind: 'hub', id: 'hertz', key: '2', label: 'Hertz / Radio', detail: hzSummary},
		{kind: 'toggle_danger', id: 'toggle_n8_danger', key: 'D', label: 'Nemesis8 --danger (unrestricted n8 runs)', checked: c.n8Danger === true},
		{kind: 'services_header', id: 'services_toggle', key: '3', label: 'Services', open: servicesOpen, detail: svcSummary}
	]
	if (servicesOpen) {
		rows.push(...buildServiceAccordionRows(c))
	}
	return rows
}
const safe = str => String(str ?? '').replace(/[\x00-\x09\x0b-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069]/gu, '')
function cells(s) {
	const str = String(s ?? '')
	const len = str.length
	if (len === 0) return []
	let ascii = true
	for (let i = 0; i < len; i++) {
		const code = str.charCodeAt(i)
		if (code < 0x20 || code >= 0x7f) { ascii = false; break }
	}
	if (ascii) {
		const out = new Array(len)
		for (let i = 0; i < len; i++) out[i] = str[i]
		return out
	}
	const out = []
	for (const c of Array.from(safe(str))) {
		if (c === '\uFE0F') {
			if (out.length) {
				const lastIdx = out[out.length - 1] === '\x00' ? out.length - 2 : out.length - 1
				if (lastIdx >= 0) {
					out[lastIdx] += '\uFE0F'
					if (out[out.length - 1] !== '\x00') out.push('\x00')
				}
			}
			continue
		}
		const code = c.charCodeAt(0)
		if (code >= 0x20 && code < 0x7f) {
			out.push(c)
			continue
		}
		if (/\p{Mark}/u.test(c)) continue
		out.push(c)
		if (/[\p{Extended_Pictographic}\u1100-\u115f\u2e80-\ua4cf\uac00-\ud7af\uf900-\ufaff\uff01-\uff60]/u.test(c) && !/[✳✦⚡]/.test(c)) {
			out.push('\x00')
		}
	}
	return out
}
export function toolEmoji(toolText) {
	const name = String(toolText || '').trim().split(/[\s→]+/)[0].toLowerCase()
	if (!name) return '🔧'
	if (/^(web_|open_web|open_in_browser|crawl|fetch|http|url|bookmark)/.test(name) || name.includes('web') || name.includes('crawl')) return '🌐'
	if (/^(terminal_|pane_|shell_|run_)/.test(name)) return '💻'
	if (/^(msg_|delivery_|radio_)/.test(name)) return '✉️'
	if (/^(change_directory|file_|list_dir|read_|write_|nuts_)/.test(name)) return '📂'
	if (/^(lume_|audit_|ti_|shivvr_|search|find)/.test(name) || name.includes('search')) return '🔍'
	if (/^(memory_|ferricula|recall|remember|dream)/.test(name)) return '🧠'
	if (/^(hyperia_spoken_summary|audio_|tts)/.test(name)) return '🔊'
	if (/^(open_tools|show_|tool_mount|create_tool|tool_|tui_|dashboard_|render)/.test(name)) return '🧩'
	if (/^sticky_note/.test(name)) return '📌'
	if (/^(workspace_|tab_|window_)/.test(name)) return '🪟'
	if (/^(settings_|doctor|bug_log|report_bug|consent_|whoami|hyperia_version|agent_|style_|telemetry_|sidecar_)/.test(name)) return '🛠️'
	if (name === 'watercooler') return '☕'
	return '🔧'
}
function clip(str, n) {
	const a = cells(str)
	if (a.length > n) {
		let last = n - 1
		if (a[last] === '\0') last--
		return a.slice(0, max(0, last)).join('').replace(/\0/g, '') + '…'
	}
	return str
}
function expandLiveTokens(raw) {
	const s = String(raw ?? '')
	if (!s.includes('{{')) return s
	const now = new Date()
	const pad2 = n => String(n).padStart(2, '0')
	const h24 = now.getHours()
	const h12 = h24 % 12 || 12
	const ampm = h24 >= 12 ? 'PM' : 'AM'
	const minStr = pad2(now.getMinutes())
	const secStr = pad2(now.getSeconds())
	const time12 = `${h12}:${minStr}:${secStr} ${ampm}`
	const time24 = `${pad2(h24)}:${minStr}:${secStr}`
	const timeShort = `${h12}:${minStr} ${ampm}`
	const isoDate = `${now.getFullYear()}-${pad2(now.getMonth() + 1)}-${pad2(now.getDate())}`
	const weekdays = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday']
	const months = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec']
	const weekday = weekdays[now.getDay()]
	const dateStr = `${weekday.slice(0, 3)}, ${months[now.getMonth()]} ${now.getDate()}, ${now.getFullYear()}`
	const epoch = String(Math.floor(now.getTime() / 1000))
	return s.replace(/\{\{\s*(time_12|time_24|time_short|time|iso_date|date|weekday|day|epoch)\s*\}\}/gi, (_, tok) => {
		switch (tok.toLowerCase()) {
		case 'time':
		case 'time_12': return time12
		case 'time_24': return time24
		case 'time_short': return timeShort
		case 'iso_date': return isoDate
		case 'date': return dateStr
		case 'weekday':
		case 'day': return weekday
		case 'epoch': return epoch
		default: return ''
		}
	})
}
const tone = (a, k) => a.map(x => round(min(255, max(0, x * k))).toString(16).padStart(2, '0')).join('')
const palette = [[29, 188, 175], [86, 254, 218], [38, 178, 241], [88, 119, 252], [183, 127, 255], [235, 142, 239]]
const ramp = Array.from({length: 48}, (_, i) => {
	const p = (i / 47) * 4.999, a = floor(p)
	const rgb = palette[a].map((v, j) => v + (palette[a + 1][j] - v) * (p - a))
	return Array.from({length: 18}, (_, l) => tone(rgb, (l + 1) / 15))
})
const masks = [1, 2, 4, 64, 8, 16, 32, 128]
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
}
// Fixed starfield spanning full height (0..y1) in empty cells, with gentle async twinkle.
function stars(grid, w, y1, t) {
	if (y1 < 2 || w < 23) return
	for (let n = 1; n < w * y1 / 32; n++) {
		const x = floor((sin(n * 483.72) * .5 + .5) * (w - 1)), y = floor((cos(n * 39.11) * .5 + .5) * (y1 - 1))
		if (grid[y][x]) continue
		const f = (1 + sin(n * 313 + t * .93)) * .5
		grid[y][x] = [n % 13 === 0 ? '✦' : n % 5 === 0 ? '⋆' : '·', ramp[floor(x * 47 / w)][round(f * 7) + 1]]
	}
}
const wrapped = new WeakMap()
const wrappedMd = new WeakMap()
const wrappedTool = new WeakMap()
function messageLines(message, width) {
	const hit = wrapped.get(message)
	if (hit && hit.text === message.text && hit.width === width) return hit.lines
	const lines = words(message.text, width)
	wrapped.set(message, {lines, width, text: message.text})
	return lines
}
function markdownLinesCached(message, width) {
	const text = message.text || ''
	const hit = wrappedMd.get(message)
	if (hit && hit.text === text && hit.width === width) return hit.rows
	const rows = renderMarkdownLines(text, width, C, cells)
	wrappedMd.set(message, {rows, width, text})
	return rows
}
function toolLinesCached(message, width) {
	const text = message.text || ''
	const hit = wrappedTool.get(message)
	if (hit && hit.text === text && hit.width === width) return hit.lines
	const lines = words(`${toolEmoji(text)} ${text}`, width)
	wrappedTool.set(message, {lines, width, text})
	return lines
}
function words(str, width) {
	const result = []
	for (let para of safe(str).split('\n')) {
		let line = '', used = 0
		for (const part of para.split(/(\s+)/u)) {
			if (!part) continue
			const size = cells(part).length
			if (used && used + size > width) { result.push(line); line = ''; used = 0 }
			if (!used && !part.trim()) continue
			if (used + size <= width) {
				line += part
				used += size
				continue
			}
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
	const w = max(1, min(floor(columns), 500)), h = max(1, min(floor(rows), 1000))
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
	const cfgMode = s.mode === 'config' || s.mode === 'provider' || s.mode === 'hertz' || s.mode === 'services' || s.mode === 'add_profile' || s.mode === 'sessions' || s.mode === 'monitor' || s.mode === 'toolbox' || s.mode === 'model_settings'
	const edit = !chat && !picker && !cfgMode
	const selected = s.selected ?? 5
	const large = h >= 27 && w >= 41
	const shelf = h >= 16 ? 6 : h >= 11 ? 4 : 3
	const base = h - shelf
	const help = h - 1, inputY = h - (shelf === 6 ? 3 : 2)
	const bodyWidth = min(w - inset * 2, 61)
	const start = floor((w - bodyWidth) / 2)
	let y = large ? 2 : 0
	const working = s.busy && !s.waiting
	const centeredText = s.menuAlign === 'center'
	const putCol = (rowY, str, fg = C.ink, bg, em = false) => {
		const clipped = clip(str, bodyWidth)
		const tx = centeredText ? start + max(0, floor((bodyWidth - cells(clipped).length) / 2)) : start
		if (bg) put(start, rowY, ' '.repeat(bodyWidth), fg, bg, em)
		put(tx, rowY, clipped, fg, bg, em)
	}
	const putBar = (bx, rowY, barW) => {
		if (rowY < 0 || rowY >= h || barW < 4) return
		const seg = max(3, floor(barW * 0.34))
		const span = max(1, barW - seg)
		const pos = s.motion === false ? floor(span / 2) : round(((sin(t * 3.1) + 1) / 2) * span)
		for (let i = 0; i < barW; i++) {
			if (i >= pos && i < pos + seg) {
				const u = seg > 1 ? (i - pos) / (seg - 1) : 0.5
				const hueIdx = clampIdx(floor((i / max(1, barW - 1)) * 47), 48)
				const edge = i === pos && pos > 0 ? '╺' : (i === pos + seg - 1 && pos + seg < barW ? '╸' : '━')
				const level = u > 0.2 && u < 0.8 ? 16 : 12
				put(bx + i, rowY, edge, ramp[hueIdx][level], undefined, level >= 15)
			} else {
				put(bx + i, rowY, '─', C.line)
			}
		}
	}
	const putLoader = (rowY, label) => {
		if (rowY >= base - 1) return rowY
		const spin = Array.from('⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏')[s.motion === false ? 0 : floor(t * 10) % 10]
		putCol(rowY++, spin + ' ' + label, C.mint)
		if (rowY >= base - 1) return rowY
		const barW = max(8, min(bodyWidth - 2, 36))
		const bx = centeredText ? start + max(0, floor((bodyWidth - barW) / 2)) : start
		putBar(bx, rowY, barW)
		return rowY + 1
	}
	const putCheckbox = (rowY, checked, label, id) => {
		if (rowY >= base - 1) return rowY
		const box = checked ? '[✓] ' : '[ ] '
		putCol(rowY, box + label, checked ? C.gold : C.dim, undefined, checked)
		link(start, rowY, bodyWidth, id)
		return rowY + 1
	}
	const scrollWindow = (total, avail, selIdx) => {
		if (avail <= 0 || total <= 0) return {offset: 0, count: 0, above: 0, below: 0}
		if (total <= avail) return {offset: 0, count: total, above: 0, below: 0}
		const safeSel = clampIdx(selIdx < 0 ? 0 : selIdx, total)
		let count = max(1, avail - (avail >= 3 ? 2 : avail === 2 ? 1 : 0))
		let offset = max(0, min(total - count, safeSel - floor(count / 2)))
		if (offset === 0 && avail >= 2) {
			count = min(total, avail - 1)
		} else if (offset + count >= total && avail >= 2) {
			count = min(total, avail - 1)
			offset = max(0, total - count)
		}
		return {offset, count, above: offset, below: max(0, total - (offset + count))}
	}
	const putInlineInput = (rowY, label, rawVal, placeholder, active, submitId = '', masked = false) => {
		if (rowY >= base - 1) return rowY
		const prefix = '▸ ' + label + ': '
		const submitLbl = submitId && bodyWidth >= prefix.length + 12 ? '[Enter]' : ''
		const prefixCells = cells(prefix).length
		const rightReserve = submitLbl ? submitLbl.length + 1 : 0
		const availW = max(1, bodyWidth - prefixCells - rightReserve - 1)
		const bg = active ? '12332f' : C.field
		put(start, rowY, ' '.repeat(bodyWidth), C.ink, bg, false)
		put(start, rowY, clip(prefix, bodyWidth), active ? C.mint : C.dim, bg, active)
		const valStr = safe(rawVal || '')
		const shown = masked ? '•'.repeat(cells(valStr).length) : valStr
		const cIdx = cells(valStr.slice(0, s.cursor ?? valStr.length)).length
		const off = max(0, cIdx - availW + 1)
		const slice = cells(shown).slice(off, off + availW).join('').replace(/\0/g, '')
		const vx = start + prefixCells
		if (!shown) {
			put(vx, rowY, clip(placeholder, availW), C.dim, bg, false)
		} else {
			put(vx, rowY, slice, C.ink, bg, false)
		}
		if (active && !working) {
			const cx = vx + cIdx - off
			if (cx >= start && cx < start + bodyWidth - rightReserve) {
				const ch = cells(shown)[cIdx] || ' '
				put(cx, rowY, ch, C.dark, C.mint, false)
			}
		}
		if (submitLbl) {
			const sx = start + bodyWidth - submitLbl.length
			put(sx, rowY, submitLbl, C.blue, bg, false)
			link(sx, rowY, submitLbl.length, submitId)
		}
		return rowY + 1
	}
	if (picker) {
		const hasSpace = w >= 46
		const labelWidth = hasSpace ? 14 : 0
		const fieldStart = start + labelWidth
		const sessFolder = s.session?.workspaceLabel || 'current folder'
		const sessCount = Number(s.session?.count || 0)
		const sessActive = Number(s.session?.activeCount || 0)
		const sessSummary = `${sessFolder} · ${sessCount} ${sessCount === 1 ? 'saved session' : 'saved sessions'}${sessActive > 0 ? ` · ${sessActive} live` : ''}`
		const names = [
			'URL or history',
			s.shell || (s.live ? 'Choose shell…' : 'PowerShell 7'),
			s.agent || (s.live ? 'Choose harness…' : 'Claude Code'),
			sessSummary,
			s.restore || (s.live ? 'Restore in new windows' : 'chonk.cpp')
		]
		if (w > 57) names[0] = 'Browse history or type a URL'
		if (s.live && !s.restoreTitle) names[0] = 'Enter URL or browse recent'
		const cardStep = large && h >= 29 ? 2 : 1
		for (let j = 0; j < 5; j++) {
			const active = selected === j, key = 'WSHOR'[j]
			const title = j === 4 && s.live && !s.restoreTitle ? 'Workspaces' : (j === 4 && s.restoreTitle ? s.restoreTitle : titles[j])
			const fg = [C.blue, C.mint, C.gold, C.mint, C.purple][j]
			const x = fieldStart, end = start + bodyWidth, bg = active ? '12332f' : C.field
			if (hasSpace) put(start, y, title, active ? C.mint : C.dim)
			put(x, y, ' '.repeat(end - x), C.ink, bg)
			put(x + 1, y, icons[j], fg, bg, true)
			const value = hasSpace ? names[j] : (w >= 34 && j === 1 ? 'Shell · ' + names[j] : w >= 34 && j === 2 ? 'Harness · ' + names[j] : w >= 34 && j === 3 ? 'Sessions · ' + sessFolder : title)
			put(x + 4, y, clip(value, end - x - 9), j === 0 && !active ? C.dim : C.ink, bg)
			put(end - 4, y, '[' + key + ']', active ? C.mint : C.blue, bg)
			if (active) put(x, y, '▎', C.mint, bg)
			link(start, y, bodyWidth, actions[j])
			y += cardStep
		}
		if (large && y + 3 < base) y++
		const links = bodyWidth >= 51 ? [['D', 'Dashboard', 'dashboard'], ['C', 'Configure', 'configure'], ['U', 'Check for updates', 'update']] :
			bodyWidth >= 35 ? [['D', 'Home', 'dashboard'], ['C', 'Config', 'configure'], ['U', 'Updates', 'update']] :
				[['U', 'Check updates', 'update']]
		let len = links.reduce((a, l) => a + l[1].length + 4, 0)
		let gap = max(1, min(4, floor((bodyWidth - len) / 2)))
		let x = floor((w - len - (links.length - 1) * gap) / 2)
		for (const [key, l, id] of links) {
			tip(x, y, key, l, selected === 6 && id === 'update')
			link(x, y, l.length + 4, id)
			x += l.length + 4 + gap
		}
		y += large ? 2 : 1
	} else if (edit) {
		if (h >= 14) {
			put(inset, 0, '‹ Esc  Picker', C.dim)
			link(inset, 0, 13, 'pick')
			if (y === 0) y = 1
		}
		const i = actions.indexOf(s.mode)
		const title = ['Open webpane', 'Shell profile', 'Harness profile', 'Sessions', s.live && !s.restoreTitle ? 'Restore in new windows' : 'Saved Tabs'][i]
		putCol(y++, title, C.mint, undefined, true)
		if (large && y < base - 3) y++
		if (!working && y < base - 1) {
			const fieldLbl = s.mode === 'web' ? 'URL' : s.mode === 'restore' ? 'Name' : 'Profile'
			const fieldPh = s.mode === 'web' ? 'https:// or #tag / search…' : s.mode === 'restore' ? 'Workspace name' : 'Pick below or type name'
			y = putInlineInput(y, fieldLbl, s.input, fieldPh, true, 'submit')
			if (y < base - 2) y++
		}
		const options = s.choices || []
		const meta = Array.isArray(s.choiceMeta) ? s.choiceMeta : []
		const hasGroups = meta.some(m => m && (m.group || m.badge))
		if (!working && !s.loadingOptions && s.mode === 'web' && y < base - 1) {
			const isBm = s.web?.filter === 'bookmarks'
			const acts = [
				{lbl: '[Enter] Open / Find', col: C.mint, id: 'submit'},
				{lbl: '[Ctrl+B] ★ Bookmark', col: C.gold, id: 'web_bookmark'},
				{lbl: '[Ctrl+K] Crawl', col: C.blue, id: 'web_crawl'},
				{lbl: isBm ? '[Tab] ★ Bookmarks Only' : '[Tab] All / ★ Bookmarks', col: isBm ? C.gold : C.dim, id: 'web_filter_toggle'}
			]
			const totalW = acts.reduce((acc, a) => acc + a.lbl.length, 0) + (acts.length - 1) * 3
			let ax = centeredText && totalW <= bodyWidth ? start + floor((bodyWidth - totalW) / 2) : start
			for (const a of acts) {
				if (ax + a.lbl.length > start + bodyWidth && ax > start) break
				put(ax, y, a.lbl, a.col)
				link(ax, y, min(a.lbl.length, w - ax), a.id)
				ax += a.lbl.length + 3
			}
			y += y + 2 < base ? 2 : 1
		}
		if (!working && !s.loadingOptions && (s.mode === 'shell' || s.mode === 'agent') && y < base - 1) {
			const selVal = (s.choiceIndex >= 0 ? options[s.choiceIndex] : s.input?.trim()) || ''
			const canEdit = Boolean(selVal && !selVal.startsWith('+ add') && !selVal.startsWith('n8: '))
			const acts = [{lbl: '[Enter] Open', col: C.mint, id: 'submit'}]
			if (canEdit) acts.push({lbl: '[Ctrl+E] Edit', col: C.blue, id: 'edit_profile'})
			acts.push({lbl: '[Ctrl+N] Add new', col: C.dim, id: s.mode === 'shell' ? 'add_shell' : 'add_agent'})
			const totalW = acts.reduce((acc, a) => acc + a.lbl.length, 0) + (acts.length - 1) * 3
			let ax = centeredText && totalW <= bodyWidth ? start + floor((bodyWidth - totalW) / 2) : start
			for (const a of acts) {
				if (ax + a.lbl.length > start + bodyWidth && ax > start) break
				put(ax, y, a.lbl, a.col)
				link(ax, y, min(a.lbl.length, w - ax), a.id)
				ax += a.lbl.length + 3
			}
			y += y + 2 < base ? 2 : 1
		}
		if (working) {
			y = putLoader(y, s.busyLabel || 'Opening…')
		} else if (s.loadingOptions && !options.length) {
			const loadLbl = s.mode === 'agent' ? 'Detecting local & Nemesis8 harnesses…'
				: s.mode === 'shell' ? 'Loading shell profiles…'
					: s.mode === 'restore' ? 'Loading saved tabs…'
						: 'Loading…'
			y = putLoader(y, loadLbl)
		} else if (!hasGroups) {
			const availRows = max(0, base - y - (s.notice ? 3 : 1))
			const win = scrollWindow(options.length, availRows, s.choiceIndex ?? 0)
			if (win.above > 0 && y < base - 1) putCol(y++, `↑ ${win.above} more`, C.low)
			for (let n = win.offset; n < win.offset + win.count && y < base - 1; n++) {
				const curr = s.choiceIndex === n
				link(start, y, bodyWidth, 'option:' + n)
				putCol(y++, (curr ? '› ' : '  ') + options[n], curr ? C.mint : C.dim, curr ? '12332f' : undefined, curr)
			}
			if (win.below > 0 && y < base - 1) putCol(y++, `↓ ${win.below} more`, C.low)
		} else {
			const rows = []
			let lastGroup = ''
			for (let n = 0; n < options.length; n++) {
				const m = meta[n] || {}
				const g = m.group || ''
				if (g && g !== lastGroup) {
					rows.push({kind: 'header', text: g})
					lastGroup = g
				}
				rows.push({kind: 'option', idx: n, label: m.label || options[n], badge: m.badge || ''})
			}
			const availRows = max(0, base - y - (s.notice ? 3 : 1))
			const selRow = rows.findIndex(r => r.kind === 'option' && r.idx === (s.choiceIndex ?? -1))
			const win = scrollWindow(rows.length, availRows, selRow)
			let {offset, count, above, below} = win
			if (selRow > 0 && rows[selRow - 1]?.kind === 'header' && offset === selRow && count > 1) {
				offset = selRow - 1
				above = offset
				below = max(0, rows.length - (offset + count))
			}
			if (above > 0 && y < base - 1) putCol(y++, `↑ ${above} more`, C.low)
			for (let r = offset; r < offset + count && y < base - 1; r++) {
				const row = rows[r]
				if (row.kind === 'header') {
					const hdrColor = /bookmarked|★|container|nemesis/i.test(row.text) ? C.gold : /saved|crawled|metal|local/i.test(row.text) ? C.blue : C.purple
					putCol(y++, '▪ ' + row.text.toUpperCase(), hdrColor, undefined, true)
					continue
				}
				const curr = s.choiceIndex === row.idx
				const bg = curr ? '12332f' : undefined
				const fg = curr ? C.mint : C.dim
				link(start, y, bodyWidth, 'option:' + row.idx)
				if (!centeredText && row.badge) {
					const leftText = (curr ? '› ' : '  ') + row.label
					const badgeLen = cells(row.badge).length
					if (bg) put(start, y, ' '.repeat(bodyWidth), fg, bg, curr)
					if (bodyWidth - badgeLen - 2 >= 8) {
						put(start, y, clip(leftText, bodyWidth - badgeLen - 2), fg, bg, curr)
						const badgeFg = curr ? C.mint : /container/i.test(row.badge) ? C.gold : /metal/i.test(row.badge) ? C.blue : C.low
						put(start + bodyWidth - badgeLen, y, row.badge, badgeFg, bg, false)
					} else {
						put(start, y, clip(leftText, bodyWidth), fg, bg, curr)
					}
					y++
				} else {
					putCol(y++, (curr ? '› ' : '  ') + row.label, fg, bg, curr)
				}
			}
			if (below > 0 && y < base - 1) putCol(y++, `↓ ${below} more`, C.low)
		}
		if (!working && !s.loadingOptions && y < base - 1) {
			const sub = s.mode === 'restore'
				? 'Enter a name to restore'
				: s.inPane ? '' : (s.live ? 'Open beside the focused pane' : 'Preview beside the focused pane')
			if (sub) putCol(y++, sub, C.low)
		}
	} else if (cfgMode) {
		const c = s.config || {}
		const backLabel = s.mode === 'config' ? '‹ Esc  Picker'
			: s.mode === 'add_profile' ? (s.addProfile?.kind === 'shell' ? '‹ Esc  Shells' : '‹ Esc  Agents')
				: (s.mode === 'provider' && c.providerStep === 'models') ? '‹ Esc  Providers'
					: (c.returnMode === 'config' ? '‹ Esc  Config' : '‹ Esc  Back')
		const rightTitle = s.mode === 'config' ? 'Hyperia  /  Config'
			: s.mode === 'add_profile' ? (s.addProfile?.originalName
				? (s.addProfile?.kind === 'shell' ? 'Hyperia  /  Edit Shell' : 'Hyperia  /  Edit Agent')
				: (s.addProfile?.kind === 'shell' ? 'Hyperia  /  Add Shell' : 'Hyperia  /  Add Agent'))
				: s.mode === 'provider' ? 'Hyperia  /  Ghost Provider'
					: s.mode === 'hertz' ? 'Hyperia  /  Hertz Pi'
						: s.mode === 'monitor' ? 'Hyperia  /  Telemetry Monitor'
							: s.mode === 'toolbox' ? 'Hyperia  /  Directory Toolbox'
								: s.mode === 'model_settings' ? 'Hyperia  /  Model Settings'
									: 'Hyperia  /  Services'
		if (h >= 14) {
			put(inset, 0, backLabel, C.dim)
			link(inset, 0, backLabel.length, 'back')
			if (w >= 44) right(0, rightTitle, C.dim)
		}
		// Clicking empty starfield outside the centered menu column dismisses / steps back.
		for (let oy = 1; oy < base; oy++) {
			if (start > 0) link(0, oy, start, 'outside_dismiss')
			if (start + bodyWidth < w) link(start + bodyWidth, oy, w - (start + bodyWidth), 'outside_dismiss')
		}
		y = large ? 2 : 1
		if (s.mode === 'config') {
			const allRows = buildConfigRows(s)
			const selIdx = clampIdx(c.selected ?? 0, max(1, allRows.length))
			putCol(y++, 'Hyperia Config', C.mint, undefined, true)
			if (large && y < base - 2) y++
			const room = max(4, base - y - (s.notice ? 3 : 2))
			const win = scrollWindow(allRows.length, room, selIdx)
			if (win.above > 0 && y < base - 1) putCol(y++, `↑ ${win.above} more`, C.low)
			for (let i = win.offset; i < win.offset + win.count && y < base - 1; i++) {
				const r = allRows[i]
				const active = i === selIdx
				const bg = active ? '12332f' : undefined
				if (r.kind === 'hub') {
					const detail = r.detail ? ' · ' + r.detail : ''
					const line = (active ? '› ' : '  ') + '[' + r.key + '] ' + r.label + detail
					putCol(y, line, active ? C.mint : C.ink, bg, active)
					link(start, y, bodyWidth, 'cfg:' + r.id)
					y++
				} else if (r.kind === 'toggle_danger') {
					const box = r.checked ? '[✓]' : '[ ]'
					const line = (active ? '› ' : '  ') + box + ' ' + r.label + ' · [D]'
					putCol(y, line, active ? C.mint : (r.checked ? C.gold : C.dim), bg, active)
					link(start, y, bodyWidth, 'toggle_n8_danger')
					y++
				} else if (r.kind === 'services_header') {
					const caret = r.open ? '▾ ' : '▸ '
					const line = (active ? '› ' : '  ') + caret + '[3] ' + r.label + ' · ' + r.detail + (r.open ? '  (Enter collapse · R refresh)' : '  (Enter expand)')
					putCol(y, line, active ? C.mint : C.blue, bg, active || r.open)
					link(start, y, bodyWidth, 'services_toggle')
					y++
				} else if (r.kind === 'service') {
					const caret = r.expandable ? (r.expanded ? '▾ ' : '▸ ') : '  '
					const dot = r.up ? '● ' : '○ '
					const line = (active ? '› ' : '  ') + '  ' + caret + dot + r.name.padEnd(17, ' ') + ' ' + r.status
					putCol(y, line, active ? C.mint : (r.up ? C.ink : C.dim), bg, active || r.expanded)
					link(start, y, bodyWidth, 'svc_toggle:' + r.id)
					y++
				} else if (r.kind === 'svc_field') {
					const editing = Boolean(r.editId && c.serviceEditId === r.editId)
					const labelCol = r.label.padEnd(15, ' ')
					if (editing) {
						const shown = r.masked ? '•'.repeat((s.input || '').length) : (s.input || '')
						putCol(y, '      › ' + labelCol + ' ' + shown + '▎', C.mint, '12332f', true)
					} else {
						const hintSuffix = r.cycle ? '  (Enter cycle)' : ''
						putCol(y, (active ? '    › ' : '      ') + labelCol + ' ' + r.value + hintSuffix, active ? C.mint : C.dim, bg, active)
					}
					link(start, y, bodyWidth, `svc_field:${r.service}:${r.field}`)
					y++
				}
			}
			if (win.below > 0 && y < base - 1) putCol(y++, `↓ ${win.below} more`, C.low)
		} else if (s.mode === 'provider') {
			const provList = c.providerList || []
			if (c.providerStep !== 'models') {
				// Step 1: vertical list of Ghost providers (Ollama + Nemesis8 run providers)
				putCol(y++, 'Ghost Provider & Model', C.mint, undefined, true)
				if (large && y < base - 2) y++
				if (c.loading && !provList.length && y < base - 1) {
					y = putLoader(y, 'Detecting Ollama & Nemesis8 providers…')
				} else {
					const room = max(0, base - y - (s.notice ? 5 : 3))
					const selIdx = clampIdx(c.providerIndex ?? 0, max(1, provList.length))
					const win = scrollWindow(provList.length, room, selIdx)
					if (win.above > 0 && y < base - 1) putCol(y++, `↑ ${win.above} more`, C.low)
					for (let i = win.offset; i < win.offset + win.count && y < base - 1; i++) {
						const p = provList[i]
						const curr = i === selIdx
						const bg = curr ? '12332f' : undefined
						const dot = p.ready ? '● ' : '○ '
						const isSaved = p.id === (c.savedProvider || s.provider)
						const leftText = (curr ? '› ' : '  ') + '[' + (i + 1) + '] ' + p.label + (isSaved ? ' ★' : '')
						const rightText = dot + (p.statusText || '')
						link(start, y, bodyWidth, 'prov:' + p.id)
						if (!centeredText && bodyWidth - cells(rightText).length - 2 >= 16) {
							if (bg) put(start, y, ' '.repeat(bodyWidth), curr ? C.mint : C.ink, bg, curr)
							put(start, y, clip(leftText, bodyWidth - cells(rightText).length - 2), curr ? C.mint : (p.ready ? C.ink : C.dim), bg, curr)
							put(start + bodyWidth - cells(rightText).length, y, rightText, p.ready ? C.green : C.low, bg, false)
						} else {
							putCol(y, leftText + '  ' + dot, curr ? C.mint : (p.ready ? C.ink : C.dim), bg, curr)
						}
						y++
					}
					if (win.below > 0 && y < base - 1) putCol(y++, `↓ ${win.below} more`, C.low)
					if (y < base - 2) y++
					if (y < base - 1) {
						y = putCheckbox(y, c.n8Danger === true, 'Nemesis8 --danger (unrestricted n8 runs) · [D]', 'toggle_n8_danger')
					}
				}
			} else {
				// Step 2: selected provider's models, level toggle, and pull/build action
				const provEntry = provList.find(p => p.id === c.provider) || {id: c.provider, label: providerLabel(c.provider), ready: true}
				putCol(y++, provEntry.label + (provEntry.ready ? '  ●' : '  ○'), provEntry.ready ? C.mint : C.gold, undefined, true)
				if (large && y < base - 2) y++
				if (!provEntry.ready && y < base - 2) {
					if (c.provider === 'ollama') {
						putCol(y++, 'Install Ollama: https://ollama.com/download · Start: ollama serve', C.gold)
					} else if (c.provider.startsWith('n8:')) {
						const n8Name = c.provider.slice(3)
						putCol(y++, c.n8Installed
							? `Not built in Nemesis8 yet. Run: n8 build --${n8Name}`
							: 'Install Nemesis8 first: https://deepbluedynamics.com/nemesis8', C.gold)
					}
					y++
				}
				// Action bar
				const list = c.models || []
				const selIdx = clampIdx(c.modelIndex ?? 0, max(1, list.length))
				const selItem = list[selIdx]
				if (y < base - 1) {
					const acts = []
					if (c.provider === 'ollama') {
						acts.push({lbl: `[Ctrl+P] Port: ${c.ollamaPort || 11434}`, col: C.blue, id: 'port'})
						if (provEntry.ready && selItem && !selItem.installed && !selItem.cloud) {
							acts.push({lbl: '[P] Pull in terminal', col: C.gold, id: 'prov_action'})
						}
					} else if (c.provider.startsWith('n8:')) {
						if (!provEntry.ready && c.n8Installed) {
							acts.push({lbl: '[B] Build in terminal', col: C.gold, id: 'prov_action'})
						}
						if (selItem?.levels?.length) {
							acts.push({lbl: `[L] Level: ${c.effortLevel || 'low'}`, col: C.blue, id: 'cycle_level'})
						}
						acts.push({
							lbl: (c.n8Danger ? '[✓]' : '[ ]') + ' --danger [D]',
							col: c.n8Danger ? C.gold : C.dim,
							id: 'toggle_n8_danger'
						})
					}
					if (provEntry.ready) {
						acts.push({lbl: '[Enter] Save', col: C.mint, id: 'save_provider'})
					}
					if (acts.length) {
						const totalW = acts.reduce((acc, a) => acc + a.lbl.length, 0) + (acts.length - 1) * 3
						let ax = centeredText && totalW <= bodyWidth ? start + floor((bodyWidth - totalW) / 2) : start
						for (const a of acts) {
							if (ax + a.lbl.length > start + bodyWidth && ax > start) break
							put(ax, y, a.lbl, a.col)
							link(ax, y, min(a.lbl.length, w - ax), a.id)
							ax += a.lbl.length + 3
						}
						y += 2
					}
				}
				// Inline filter / port input inside the provider view (never hijacks the chat box)
				if (y < base - 1) {
					if (c.promptKind === 'port') {
						y = putInlineInput(y, 'Ollama port', s.input, '11434', !working, 'save_provider')
					} else {
						y = putInlineInput(y, 'Model', s.input, 'Filter or type model ID…', !working, 'save_provider')
					}
					if (y < base - 2) y++
				}
				// Scrollable model list
				const room = max(0, base - y - (s.notice ? 3 : 1))
				if (c.loading && !list.length && y < base - 1) {
					y = putLoader(y, 'Loading models…')
				} else if (!list.length && y < base - 1) {
					putCol(y++, 'No matching models — type any model ID above and press Enter.', C.dim)
				} else if (room > 0) {
					const win = scrollWindow(list.length, room, selIdx)
					if (win.above > 0 && y < base - 1) putCol(y++, `↑ ${win.above} more`, C.low)
					for (let i = win.offset; i < win.offset + win.count && y < base - 1; i++) {
						const item = list[i], curr = i === selIdx
						const fg = curr ? C.mint : item.installed ? C.ink : item.cloud ? C.blue : C.dim
						putCol(y, (curr ? '› ' : '  ') + item.label, fg, curr ? '12332f' : undefined, curr)
						link(start, y, bodyWidth, 'model:' + i)
						y++
					}
					if (win.below > 0 && y < base - 1) putCol(y++, `↓ ${win.below} more`, C.low)
				}
			}
		} else if (s.mode === 'hertz') {
			const hData = c.hertz
			putCol(y++, 'Hertz / Radio (Pi Setup)', C.mint, undefined, true)
			if (large && y < base - 2) y++
			if (c.loading && !hData) {
				y = putLoader(y, 'Loading Hertz / Radio Pi setup…')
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
					putCol(y++, k + ': ' + v, col)
				}
				y++
				if (y < base - 1) {
					const acts = [['M', 'Mint token', 'hertz_mint'], ['R', 'Rotate', 'hertz_rotate'], ['B', 'Toggle bind', 'hertz_bind'], ['U', 'Hertz URL', 'hertz_url']]
					const totalA = acts.reduce((acc, [k, lbl]) => acc + k.length + lbl.length + 3, 0) + (acts.length - 1) * 2
					let ax = centeredText && totalA <= bodyWidth ? start + floor((bodyWidth - totalA) / 2) : start
					for (const [k, lbl, id] of acts) {
						const len = k.length + lbl.length + 3
						if (ax + len > start + bodyWidth) break
						tip(ax, y, k, lbl, false)
						link(ax, y, len, id)
						ax += len + 2
					}
					y += 2
				}
				if (c.promptKind === 'hertz_url' && y < base - 1) {
					y = putInlineInput(y, 'Hertz URL', s.input, 'http://192.168.1.50:8770', !working, 'hertz_save_url')
					if (y < base - 2) y++
				}
				if (c.hertzSnippet && y < base - 1) {
					const copyActs = [['C', 'Copy token', 'hertz_copy_token'], ['E', 'Copy .env', 'hertz_copy_env']]
					let cx = start
					for (const [k, lbl, id] of copyActs) {
						const len = k.length + lbl.length + 3
						if (cx + len > w - inset) break
						tip(cx, y, k, lbl, true)
						link(cx, y, len, id)
						cx += len + 2
					}
					y += 2
					const fullW = max(16, w - inset * 2)
					const putFull = (rawLine, fg = C.ink, hitId = '') => {
						const str = safe(rawLine)
						if (!str) return
						const lineLen = cells(str).length
						if (lineLen <= w - start - inset) {
							if (y < base - 1) {
								if (hitId) link(start, y, lineLen, hitId)
								put(start, y++, str, fg)
							}
							return
						}
						if (lineLen <= fullW) {
							if (y < base - 1) {
								if (hitId) link(inset, y, lineLen, hitId)
								put(inset, y++, str, fg)
							}
							return
						}
						// Hard-wrap across full pane width with ZERO ellipsis truncation so tokens are always complete.
						for (let pos = 0; pos < str.length && y < base - 1; pos += fullW) {
							const chunk = str.slice(pos, pos + fullW)
							if (hitId) link(inset, y, cells(chunk).length, hitId)
							put(inset, y++, chunk, fg)
						}
					}
					if (y < base - 1) putCol(y++, 'Pi .env snippet (click C / token to copy):', C.mint)
					for (const line of String(c.hertzSnippet).split(/\r?\n/)) {
						if (y >= base - 1) break
						if (line.trim()) {
							const isTok = /^HYPERIA(?:_AGENT)?_TOKEN=/.test(line.trim())
							putFull(line, line.startsWith('HYPERIA_') ? C.mint : C.ink, isTok ? 'hertz_copy_token' : 'hertz_copy_env')
						}
					}
				}
				if (c.hertzSsh && y < base - 1) {
					const fullW = max(16, w - inset * 2)
					putCol(y++, 'SSH tunnel:', C.dim)
					const sshStr = safe(c.hertzSsh)
					const sx = cells(sshStr).length <= w - start - inset ? start : inset
					for (let pos = 0; pos < sshStr.length && y < base - 1; pos += fullW) {
						put(sx, y++, sshStr.slice(pos, pos + fullW), C.blue)
					}
				}
			}
		} else if (s.mode === 'model_settings') {
			const ms = s.modelSettings || {}
			const vals = ms.values || {}
			const rows = [
				{key: 'think', label: 'Thinking / Reasoning', val: vals.think === null || vals.think === undefined ? 'auto' : (vals.think ? 'on' : 'off')},
				{key: 'temperature', label: 'Temperature', val: vals.temperature === null || vals.temperature === undefined ? 'auto' : String(vals.temperature)},
				{key: 'max_output_tokens', label: 'Max Output Tokens', val: vals.max_output_tokens === null || vals.max_output_tokens === undefined ? 'auto' : String(vals.max_output_tokens)},
				{key: 'context_tokens', label: 'Context Window', val: vals.context_tokens === null || vals.context_tokens === undefined ? 'auto' : String(vals.context_tokens)},
				{key: 'tool_doors', label: 'Tool Doors', val: vals.tool_doors || 'auto'},
				{key: 'xml_tool_fallback', label: 'XML <tool_call> Fallback', val: vals.xml_tool_fallback === null || vals.xml_tool_fallback === undefined ? 'auto' : (vals.xml_tool_fallback ? 'on' : 'off')}
			]
			putCol(y++, `⚙ Model Settings · ${safe(ms.model || 'unknown')}`, C.mint, undefined, true)
			if (large && y < base - 2) y++
			for (let i = 0; i < rows.length && y < base - 2; i++) {
				const r = rows[i], active = (ms.index ?? 0) === i
				const isCustom = r.val !== 'auto'
				const line = `${active ? '› ' : '  '}${r.label.padEnd(25)}  [${r.val}]`
				putCol(y, line, active ? C.mint : (isCustom ? C.gold : C.dim), active ? '12332f' : undefined, active)
				link(start, y, bodyWidth, 'ms:field:' + i)
				y++
			}
			if (y < base - 1) {
				y++
				const ax = centeredText ? start + max(0, floor((bodyWidth - 28) / 2)) : start
				if (y < base - 1) {
					tip(ax, y, 'S', ms.saving ? 'Saving…' : 'Save', false)
					link(ax, y, 10, 'ms:save')
					tip(ax + 12, y, 'R', 'Reset defaults', false)
					link(ax + 12, y, 18, 'ms:reset')
					y++
				}
			}
		} else if (s.mode === 'toolbox') {
			const tb = s.toolbox || {}
			const data = tb.data || null
			const workerBadge = data?.evolve_worker_available ? '● evolve-mcp ready' : '○ evolve-mcp offline'
			putCol(y++, `🧰 Directory Toolbox · gen ${Number(data?.generation || 0)} · ${workerBadge}`, C.mint, undefined, true)
			if (large && y < base - 2) y++
			if (tb.loading && !data) {
				y = putLoader(y, 'Loading directory evolved functions & saved apps…')
			} else if (tb.error && !data) {
				putCol(y++, `! ${tb.error}`, C.red)
			} else {
				const fns = [...(data?.functions || []), ...(data?.global_functions || [])]
				const apps = [...(data?.apps || []), ...(data?.global_apps || [])]
				if (y < base - 2) putCol(y++, `Evolved Rust Functions (${fns.length})`, C.blue, undefined, true)
				if (!fns.length && y < base - 2) {
					putCol(y++, '  (none yet — ask Ghost to evolve a directory fn_* tool)', C.dim)
				} else {
					for (const f of fns.slice(0, 6)) {
						if (y >= base - 2) break
						putCol(y++, `  ⚙ ${f.name}@v${f.rev} [${f.scope}] · ${clip(f.description || '', max(10, bodyWidth - 28))}`, C.ink)
					}
				}
				if (y < base - 2) y++
				if (y < base - 2) putCol(y++, `Saved Workspace Apps (${apps.length})`, C.blue, undefined, true)
				if (!apps.length && y < base - 2) {
					putCol(y++, '  (none yet — Ghost & MCP agents can save apps with manifests)', C.dim)
				} else {
					const selIdx = clampIdx(tb.index ?? 0, apps.length)
					for (let i = 0; i < apps.length && y < base - 2; i++) {
						const a = apps[i]
						const active = i === selIdx
						const posTag = a.default_position ? `@${a.default_position}` : ''
						const line = `${active ? '› ' : '  '}🧩 ${a.name} (${a.kind}${posTag} · ${a.scope}) · ${clip(a.description || a.id, max(8, bodyWidth - 36))}`
						putCol(y++, line, active ? C.mint : C.ink, active ? '12332f' : undefined, active)
					}
				}
			}
		} else if (s.mode === 'monitor') {
			const mon = s.monitor || {}
			const data = mon.data || null
			const lume = data?.lume || null
			const lumeBadge = lume?.available
				? `● ${lume.version || 'lume'}`
				: '○ Embedded BM25'
			putCol(y++, `📊 Live Telemetry Monitor · ${lumeBadge}${mon.updatedAt ? ' · ' + mon.updatedAt : ''}`, C.mint, undefined, true)
			if (large && y < base - 2) y++
			if (mon.loading && !data) {
				y = putLoader(y, 'Querying host telemetry & OTLP metrics…')
			} else if (mon.error && !data) {
				putCol(y++, `! ${mon.error}`, C.red)
			} else {
				const win = data?.window || {}
				const tokIn = Number(win.tokens_in || 0)
				const tokOut = Number(win.tokens_out || 0)
				const tokCache = Number(win.tokens_cache || 0)
				const edits = Number(win.file_edits || 0)
				const added = Number(win.lines_added || 0)
				const removed = Number(win.lines_removed || 0)
				const rxKb = ((Number(win.net_inbound_bytes || 0)) / 1024).toFixed(1)
				const txKb = ((Number(win.net_outbound_bytes || 0)) / 1024).toFixed(1)
				if (y < base - 2) {
					putCol(y++, `Tokens ${tokIn}/${tokOut} (cache ${tokCache}) · Edits ${edits} (+${added} -${removed}) · Net ↓${rxKb} ↑${txKb}KB`, C.ink)
				}
				const series = Array.isArray(data?.metrics?.series) ? data.metrics.series : []
				if (y < base - 2) {
					y++
					putCol(y++, `OTLP Metrics (${series.length} series · ${Number(data?.metrics?.total_stored || 0)} samples)`, C.blue, undefined, true)
				}
				if (!series.length && y < base - 2) {
					putCol(y++, 'No OTLP metric samples yet (POST /otel/v1/metrics).', C.dim)
				} else {
					const sparks = '▁▂▃▄▅▆▇█'
					for (const sr of series.slice(0, 6)) {
						if (y >= base - 2) break
						const pts = Array.isArray(sr.series) ? sr.series : []
						const lo = Number(sr.min ?? 0), hi = Number(sr.max ?? lo), span = Math.max(hi - lo, 1e-9)
						const graph = pts.map(v => sparks[Math.max(0, Math.min(7, Math.round(((v - lo) / span) * 7)))]).join('')
						const unit = sr.unit ? ' ' + sr.unit : ''
						const svc = sr.service ? ` [${sr.service}]` : ''
						putCol(y++, `${clip(sr.name, 26).padEnd(26)}  ${graph.padEnd(16)}  ${Number(sr.latest || 0).toFixed(1)}${unit}${svc}`, C.mint)
					}
				}
				const panesObj = data?.panes && typeof data.panes === 'object' ? data.panes : {}
				const paneRows = Object.entries(panesObj)
				if (y < base - 2) {
					y++
					putCol(y++, `Active Panes (${paneRows.length})`, C.blue, undefined, true)
				}
				if (!paneRows.length && y < base - 2) {
					putCol(y++, 'No pane telemetry recorded yet.', C.dim)
				} else {
					for (const [uid, pm] of paneRows.slice(0, 5)) {
						if (y >= base - 2) break
						const pEdits = Number(pm?.file_edits || 0)
						const pAdd = Number(pm?.lines_added || 0)
						const pRem = Number(pm?.lines_removed || 0)
						const pTok = Number(pm?.tokens_in || 0) + Number(pm?.tokens_out || 0)
						putCol(y++, `${clip(uid, 14).padEnd(14)}  edits:${String(pEdits).padEnd(4)} +${pAdd}/-${pRem}  tokens:${pTok}`, C.dim)
					}
				}
				if (y < base - 1) {
					y++
					const rx = centeredText ? start + max(0, floor((bodyWidth - 11) / 2)) : start
					if (y < base - 1) {
						tip(rx, y, 'R', 'Refresh', false)
						link(rx, y, 11, 'monitor_refresh')
						y++
					}
				}
			}
		} else if (s.mode === 'services') {
			putCol(y++, 'Local Services', C.mint, undefined, true)
			if (large && y < base - 2) y++
			if (c.loading && !c.services) {
				y = putLoader(y, 'Probing Nemesis8, Ollama, Ollaya, Grub Crawler & Ferricula…')
			} else {
				const rows = buildServiceAccordionRows(c)
				const selIdx = clampIdx(c.serviceIndex ?? 0, max(1, rows.length))
				for (let i = 0; i < rows.length && y < base - 3; i++) {
					const r = rows[i]
					const active = i === selIdx
					const bg = active ? '12332f' : undefined
					if (r.kind === 'service') {
						const caret = r.expandable ? (r.expanded ? '▾ ' : '▸ ') : '  '
						const dot = r.up ? '● ' : '○ '
						const line = (active ? '› ' : '  ') + caret + dot + r.name.padEnd(18, ' ') + r.status
						putCol(y, line, active ? C.mint : (r.up ? C.ink : C.dim), bg, active || r.expanded)
						link(start, y, bodyWidth, 'svc_toggle:' + r.id)
						y++
					} else if (r.kind === 'svc_field') {
						const editing = Boolean(r.editId && c.serviceEditId === r.editId)
						const labelCol = r.label.padEnd(15, ' ')
						if (editing) {
							const shown = r.masked ? '•'.repeat((s.input || '').length) : (s.input || '')
							putCol(y, '    › ' + labelCol + ' ' + shown + '▎', C.mint, '12332f', true)
						} else {
							const hintSuffix = r.cycle ? '  (Enter cycle)' : ''
							putCol(y, (active ? '  › ' : '    ') + labelCol + ' ' + r.value + hintSuffix, active ? C.mint : C.dim, bg, active)
						}
						link(start, y, bodyWidth, `svc_field:${r.service}:${r.field}`)
						y++
					}
				}
				const editingInlineField = rows.some(r => r.kind === 'svc_field' && r.editId && r.editId === c.serviceEditId)
				if (c.serviceEditId && !editingInlineField && y < base - 1) {
					y++
					const isSecret = c.serviceEditId === 'ferricula_token'
					const promptLabel = isSecret ? 'Ferricula / Steve token: ' : `Edit ${c.serviceEditId}: `
					const shown = isSecret ? '•'.repeat((s.input || '').length) : (s.input || '')
					const fieldText = promptLabel + shown
					putCol(y, fieldText + '▎', C.mint, '12332f', true)
					y++
					if (y < base - 1) {
						const subHint = isSecret
							? 'Enter save to OS keyring   "-" clear   Esc cancel'
							: 'Enter save   Esc cancel'
						putCol(y, subHint, C.dim)
						y++
					}
				} else if (!c.serviceEditId && y < base - 1) {
					y++
					const rx = centeredText ? start + max(0, floor((bodyWidth - 52) / 2)) : start
					if (y < base - 1) {
						let cx = rx
						cx = tip(cx, y, 'Enter', 'Expand/Edit', false); link(rx, y, cx - rx, 'service_edit'); cx += 2
						const mx = cx
						cx = tip(cx, y, 'M', 'Mode', false); link(mx, y, cx - mx, 'service_mode'); cx += 2
						const tx = cx
						cx = tip(cx, y, 'T', 'Steve token', false); link(tx, y, cx - tx, 'service_token'); cx += 2
						const rfx = cx
						cx = tip(cx, y, 'R', 'Refresh', false); link(rfx, y, cx - rfx, 'services_refresh')
						y++
					}
				}
			}
		} else if (s.mode === 'add_profile') {
			const ap = s.addProfile || {}
			const isShell = ap.kind === 'shell'
			const isEdit = Boolean(ap.originalName)
			const f = ap.fields || {}
			const activeIdx = ap.fieldIndex ?? 0
			const heading = isEdit
				? (isShell ? 'Edit Shell Profile' : 'Edit Harness Profile')
				: (isShell ? 'Add Custom Shell' : 'Add Custom Harness')
			putCol(y++, heading, C.mint, undefined, true)
			if (large && y < base - 2) y++
			const rowsData = isShell ? [
				{key: 'name', label: 'Name', placeholder: 'e.g. SSH Prod, WSL Ubuntu', req: true},
				{key: 'executable', label: 'Shell path', placeholder: 'e.g. pwsh.exe or /bin/zsh', req: true},
				{key: 'args', label: 'Command / Args', placeholder: 'optional startup cmd or comma args', req: false},
				{key: 'env', label: 'Env vars', placeholder: 'optional, KEY=VAL, KEY2=VAL2', req: false}
			] : [
				{key: 'name', label: 'Name', placeholder: 'e.g. Aider, Claude (Work)', req: true},
				{key: 'executable', label: 'Executable', placeholder: 'e.g. aider, claude, C:\\...\\agent.exe', req: true},
				{key: 'args', label: 'Arguments', placeholder: 'optional, comma-separated', req: false},
				{key: 'env', label: 'Env vars', placeholder: 'optional, KEY=VAL, KEY2=VAL2', req: false}
			]
			for (let i = 0; i < rowsData.length && y < base - 2; i++) {
				const rd = rowsData[i]
				const curr = i === activeIdx
				const val = safe(curr ? (s.input ?? f[rd.key] ?? '') : (f[rd.key] || ''))
				if (curr) {
					putInlineInput(y, rd.label, val, rd.placeholder, true)
					link(start, y, bodyWidth, 'addfield:' + i)
					y++
				} else {
					const prefix = '  ' + rd.label + ': '
					const shown = val || ('(' + rd.placeholder + ')')
					putCol(y, prefix + shown, val ? C.ink : C.dim)
					link(start, y, bodyWidth, 'addfield:' + i)
					y++
				}
			}
			if (y < base - 1) {
				y++
				const canSave = !!(String(activeIdx === 0 ? s.input : (f.name || '')).trim() && String(activeIdx === 1 ? s.input : (f.executable || '')).trim())
				const acts = [{lbl: '[Ctrl+S] Save', col: canSave ? C.mint : C.dim, id: 'save_add_profile', em: canSave}]
				if (ap.canDelete) {
					acts.push({
						lbl: ap.confirmDelete ? '[Ctrl+D] Confirm Delete!' : '[Ctrl+D] Delete',
						col: ap.confirmDelete ? C.red : C.gold,
						id: 'delete_profile',
						em: Boolean(ap.confirmDelete)
					})
				}
				acts.push({lbl: '[Esc] Cancel', col: C.dim, id: 'back', em: false})
				const totalW = acts.reduce((acc, a) => acc + a.lbl.length, 0) + (acts.length - 1) * 3
				let ax = centeredText && totalW <= bodyWidth ? start + floor((bodyWidth - totalW) / 2) : start
				if (y < base - 1) {
					for (const a of acts) {
						if (ax + a.lbl.length > w - inset && ax > start) break
						put(ax, y, a.lbl, a.col, undefined, a.em)
						link(ax, y, min(a.lbl.length, w - ax), a.id)
						ax += a.lbl.length + 3
					}
					y++
				}
			}
		} else if (s.mode === 'sessions') {
			const sess = s.session || {}
			const view = sess.view === 'workspaces' ? 'workspaces' : 'sessions'
			const wsLbl = sess.workspaceLabel || 'current folder'
			const sessCount = Number(sess.count ?? (sess.sessions || []).length)
			putCol(y++, view === 'workspaces' ? 'Switch Directory' : `Sessions · ${wsLbl} (${sessCount} saved)`, C.mint, undefined, true)
			if (sess.workspace && y < base - 3) {
				putCol(y++, clip(sess.workspace, bodyWidth), C.dim)
			}
			if (large && y < base - 3) y++
			if (y < base - 1) {
				y = putInlineInput(y, view === 'workspaces' ? 'Dir' : 'Filter', s.input || '', view === 'workspaces' ? 'Filter or type directory path + Enter' : 'Filter sessions…', true)
				if (y < base - 2) y++
			}
			if (y < base - 1) {
				const acts = [
					{lbl: view === 'workspaces' ? '[Tab] Sessions' : '[Tab] Switch Dir', col: C.blue, id: 'sessions:toggle'},
					{lbl: '[N] New session', col: C.mint, id: 'sessions:new'},
					{lbl: '[P] Pin', col: C.dim, id: 'ws_pin'},
					{lbl: '[F] Forget', col: C.dim, id: 'ws_forget'}
				]
				let ax = start
				for (const a of acts) {
					if (ax + a.lbl.length > start + bodyWidth && ax > start) break
					put(ax, y, a.lbl, a.col)
					link(ax, y, min(a.lbl.length, w - ax), a.id)
					ax += a.lbl.length + 2
				}
				y += y + 2 < base ? 2 : 1
			}
			if (sess.loading) {
				y = putLoader(y, 'Loading sessions…')
			} else {
				const q = (s.input || '').trim().toLowerCase()
				const rows = view === 'workspaces'
					? (sess.workspaces || []).filter(wRow => !q || String(wRow.label || '').toLowerCase().includes(q) || String(wRow.display_path || '').toLowerCase().includes(q))
					: (sess.sessions || []).filter(sRow => !q || String(sRow.title || '').toLowerCase().includes(q) || String(sRow.workspace_path || '').toLowerCase().includes(q))
				const availRows = max(0, base - y - (s.notice ? 3 : 1))
				const win = scrollWindow(rows.length, availRows, sess.index ?? 0)
				if (win.above > 0 && y < base - 1) putCol(y++, `↑ ${win.above} more`, C.low)
				if (!rows.length && y < base - 1) {
					putCol(y++, view === 'workspaces' ? 'No saved directories yet.' : 'No sessions yet — press N to start one.', C.dim)
				}
				for (let n = win.offset; n < win.offset + win.count && y < base - 1; n++) {
					const row = rows[n]
					const curr = n === (sess.index ?? 0)
					const badge = view === 'workspaces'
						? ((row.pinned ? '★ ' : '') + (row.active_count ? `● ${row.active_count} active` : `${row.session_count || 0} sess`))
						: (row.active_turn_id ? '● running' : `${row.message_count || 0} msg`)
					const title = view === 'workspaces' ? (row.label || row.display_path) : (row.title || row.id)
					const lineText = `${curr ? '› ' : '  '}${title}${badge ? '  ' + badge : ''}`
					link(start, y, bodyWidth, (view === 'workspaces' ? 'ws:' : 'session:') + n)
					putCol(y++, lineText, curr ? C.mint : C.dim, curr ? '12332f' : undefined, curr)
				}
				if (win.below > 0 && y < base - 1) putCol(y++, `↓ ${win.below} more`, C.low)
			}
		}
		// Clicking empty space below menu content also steps back cleanly.
		for (let oy = y + 1; oy < base; oy++) {
			link(start, oy, bodyWidth, 'outside_dismiss')
		}
	} else {
		if (h >= 14) {
			put(inset, 0, '‹ Esc  Picker', C.dim)
			link(inset, 0, 13, 'pick')
			const histAll = s.history || []
			let lastClearIdx = -1
			for (let i = histAll.length - 1; i >= 0; i--) {
				if (histAll[i]?.kind === 'clear') { lastClearIdx = i; break }
			}
			const hasClears = lastClearIdx >= 0
			if ((hasClears || s.showAllHistory) && w >= 42) {
				const hiddenCount = lastClearIdx >= 0 ? histAll.slice(0, lastClearIdx).filter(m => m.kind !== 'clear').length : 0
				const histLbl = s.showAllHistory
					? (hasClears ? '[F4] Full history (clears marked)' : '[F4] Full history')
					: `[F4] Show full history (+${hiddenCount})`
				const hx = inset + 16
				const maxHistW = w - inset - hx - (w >= 76 ? 20 : 1)
				if (maxHistW >= 14) {
					const clippedHist = clip(histLbl, maxHistW)
					put(hx, 0, clippedHist, s.showAllHistory ? C.gold : C.blue)
					link(hx, 0, cells(clippedHist).length, 'toggle_history')
				}
			}
			const mailUnread = Math.max(0, Number(s.mail?.unread || 0))
			const showBrand = w >= (hasClears || s.showAllHistory ? 76 : 47)
			if (showBrand) right(0, 'Hyperia  /  Ghost', C.dim)
			if (s.live && (mailUnread > 0 || w >= 60)) {
				const mailLbl = mailUnread > 0 ? `✉ ${mailUnread}` : '✉ 0'
				const brandReserve = showBrand ? 19 : 0
				const mx = w - inset - brandReserve - cells(mailLbl).length
				if (mx > inset + 14) {
					put(mx, 0, mailLbl, mailUnread > 0 ? C.gold : C.low, undefined, mailUnread > 0)
					link(mx, 0, cells(mailLbl).length, 'check_mail')
				}
			}
			y = 1
		} else y = 0
	}
	const notice = s.notice && !(s.notice === 'Esc stop' && working) ? words(s.notice, w - inset * 2).slice(0, min(2, max(0, base - y))) : []
	let bottom = base - notice.length
	if (notice.length) notice.forEach((line, i) => put(inset, bottom + i, line, C.gold))
	const activeWidget = chat && s.widget && s.widget.kind !== 'unsupported' ? s.widget : null
	if (activeWidget && bottom - y >= 2) {
		const wx = inset
		const ww = max(12, w - inset * 2)
		const maxCardH = max(2, bottom - y)
		const renderWidgetField = (rowY, label, rawVal, placeholder, focused, masked, clickId, submitId = '') => {
			const prefix = (focused ? '▸ ' : '  ') + label + ': '
			const submitLbl = focused && submitId && ww >= prefix.length + 12 ? '[Enter]' : ''
			const prefixCells = cells(prefix).length
			const rightReserve = submitLbl ? submitLbl.length + 1 : 0
			const availW = max(1, ww - prefixCells - rightReserve - 1)
			const bg = focused ? '12332f' : C.field
			put(wx, rowY, ' '.repeat(ww), C.ink, bg, false)
			put(wx, rowY, clip(prefix, ww), focused ? C.mint : C.dim, bg, focused)
			const valStr = safe(rawVal || '')
			const shown = masked ? '•'.repeat(cells(valStr).length) : valStr
			const cIdx = focused ? cells(valStr.slice(0, s.cursor ?? valStr.length)).length : 0
			const off = focused ? max(0, cIdx - availW + 1) : 0
			const slice = cells(shown).slice(off, off + availW).join('').replace(/\0/g, '')
			const vx = wx + prefixCells
			if (!shown) put(vx, rowY, clip(placeholder, availW), C.dim, bg, false)
			else put(vx, rowY, slice, C.ink, bg, false)
			if (focused) {
				const cx = vx + cIdx - off
				if (cx >= wx && cx < wx + ww - rightReserve) {
					const ch = cells(shown)[cIdx] || ' '
					put(cx, rowY, ch, C.dark, C.mint, false)
				}
			}
			if (clickId) link(wx, rowY, ww - rightReserve, clickId)
			if (submitLbl) {
				const sx = wx + ww - submitLbl.length
				put(sx, rowY, submitLbl, C.blue, bg, false)
				link(sx, rowY, submitLbl.length, submitId)
			}
		}
		const cardRows = []
		if (activeWidget.kind === 'input') {
			cardRows.push({type: 'header', text: activeWidget.prompt || (activeWidget.masked ? 'Enter secret' : 'Input requested')})
			cardRows.push({type: 'input'})
		} else if (activeWidget.kind === 'button') {
			cardRows.push({type: 'header', text: activeWidget.label || 'Confirm'})
			if (activeWidget.hint && maxCardH >= 3) cardRows.push({type: 'hint', text: activeWidget.hint})
			cardRows.push({type: 'button'})
		} else if (activeWidget.kind === 'picker') {
			cardRows.push({type: 'header', text: activeWidget.prompt || 'Choose an option'})
			const opts = Array.isArray(activeWidget.options) ? activeWidget.options : []
			const optBudget = max(1, min(opts.length, maxCardH - 1))
			const win = scrollWindow(opts.length, optBudget, activeWidget.selected ?? 0)
			if (win.above > 0) cardRows.push({type: 'more', text: `↑ ${win.above} more`})
			for (let i = win.offset; i < win.offset + win.count; i++) cardRows.push({type: 'opt', idx: i, opt: opts[i]})
			if (win.below > 0) cardRows.push({type: 'more', text: `↓ ${win.below} more`})
		} else if (activeWidget.kind === 'form') {
			cardRows.push({type: 'header', text: activeWidget.prompt || 'Fill form'})
			const fields = Array.isArray(activeWidget.fields) ? activeWidget.fields : []
			const fieldBudget = max(1, min(fields.length, maxCardH - 2))
			const win = scrollWindow(fields.length, fieldBudget, activeWidget.fieldIndex ?? 0)
			if (win.above > 0) cardRows.push({type: 'more', text: `↑ ${win.above} more`})
			for (let i = win.offset; i < win.offset + win.count; i++) cardRows.push({type: 'field', idx: i, field: fields[i]})
			if (win.below > 0) cardRows.push({type: 'more', text: `↓ ${win.below} more`})
			cardRows.push({type: 'form_actions'})
		}
		const usedH = min(cardRows.length, maxCardH)
		const cardTop = bottom - usedH
		for (let r = 0; r < usedH; r++) {
			const rowY = cardTop + r
			const spec = cardRows[r]
			if (spec.type === 'header') {
				const dismissLbl = ww >= 24 ? '[Esc] Dismiss' : '[Esc]'
				const titleText = '◈ ' + safe(spec.text || 'Widget')
				put(wx, rowY, ' '.repeat(ww), C.mint, C.field, false)
				put(wx, rowY, clip(titleText, max(1, ww - dismissLbl.length - 1)), C.mint, C.field, true)
				const dx = wx + ww - dismissLbl.length
				put(dx, rowY, dismissLbl, C.dim, C.field, false)
				link(dx, rowY, dismissLbl.length, 'widget:dismiss')
			} else if (spec.type === 'hint') {
				put(wx, rowY, ' '.repeat(ww), C.dim, C.field, false)
				put(wx + 2, rowY, clip(safe(spec.text), max(1, ww - 3)), C.dim, C.field, false)
			} else if (spec.type === 'more') {
				put(wx, rowY, ' '.repeat(ww), C.low, C.field, false)
				put(wx + 2, rowY, clip(spec.text, max(1, ww - 3)), C.low, C.field, false)
			} else if (spec.type === 'input') {
				const lbl = activeWidget.masked ? 'Secret' : activeWidget.inputKind === 'number' ? 'Number' : 'Value'
				const ph = activeWidget.masked ? 'Paste or type secret (masked)…' : 'Type reply and press Enter…'
				renderWidgetField(rowY, lbl, s.input, ph, true, Boolean(activeWidget.masked), '', 'widget:submit')
			} else if (spec.type === 'button') {
				put(wx, rowY, ' '.repeat(ww), C.ink, C.field, false)
				const okLbl = ' [Enter] ' + clip(safe(activeWidget.label || 'Confirm'), max(6, ww - 26)) + ' '
				put(wx + 1, rowY, okLbl, C.mint, '12332f', true)
				link(wx + 1, rowY, cells(okLbl).length, 'widget:confirm')
				const cancelX = wx + 1 + cells(okLbl).length + 2
				if (cancelX + 13 <= wx + ww) {
					put(cancelX, rowY, '[Esc] Dismiss', C.dim, C.field, false)
					link(cancelX, rowY, 13, 'widget:dismiss')
				}
			} else if (spec.type === 'opt') {
				const curr = spec.idx === (activeWidget.selected ?? 0)
				const bg = curr ? '12332f' : C.field
				const lineText = `${curr ? '› ' : '  '}${spec.idx + 1}. ${safe(spec.opt?.label || spec.opt?.value || '')}`
				put(wx, rowY, ' '.repeat(ww), curr ? C.mint : C.ink, bg, curr)
				put(wx, rowY, clip(lineText, ww), curr ? C.mint : C.ink, bg, curr)
				link(wx, rowY, ww, 'widget:opt:' + spec.idx)
			} else if (spec.type === 'field') {
				const curr = spec.idx === (activeWidget.fieldIndex ?? 0)
				const f = spec.field
				const rawVal = curr ? s.input : (f.value || '')
				renderWidgetField(rowY, f.label, rawVal, f.placeholder, curr, Boolean(f.masked), 'widget:field:' + spec.idx, '')
			} else if (spec.type === 'form_actions') {
				put(wx, rowY, ' '.repeat(ww), C.ink, C.field, false)
				const subLbl = ' [Ctrl+S] ' + clip(safe(activeWidget.submitLabel || 'Submit'), max(6, ww - 28)) + ' '
				put(wx + 1, rowY, subLbl, C.mint, '12332f', true)
				link(wx + 1, rowY, cells(subLbl).length, 'widget:submit')
				const cancelX = wx + 1 + cells(subLbl).length + 2
				if (cancelX + 13 <= wx + ww) {
					put(cancelX, rowY, '[Esc] Dismiss', C.dim, C.field, false)
					link(cancelX, rowY, 13, 'widget:dismiss')
				}
			}
		}
		bottom = max(y, cardTop - (cardTop > y ? 1 : 0))
	}
	const transcript = []
	let focusThinkRange = null
	if (chat) {
		const fullHistory = s.history || []
		let lastClearIdx = -1
		for (let i = fullHistory.length - 1; i >= 0; i--) {
			if (fullHistory[i]?.kind === 'clear') { lastClearIdx = i; break }
		}
		const history = (!s.showAllHistory && lastClearIdx >= 0) ? fullHistory.slice(lastClearIdx + 1) : fullHistory
		const textW = max(8, w - inset * 2 - 3)
		for (const message of history) {
			const {kind} = message
			if (kind === 'clear') {
				if (transcript.length) transcript.push(null)
				let timeStr = ''
				if (typeof message.ts === 'number' && Number.isFinite(message.ts)) {
					try {
						const d = new Date(message.ts)
						timeStr = String(d.getHours()).padStart(2, '0') + ':' + String(d.getMinutes()).padStart(2, '0')
					} catch { /* ignore invalid ts */ }
				}
				const lbl = `🧹 ${safe(message.text || 'Screen cleared')}${timeStr ? ' · ' + timeStr : ''}`
				transcript.push({divider: lbl})
				continue
			}
			if (kind === 'tui_block') {
				if (transcript.length) transcript.push(null)
				const title = safe(message.text || 'Chart')
				const kindLbl = message.chartKind ? ` · ${safe(message.chartKind)}` : ''
				transcript.push({tag: '📊', fg: C.mint, line: `${title}${kindLbl}`, content: C.mint})
				const blockLines = Array.isArray(message.lines) && message.lines.length ? message.lines : ['(empty)']
				for (const bl of blockLines) {
					transcript.push({tag: '', fg: C.blue, line: clip(safe(bl), textW), content: C.ink})
				}
				continue
			}
			if (kind === 'tui_app') {
				if (transcript.length) transcript.push(null)
				const title = safe(message.text || 'App')
				const appId = message.id ? String(message.id) : ''
				const innerW = max(10, textW - 4)
				const appLines = Array.isArray(message.lines) && message.lines.length ? message.lines : ['(empty)']
				const titleText = clip(`🧩 ${title}`, max(4, innerW - 4))
				const fillLen = max(1, innerW - cells(titleText).length - 3)
				transcript.push({
					tag: '╭',
					fg: C.blue,
					line: `─ ${titleText} ${'─'.repeat(fillLen)}╮`,
					content: C.mint,
					hint: appId ? '[×]' : '',
					hitId: appId ? ('close_tui_widget:' + appId) : ''
				})
				for (const al of appLines) {
					const clipped = clip(safe(expandLiveTokens(al)), innerW)
					const pad = max(0, innerW - cells(clipped).length)
					transcript.push({
						tag: '│',
						fg: C.blue,
						line: ` ${clipped}${' '.repeat(pad)} │`,
						content: C.ink
					})
				}
				transcript.push({
					tag: '╰',
					fg: C.blue,
					line: `${'─'.repeat(innerW + 2)}╯`,
					content: C.blue
				})
				continue
			}
			if (kind === 'thinking') {
				if (transcript.length) transcript.push(null)
				const allLines = message.text
					? messageLines(message, textW)
					: (message.streaming ? ['Thinking…'] : [''])
				const expanded = Boolean(message.expanded)
				const hidden = max(0, allLines.length - 2)
				const shownLines = expanded || allLines.length <= 2
					? allLines
					: allLines.slice(0, 2)
				const hitId = message.id ? ('toggle_think:' + message.id) : ''
				const thinkStart = transcript.length
				for (let i = 0; i < shownLines.length; i++) {
					const isLast = i === shownLines.length - 1
					const hintText = expanded && allLines.length > 2 && (i === 0 || isLast)
						? '▾ collapse'
						: (!expanded && isLast && hidden > 0 ? `▸ +${hidden} lines` : '')
					transcript.push({
						tag: i === 0 ? '🧠' : '',
						fg: C.purple,
						line: shownLines[i],
						content: i === 0 ? C.dim : C.low,
						hint: hintText,
						hitId
					})
				}
				if (!layoutOnly && expanded && s.pendingFocusThinkId && message.id === s.pendingFocusThinkId) {
					focusThinkRange = {start: thinkStart, end: transcript.length}
				}
				continue
			}
			const [tag, fg, content] = ({
				user: ['❯', C.mint, C.ink],
				tool: ['⚙️', C.blue, C.dim],
				assistant: ['◆', C.mint, C.ink],
				watercooler: ['☕', C.gold, C.gold],
				error: ['!', C.red, C.red],
				info: ['·', C.purple, C.dim]
			})[kind] || ['·', C.low, C.dim]
			if (transcript.length && kind !== 'tool') transcript.push(null)
			if (kind === 'assistant') {
				const mdRows = markdownLinesCached(message, textW)
				for (const [i, runs] of mdRows.entries()) {
					transcript.push({tag: i ? '' : tag, fg, runs, content})
				}
				continue
			}
			const displayLines = kind === 'tool'
				? toolLinesCached(message, textW)
				: messageLines(message, textW)
			for (const [i, line] of displayLines.entries()) transcript.push({tag: i ? '' : tag, fg, line, content})
		}
		if (working) {
			transcript.push({tag: Array.from('⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏')[s.motion === false ? 0 : floor(t * 10) % 10], fg: C.mint, line: s.busyLabel || 'Working…', content: C.mint})
			transcript.push({bar: true})
		}
		if (transcript.length) transcript.push(null)
		const room = max(0, bottom - y)
		if (!layoutOnly && focusThinkRange && room > 0) {
			s.pendingFocusThinkId = ''
			const curScroll = max(0, min(s.scroll || 0, transcript.length - room))
			const curEnd = transcript.length - curScroll
			const curTop = max(0, curEnd - room)
			// If expanding a long thinking block pushed its start above the visible window,
			// scroll up so the user immediately sees the start (with `▾ collapse`) instead of
			// watching all +N lines disappear above the top edge.
			if (focusThinkRange.start < curTop || focusThinkRange.end > curEnd) {
				const targetEnd = min(transcript.length, focusThinkRange.start + room)
				s.scroll = max(0, transcript.length - targetEnd)
			}
		}
		const scroll = max(0, min(s.scroll || 0, transcript.length - room)), end = transcript.length - scroll
		if (!layoutOnly && s.scroll !== scroll) s.scroll = scroll
		const lines = transcript.slice(max(0, end - room), end)
		bottom -= lines.length
		lines.forEach((row, i) => {
			if (!row) return
			const rowY = bottom + i
			if (row.bar) {
				const barW = max(8, min(w - inset * 2 - 4, 34))
				putBar(inset + 3, rowY, barW)
				return
			}
			if (row.divider) {
				const spanW = max(8, w - inset * 2)
				const centerText = ` ${clip(row.divider, max(4, spanW - 6))} `
				const centerW = cells(centerText).length
				const sideW = max(1, floor((spanW - centerW) / 2))
				const rightW = max(0, spanW - sideW - centerW)
				put(inset, rowY, '─'.repeat(sideW), C.line)
				put(inset + sideW, rowY, centerText, C.gold)
				if (rightW > 0) put(inset + sideW + centerW, rowY, '─'.repeat(rightW), C.line)
				return
			}
			put(inset, rowY, row.tag, row.fg)
			if (row.runs) {
				let rx = inset + 3
				const maxX = inset + 3 + textW
				for (const run of row.runs) {
					if (rx >= maxX) break
					const chs = cells(run.text)
					if (!chs.length) continue
					const avail = maxX - rx
					const txt = chs.length > avail ? clip(run.text, avail) : run.text
					put(rx, rowY, txt, run.fg ?? row.content, run.bg, Boolean(run.bold))
					rx += min(avail, chs.length)
				}
			} else if (row.hint && textW >= cells(row.hint).length + 8) {
				const hW = cells(row.hint).length
				const lineMax = max(1, textW - hW - 2)
				put(inset + 3, rowY, clip(row.line, lineMax), row.content)
				put(w - inset - hW, rowY, row.hint, C.blue)
			} else {
				put(inset + 3, rowY, row.line, row.content)
			}
			if (row.hitId) link(inset, rowY, max(1, w - inset * 2), row.hitId)
		})
		if (scroll && h >= 14) right(0, '↑ ' + scroll + ' lines', C.gold)
	}
	if (!layoutOnly && s.motion !== false) {
		water(grid, w, y, bottom, t, working, transcript.length > 0 && bottom - y < 14)
		stars(grid, w, bottom, t)
	}
	// Floating TUI overlay widgets anchored strictly inside [y .. base - 1]
	// so they float cleanly above the chat/stars and NEVER push the prompt shelf down.
	if (!cfgMode && Array.isArray(s.floatingWidgets) && s.floatingWidgets.length > 0 && base - y >= 4 && w >= 24) {
		const overlayTop = y
		const overlayBottom = base
		const maxOverlayH = overlayBottom - overlayTop
		const maxBoxW = max(18, min(w - inset * 2, max(28, floor(w * 0.46))))
		const anchorStacks = new Map()
		const normPos = raw => {
			const k = String(raw || 'top-right').trim().toLowerCase().replace(/[_\s]+/g, '-')
			if (['top-left', 'top-middle', 'top-right', 'left-middle', 'right-middle', 'bottom-left', 'bottom-middle', 'bottom-right'].includes(k)) return k
			if (k === 'top-center' || k === 'top') return 'top-middle'
			if (k === 'bottom-center' || k === 'bottom') return 'bottom-middle'
			if (k === 'middle-right' || k === 'right') return 'right-middle'
			if (k === 'middle-left' || k === 'left') return 'left-middle'
			return 'top-right'
		}
		for (const fw of s.floatingWidgets) {
			if (!fw) continue
			const pos = normPos(fw.position)
			const wid = String(fw.id || '')
			const title = safe(fw.title || 'Widget')
			const rawLines = Array.isArray(fw.lines) && fw.lines.length ? fw.lines.map(l => safe(expandLiveTokens(l))) : ['(empty)']
			const longestLine = rawLines.reduce((acc, l) => max(acc, cells(l).length), 0)
			const titleCells = cells(title).length
			const naturalW = max(20, max(titleCells + 10, longestLine + 4))
			const requestedW = Number(fw.width) > 0 ? Number(fw.width) : naturalW
			const boxW = max(18, min(maxBoxW, requestedW))
			const innerW = max(8, boxW - 4)
			const maxBody = max(1, min(rawLines.length, maxOverlayH - 2))
			const boxH = maxBody + 2
			const stackOff = anchorStacks.get(pos) || 0
			let bx = inset
			if (pos.endsWith('-middle')) bx = max(inset, floor((w - boxW) / 2))
			else if (pos.endsWith('-right') || pos === 'right-middle') bx = max(inset, w - inset - boxW)
			let by = overlayTop
			if (pos.startsWith('top-')) {
				by = overlayTop + stackOff
			} else if (pos.startsWith('bottom-')) {
				by = overlayBottom - boxH - stackOff
			} else {
				by = floor((overlayTop + overlayBottom - boxH) / 2) + stackOff
			}
			if (by < overlayTop || by + boxH > overlayBottom) continue
			anchorStacks.set(pos, stackOff + boxH + 1)

			// Solid dark fill so underlying chat/water never bleeds through
			const blankRow = ' '.repeat(boxW)
			for (let r = 0; r < boxH; r++) put(bx, by + r, blankRow, C.ink, C.field)

			// Top border with title + clickable anchor-cycle [⌖] and close [×]
			const controlsW = wid ? 5 : 0
			const hdrTitle = clip(title, max(4, boxW - 5 - controlsW))
			const hdrFill = max(1, boxW - 4 - cells(hdrTitle).length - controlsW)
			put(bx, by, '╭─ ', C.blue, C.field)
			put(bx + 3, by, hdrTitle, C.mint, C.field, true)
			put(bx + 3 + cells(hdrTitle).length, by, ' ' + '─'.repeat(hdrFill), C.blue, C.field)
			if (wid) {
				const ctrlX = bx + boxW - 6
				put(ctrlX, by, '⌖', C.gold, C.field, true)
				link(ctrlX, by, 1, 'cycle_tui_widget_pos:' + wid)
				put(ctrlX + 1, by, ' ', C.blue, C.field)
				put(ctrlX + 2, by, '×', C.red, C.field, true)
				link(ctrlX + 2, by, 1, 'close_tui_widget:' + wid)
				put(ctrlX + 3, by, '─╮', C.blue, C.field)
			} else {
				put(bx + boxW - 1, by, '╮', C.blue, C.field)
			}

			// Body lines
			for (let r = 0; r < maxBody; r++) {
				const lineText = clip(rawLines[r] || '', innerW)
				put(bx, by + 1 + r, '│ ', C.blue, C.field)
				put(bx + 2, by + 1 + r, lineText, C.ink, C.field)
				put(bx + boxW - 2, by + 1 + r, ' │', C.blue, C.field)
			}

			// Bottom border with subtle position label when wide enough
			const posTag = ` ${pos} `
			if (boxW >= posTag.length + 6) {
				const leftDashes = max(1, boxW - 2 - posTag.length - 1)
				put(bx, by + boxH - 1, '╰' + '─'.repeat(leftDashes), C.blue, C.field)
				put(bx + 1 + leftDashes, by + boxH - 1, posTag, C.dim, C.field)
				put(bx + 1 + leftDashes + posTag.length, by + boxH - 1, '─╯', C.blue, C.field)
			} else {
				put(bx, by + boxH - 1, '╰' + '─'.repeat(boxW - 2) + '╯', C.blue, C.field)
			}
		}
	}
	if (shelf >= 4) {
		const header = shelf === 6 ? base + 1 : base
		const name = working && w >= 44 ? 'Hyperia · working' : 'Hyperia'
		put(inset, header, '◆ ' + name, C.mint, undefined, true)
		const shelfMailUnread = Math.max(0, Number(s.mail?.unread || 0))
		let mailReserve = 0
		if (shelfMailUnread > 0 && w >= 44) {
			const mailBadge = `✉ ${shelfMailUnread}`
			const bx = inset + 2 + name.length + 2
			put(bx, header, mailBadge, C.gold, undefined, true)
			link(bx, header, cells(mailBadge).length, 'check_mail')
			mailReserve = cells(mailBadge).length + 3
		}
		const prov = s.provider || 'ollama'
		const provName = prov === 'ollama'
			? (String(s.model || '').toLowerCase().endsWith('cloud')
				? (String(s.endpoint || '').includes('ollama.com') ? 'Ollama Cloud · Direct' : 'Cloud via Ollama')
				: 'Ollama · Local')
			: providerLabel(prov)
		const model = (!s.live ? 'Demo  ·  ' : '') + (['Checking…', 'Offline', 'Unconfigured'].includes(s.model) ? s.model : provName + (s.model ? ' / ' + s.model : ''))
		const clippedModel = clip(model, max(4, w - inset * 2 - name.length - mailReserve - 4))
		const modelLen = cells(clippedModel).length
		right(header, clippedModel, s.live ? C.mint : C.dim)
		if (s.live && modelLen > 0) link(w - inset - modelLen, header, modelLen, 'provider')
		if (shelf === 6) {
			rule(header + 1, chat || cfgMode ? '3e827a' : C.line)
			rule(inputY + 1)
		}
	}
	// The bottom Hyperia Ghost entry bar is ONLY for Ghost chat (and [Tab] from picker).
	// Menu/form modes and inline Ghost widgets render their own input boxes above and never hijack this box.
	const widgetOwnsInput = Boolean(chat && s.widget)
	const hint = widgetOwnsInput ? 'Respond in widget above · Esc dismiss'
		: chat ? 'Ask Hyperia… (/provider, /config, /help)'
			: cfgMode ? 'Click here to chat with Hyperia…'
				: 'Ask Hyperia about this tab…'
	const prompt = picker ? '[Tab]' : ''
	const avail = w - 2 * inset - 2 - prompt.length - (prompt ? 1 : 0)
	put(inset, inputY, '❯', (chat && !widgetOwnsInput) || picker ? C.mint : C.low, undefined, (chat && !widgetOwnsInput) || picker)
	if (picker || cfgMode) link(inset, inputY, w - inset * 2, 'chat')
	if (prompt) right(inputY, prompt, selected === 5 ? C.mint : C.blue)
	const focus = ((chat && !widgetOwnsInput) || (picker && selected === 5)) && !working
	const input = chat && !widgetOwnsInput ? safe(s.input || '') : ''
	const idx = cells(input.slice(0, s.cursor ?? input.length)).length
	const offset = max(0, idx - avail + 1)
	const content = cells(input).slice(offset, offset + avail).join('').replace(/\0/g, '')
	if (!input) put(inset + 4, inputY, clip(hint, max(0, avail - 2)), chat || picker ? C.dim : C.low)
	else put(inset + 2, inputY, content)
	if (focus) {
		const ch = cells(input)[idx] || ' '
		put(inset + 2 + idx - offset, inputY, ch, C.dark, C.mint)
	}
	const foot = w < 37
		? (picker ? '↑↓ pick   Tab ask' : cfgMode ? 'Enter save  Esc back' : edit ? 'Enter open  Esc back' : working ? 'Esc stop' : 'Enter send  Esc back')
		: picker ? '↑↓ select   Enter open   Tab ask'
			: s.mode === 'add_profile' ? (s.addProfile?.canDelete ? '↑↓/Tab field   Ctrl+S save   Ctrl+D delete   Esc back' : '↑↓/Tab field   Enter next/save   Ctrl+S save   Esc back')
				: s.mode === 'config' ? (s.config?.serviceEditId ? 'Enter save   Esc cancel' : '↑↓ move   Enter expand/edit   R refresh   Esc back')
					: s.mode === 'provider' ? (s.config?.providerStep !== 'models' ? '↑↓ provider   Enter open   D --danger   Esc back' : '↑↓ model   C config   L level   P/B pull·build   Enter save   Esc providers')
						: s.mode === 'model_settings' ? '↑↓ field   ←→/Enter cycle   S save   R reset   Esc back'
			: s.mode === 'hertz' ? 'M mint   R rotate   C copy token   E copy .env   B bind   U url   Esc back'
							: s.mode === 'services' ? (s.config?.serviceEditId ? 'Enter save   Esc cancel' : '↑↓ select   Enter/E edit   M mode   T token   R refresh   Esc back')
								: s.mode === 'monitor' ? 'R refresh   Esc / q back'
								: s.mode === 'toolbox' ? '↑↓ select   Enter launch app   X export MCP   R refresh   Esc / q back'
								: (s.mode === 'shell' || s.mode === 'agent') ? '↑↓/PgUp·Dn scroll   Ctrl+E edit   Enter open   Esc back'
									: edit ? '↑↓ choose   Enter open   Esc back'
								: working ? 'Esc interrupt'
									: widgetOwnsInput ? (
										s.widget?.kind === 'picker' ? '↑↓/1-9 select   Enter confirm   Esc dismiss'
											: s.widget?.kind === 'button' ? 'Enter/Y confirm   Esc dismiss'
												: s.widget?.kind === 'form' ? '↑↓/Tab field   Ctrl+S submit   Esc dismiss'
													: s.widget?.masked ? 'Masked input   Enter submit   Esc dismiss'
														: 'Enter submit   Esc dismiss'
									)
									: 'Enter send   !clear   F4 history   /config   Esc picker'
	const side = s.motion === false ? 'F2 effects off' : 'F2 effects on'
	const alignLabel = (edit || cfgMode) ? (centeredText ? 'F3 align: center' : 'F3 align: left') : ''
	let rightEdge = w - inset
	if (w >= foot.length + side.length + 2 * inset + 2) {
		rightEdge -= side.length
		put(rightEdge, help, side, C.low)
		link(rightEdge, help, side.length, 'motion')
	}
	if (alignLabel && rightEdge - alignLabel.length - 3 >= inset + foot.length) {
		rightEdge -= alignLabel.length + 3
		put(rightEdge, help, alignLabel, C.blue)
		link(rightEdge, help, alignLabel.length, 'align')
	}
	put(inset, help, clip(foot, max(0, rightEdge - inset - 1)), C.dim)
	return {grid, hits}
}
export function hitTest(state, w, h, x, y) {
	const hits = frame(state, w, h, 0, true).hits
	for (let i = hits.length - 1; i >= 0; i--) {
		const b = hits[i]
		if (b.y === y && x >= b.x && x < b.x + b.width) return b.id
	}
	return null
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
	let lastHits = []
	let lastCols = 0
	let lastRows = 0
	let lastMotion = true
	return {
		reset() { previous = []; lastHits = []; lastCols = 0; lastRows = 0 },
		hitAt(x, y, cols = lastCols, rows = lastRows) {
			if (!lastHits.length || cols !== lastCols || rows !== lastRows) return null
			for (let i = lastHits.length - 1; i >= 0; i--) {
				const b = lastHits[i]
				if (b.y === y && x >= b.x && x < b.x + b.width) return b.id
			}
			return null
		},
		hasLayout(cols, rows) {
			return lastCols === cols && lastRows === rows && previous.length > 0
		},
		plainScreen(cols, rows) {
			if (lastMotion || lastCols !== cols || lastRows !== rows || !previous.length) return null
			return previous
				.map(row =>
					Array.from(row, cell => (cell ? (cell[0] || '') : ' '))
						.join('')
						.replace(/\s+$/, '')
				)
				.join('\n')
				.replace(/\n+$/, '')
		},
		render(s, cols, rows, t = 0) {
			const {grid, hits} = frame(s, cols, rows, t)
			lastHits = hits
			lastCols = cols
			lastRows = rows
			lastMotion = s.motion !== false
			const full = previous.length !== grid.length || previous[0]?.length !== grid[0]?.length
			let out = full ? '\x1b[0m\x1b[2J\x1b[H' : ''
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
