// Pure VT/ANSI input decoder for xterm.js `term.onData(chunk)`.
// Turns raw terminal sequences (keys, SGR mouse, bracketed paste, UTF-8 text)
// into structured events for the shared TUI controller.

const CSI_MAP = {
	A: 'up',
	B: 'down',
	C: 'right',
	D: 'left',
	H: 'home',
	F: 'end',
	'1~': 'home',
	'3~': 'delete',
	'4~': 'end',
	'5~': 'pageup',
	'6~': 'pagedown',
	'12~': 'f2',
	'13~': 'f3',
	'200~': 'paste-start',
	'201~': 'paste-end'
}

const SS3_MAP = {
	A: 'up',
	B: 'down',
	C: 'right',
	D: 'left',
	H: 'home',
	F: 'end',
	Q: 'f2',
	R: 'f3'
}

export function decodeVtInput(chunk) {
	const events = []
	const data = String(chunk ?? '')
	let i = 0
	while (i < data.length) {
		const ch = data[i]
		const code = data.charCodeAt(i)

		// Escape sequence
		if (code === 0x1b) {
			if (i + 1 >= data.length) {
				events.push({type: 'key', ch: '', key: {name: 'escape'}})
				i++
				continue
			}
			const next = data[i + 1]
			// CSI: ESC [ ...
			if (next === '[') {
				// SGR mouse: ESC [ < btn ; x ; y (M|m)
				if (data[i + 2] === '<') {
					const m = /^\x1b\[<(\d+);(\d+);(\d+)([Mm])/.exec(data.slice(i))
					if (m) {
						events.push({
							type: 'mouse',
							button: Number(m[1]),
							x: Number(m[2]),
							y: Number(m[3]),
							press: m[4] === 'M'
						})
						i += m[0].length
						continue
					}
				}
				const m = /^\x1b\[([0-9;]*[A-Za-z~])/.exec(data.slice(i))
				if (m) {
					const body = m[1]
					if (body === 'Z') {
						events.push({type: 'key', ch: '', key: {name: 'tab', shift: true}})
						i += m[0].length
						continue
					}
					// Strip modifier prefix like "1;2A" -> "A" for simple nav keys
					const direct = CSI_MAP[body]
					if (direct) {
						events.push({type: 'key', ch: '', key: {name: direct}})
					} else {
						const tail = body.replace(/^\d+;\d+/, '')
						const mapped = CSI_MAP[tail]
						if (mapped) events.push({type: 'key', ch: '', key: {name: mapped}})
					}
					i += m[0].length
					continue
				}
				i += 2
				continue
			}
			// SS3: ESC O <letter> (xterm F2 = ESC O Q, Home/End = ESC O H / F)
			if (next === 'O' && i + 2 < data.length) {
				const mapped = SS3_MAP[data[i + 2]]
				if (mapped) events.push({type: 'key', ch: '', key: {name: mapped}})
				i += 3
				continue
			}
			// Bare Escape followed by another char: treat as escape key
			events.push({type: 'key', ch: '', key: {name: 'escape'}})
			i++
			continue
		}

		// Control characters
		if (code === 0x0d) {
			events.push({type: 'key', ch: '\r', key: {name: 'return'}})
			i++
			continue
		}
		if (code === 0x0a) {
			events.push({type: 'key', ch: '\n', key: {name: 'enter'}})
			i++
			continue
		}
		if (code === 0x09) {
			events.push({type: 'key', ch: '\t', key: {name: 'tab'}})
			i++
			continue
		}
		if (code === 0x7f || code === 0x08) {
			events.push({type: 'key', ch: '', key: {name: 'backspace'}})
			i++
			continue
		}
		if (code >= 0x01 && code <= 0x1a) {
			const letter = String.fromCharCode(code + 96)
			events.push({type: 'key', ch: '', key: {name: letter, ctrl: true}})
			i++
			continue
		}
		if (code < 0x20) {
			i++
			continue
		}

		// Printable Unicode (handle surrogate pairs safely)
		const cp = data.codePointAt(i)
		const step = cp > 0xffff ? 2 : 1
		const glyph = data.slice(i, i + step)
		events.push({type: 'key', ch: glyph, key: {name: glyph.toLowerCase()}})
		i += step
	}
	return events
}
