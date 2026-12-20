#!/usr/bin/env node
// Hyperia • Ghost. Dependency-free Node 22+ terminal client.
import {stdin, stdout} from 'node:process'
import {emitKeypressEvents} from 'node:readline'
import {pathToFileURL} from 'node:url'
import {controller as baseController, single} from './controller.mjs'
import {render, hitTest} from './screen.mjs'
import {launch, choices, sidecar, ensureSidecar} from './launch.mjs'

export function controller(opts = {}) {
	return baseController({
		sidecarOrigin: () => sidecar(),
		open: launch,
		options: choices,
		...opts
	})
}

export async function main(argv = process.argv.slice(2)) {
	const args = argv
	const allowed = ['--live', '--demo', '--still', '--chat', '--no-autostart']
	if (args.some(x => !allowed.includes(x))) {
		console.log('hyperia tui [--live|--demo] [--chat] [--still] [--no-autostart]\nConnects to the local Hyperia sidecar (or starts it if not running). Pass --demo for offline preview.')
		process.exitCode = args.includes('--help') || args.includes('-h') ? 0 : 1
		return
	}
	if (!stdin.isTTY || !stdout.isTTY) throw new Error('Run this in an interactive UTF-8 terminal.')
	const demoMode = args.includes('--demo')
	const liveMode = !demoMode
	if (liveMode) {
		await ensureSidecar(sidecar(), {autostart: !args.includes('--no-autostart')})
	}
	let dirty = true, quitting = false, tick, elapsed = 0, previous = performance.now(), restored = false
	let done
	const closed = new Promise(resolve => { done = resolve })
	const app = controller({
		live: liveMode, inlineConfig: liveMode, motion: !args.includes('--still'),
		onChange: () => { dirty = true }
	})
	if (args.includes('--chat')) await app.activate('chat')
	function restore() {
		if (restored) return
		restored = true
		clearInterval(tick)
		stdin.setRawMode(false)
		stdin.pause()
		stdout.write('\x1b[0m\x1b[?1006l\x1b[?1000l\x1b[?2004l\x1b[?25h\x1b[?1049l')
	}
	async function quit() {
		if (quitting) return
		quitting = true
		restore()
		await app.stop()
		process.exitCode = 0
		done()
	}
	function paint() {
		const now = performance.now()
		if (app.state.motion) elapsed += (now - previous) / 1000
		previous = now
		if (quitting || stdout.writableNeedDrain || (!dirty && !app.state.motion && !app.state.busy)) return
		dirty = false
		const frame = render(app.state, stdout.columns, stdout.rows, elapsed)
		if (frame) stdout.write(frame)
	}
	process.on('exit', restore)
	for (const sig of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.on(sig, quit)
	stdout.on('resize', () => { dirty = true })
	stdin.setRawMode(true)
	emitKeypressEvents(stdin, {escapeCodeTimeout: 65})
	let pointer = null
	stdin.on('keypress', (ch, k = {}) => {
		if (quitting) return
		if (k.ctrl && (k.name === 'c' || k.name === 'd')) return void quit()
		// readline reports the SGR mouse prefix, then digits, then M/m.
		if (k.code === '[<') { pointer = ''; return }
		if (pointer !== null) {
			if (ch && /^[0-9;]$/.test(ch) && pointer.length < 24) { pointer += ch; return }
			const [button, x, y] = pointer.split(';').map(Number)
			pointer = null
			if (ch === 'M' || ch === 'm') {
				if (ch === 'M' && button === 0 && x > 0 && y > 0) {
					app.activate(hitTest(app.state, stdout.columns, stdout.rows, x - 1, y - 1))
				}
				if (ch === 'M' && (button === 64 || button === 65)) {
					const isChat = app.state.mode === 'chat'
					app.key('', {name: button === 64 ? (isChat ? 'pageup' : 'up') : (isChat ? 'pagedown' : 'down')}, 3)
				}
				dirty = true
				return
			}
		}
		app.key(ch, k, Math.max(1, stdout.rows - 9))
		dirty = true
	})
	stdin.on('end', quit)
	stdin.resume()
	stdout.write('\x1b[?1049h\x1b[?25l\x1b[?2004h\x1b[?1000h\x1b[?1006h')
	paint()
	tick = setInterval(paint, 55)
	void app.connect()
	return closed
}
if (process.argv[1] && import.meta.url.endsWith('/ghost.mjs') && import.meta.url === pathToFileURL(process.argv[1]).href) {
	main().catch(error => {
		console.error(single(error.message))
		process.exitCode = 1
	})
}
