// Checks entry.js without a browser: a visit starts in the PWA area only
// once the setup is complete, and only its first page is redirected.
//
//   npm test   (in ui/; needs Node.js only)
'use strict';
const fs = require('fs');
const path = require('path');
const assert = require('assert');
const { test } = require('node:test');

global.window = {};
require('vm').runInThisContext(fs.readFileSync(path.join(__dirname, '..', 'site', 'assets', 'entry.js'), 'utf8'), {
	filename: 'entry.js',
});
const entry = window.RecuperoEntry;

function memoryStorage() {
	const store = {};
	return {
		getItem: (k) => (k in store ? store[k] : null),
		setItem: (k, v) => {
			store[k] = String(v);
		},
		removeItem: (k) => {
			delete store[k];
		},
	};
}

const complete = () => ({
	accounts: [{ id: 'home' }],
	task_sources: [{ id: 'todo' }],
	calendars: [{ id: 'main', role: 'target' }],
});
const missing = (instance) => {
	const step = entry.missingStep({ instance: instance });
	return step ? step.id : null;
};

test('an account, a task list and a target calendar complete the setup', () => {
	assert.strictEqual(missing(complete()), null);
});

[
	['account', { accounts: [] }],
	['account', { accounts: {} }],
	['task_list', { task_sources: [] }],
	['target', { calendars: [] }],
	['target', { calendars: [{ id: 'main', role: 'busy' }] }],
].forEach(([step, part]) => {
	test(`${JSON.stringify(part)} leaves the step ${step}`, () => {
		assert.strictEqual(missing(Object.assign(complete(), part)), step);
	});
});

test('without a saved configuration the first step is the account', () => {
	assert.deepStrictEqual(
		[null, {}, { instance: null }].map((file) => entry.missingStep(file).id),
		['account', 'account', 'account'],
	);
});

test('contexts are marked when set, and not required', () => {
	const done = (instance) => entry.setupSteps({ instance: instance }).find((s) => s.id === 'contexts').done;

	assert.deepStrictEqual([done(complete()), done({ planning: { contexts: [{ id: 'work' }] } })], [false, true]);
});

test('only the first page of a visit is the first, until the visit restarts', () => {
	const storage = memoryStorage();

	const first = entry.firstPage(storage);
	const second = entry.firstPage(storage);
	entry.restart(storage);
	const afterLogin = entry.firstPage(storage);

	assert.deepStrictEqual([first, second, afterLogin], [true, false, true]);
});
