// Checks entry.js without a browser: a visit starts in the PWA area only
// once an account is saved, and only its first page is redirected.
//
//   npm test   (in ui/; needs Node.js only)
'use strict';
const fs = require('fs');
const path = require('path');
const assert = require('assert');
const { test } = require('node:test');

global.window = {};
require('vm').runInThisContext(fs.readFileSync(path.join(__dirname, '..', 'site', 'assets', 'entry.js'), 'utf8'), { filename: 'entry.js' });
const entry = window.RecuperoEntry;

function memoryStorage() {
	const store = {};
	return {
		getItem: (k) => (k in store ? store[k] : null),
		setItem: (k, v) => { store[k] = String(v); },
		removeItem: (k) => { delete store[k]; },
	};
}

test('an account in the saved configuration counts, a missing one does not', () => {
	assert.strictEqual(entry.hasAccount({ instance: { accounts: [{ id: 'home' }] } }), true);
	[null, {}, { instance: null }, { instance: {} }, { instance: { accounts: [] } }, { instance: { accounts: {} } }].forEach((file) => {
		assert.strictEqual(entry.hasAccount(file), false, JSON.stringify(file));
	});
});

test('only the first page of a visit is the first, until the visit restarts', () => {
	const storage = memoryStorage();

	const first = entry.firstPage(storage);
	const second = entry.firstPage(storage);
	entry.restart(storage);
	const afterLogin = entry.firstPage(storage);

	assert.deepStrictEqual([first, second, afterLogin], [true, false, true]);
});
