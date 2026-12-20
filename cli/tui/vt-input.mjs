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
	'14~': 'f4',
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
	R: 'f3',
	S: 'f4'
}

const MAX_PENDING = 256

/**
 * Stateful VT/ANSI input decoder for xterm.js `term.onData(chunk)`.
 * Buffers incomplete ESC/CSI/SGR/bracketed-paste sequences and split UTF-16
 * surrogate pairs across chunks so a split `\x1b[200~` paste never leaks a
 * live Enter key.
 */
export function createVtDecoder() {
	let pending = ''

	function feed(chunk) {
		const events = []
		const data = pending + String(chunk ?? '')
		pending = ''
		let i = 0
		while (i < data.length) {
			const code = data.charCodeAt(i)

			// Escape sequence
			if (code === 0x1b) {
				if (i + 1 >= data.length) {
					// Lone ESC at end of chunk: emit immediately so Esc key stays snappy.
					events.push({type: 'key', ch: '', key: {name: 'escape'}})
					i++
					continue
				}
				const next = data[i + 1]
				// CSI: ESC [ ...
				if (next === '[') {
					const rest = data.slice(i)
					// SGR mouse: ESC [ < btn ; x ; y (M|m)
					if (data[i + 2] === '<') {
						const m = /^\x1b\[<(\d+);(\d+);(\d+)([Mm])/.exec(rest)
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
						if (/^\x1b\[<[0-9;]*$/.test(rest) && rest.length < MAX_PENDING) {
							pending = rest
							break
						}
					}
					const m = /^\x1b\[([0-9;]*[A-Za-z~])/.exec(rest)
					if (m) {
						const body = m[1]
						if (body === 'Z') {
							events.push({type: 'key', ch: '', key: {name: 'tab', shift: true}})
							i += m[0].length
							continue
						}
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
					// Incomplete CSI prefix (e.g. split `\x1b[20` + `0~`): buffer for next chunk.
					if (/^\x1b\[[0-9;<?]*$/.test(rest) && rest.length < MAX_PENDING) {
						pending = rest
						break
					}
					i += 2
					continue
				}
				// SS3: ESC O <letter>
				if (next === 'O') {
					if (i + 2 >= data.length) {
						pending = data.slice(i)
						break
					}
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

			// Split high surrogate at end of chunk: wait for low surrogate in next chunk.
			if (code >= 0xd800 && code <= 0xdbff && i + 1 >= data.length) {
				pending = data[i]
				break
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

	function reset() {
		pending = ''
	}

	return {feed, reset}
}

const sharedDecoder = createVtDecoder()

export function decodeVtInput(chunk) {
	return sharedDecoder.feed(chunk)
}
