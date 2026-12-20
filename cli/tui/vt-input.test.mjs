import test from 'node:test'
import assert from 'node:assert/strict'
import {decodeVtInput} from './vt-input.mjs'

test('decodeVtInput parses navigation, F2, ctrl, and printable Unicode', () => {
	assert.deepEqual(decodeVtInput('\x1b[A\x1b[B\x1bOQ\x1b[5~\x1b[6~\x1b[Z'), [
		{type: 'key', ch: '', key: {name: 'up'}},
		{type: 'key', ch: '', key: {name: 'down'}},
		{type: 'key', ch: '', key: {name: 'f2'}},
		{type: 'key', ch: '', key: {name: 'pageup'}},
		{type: 'key', ch: '', key: {name: 'pagedown'}},
		{type: 'key', ch: '', key: {name: 'tab', shift: true}}
	])
	assert.deepEqual(decodeVtInput('\x01\x05\x15\x7f\r\t\x1b'), [
		{type: 'key', ch: '', key: {name: 'a', ctrl: true}},
		{type: 'key', ch: '', key: {name: 'e', ctrl: true}},
		{type: 'key', ch: '', key: {name: 'u', ctrl: true}},
		{type: 'key', ch: '', key: {name: 'backspace'}},
		{type: 'key', ch: '\r', key: {name: 'return'}},
		{type: 'key', ch: '\t', key: {name: 'tab'}},
		{type: 'key', ch: '', key: {name: 'escape'}}
	])
	assert.deepEqual(decodeVtInput('hi🐋'), [
		{type: 'key', ch: 'h', key: {name: 'h'}},
		{type: 'key', ch: 'i', key: {name: 'i'}},
		{type: 'key', ch: '🐋', key: {name: '🐋'}}
	])
})

test('decodeVtInput parses SGR mouse clicks, wheel, and bracketed paste', () => {
	assert.deepEqual(decodeVtInput('\x1b[<0;12;4M\x1b[<0;12;4m\x1b[<64;5;5M'), [
		{type: 'mouse', button: 0, x: 12, y: 4, press: true},
		{type: 'mouse', button: 0, x: 12, y: 4, press: false},
		{type: 'mouse', button: 64, x: 5, y: 5, press: true}
	])
	assert.deepEqual(decodeVtInput('\x1b[200~ab\x1b[201~'), [
		{type: 'key', ch: '', key: {name: 'paste-start'}},
		{type: 'key', ch: 'a', key: {name: 'a'}},
		{type: 'key', ch: 'b', key: {name: 'b'}},
		{type: 'key', ch: '', key: {name: 'paste-end'}}
	])
})
