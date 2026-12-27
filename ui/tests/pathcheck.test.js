// The check of a new or changed task list or calendar path, with a stubbed
// connection test.
'use strict';
const assert = require('assert');
const { test } = require('node:test');
const { openForms } = require('./helpers/forms.js');
const { settle } = require('./helpers/ui.js');

const TASK_LISTS = 0;

const saved = () => ({
	schema_version: 4,
	timezone: 'UTC',
	accounts: [
		{
			type: 'caldav',
			id: 'home',
			url: 'https://dav.example.org/',
			username: 'alex',
			password: { secret_file: 'home' },
		},
	],
	task_sources: [{ id: 'todos', account: 'home', collection: '/dav/todos/' }],
});

const FOUND = {
	collections: [
		{ path: '/dav/todos/', tasks: true, events: false },
		{ path: '/dav/work/', tasks: false, events: true },
	],
};

async function add(answer, path) {
	const ui = await openForms('sources', saved(), { routes: { 'POST /api/caldav-test': answer } });
	ui.type(TASK_LISTS, 'id', 'more');
	ui.type(TASK_LISTS, 'account', 'home');
	ui.type(TASK_LISTS, 'path', path);
	ui.submit(TASK_LISTS);
	await settle();
	return ui;
}

const notes = (ui) => ui.main.querySelectorAll('.rc-path-note').map((note) => note.textContent);
const asked = (ui) => ui.requests.filter((r) => r.url === '/api/caldav-test').length;

test('unchanged entries cause no request', async () => {
	const ui = await openForms('sources', saved());

	assert.strictEqual(asked(ui), 0);
	assert.deepStrictEqual(notes(ui), []);
});

test('a path of the right kind passes without a note', async () => {
	const ui = await add([200, FOUND], '/dav/todos');

	assert.strictEqual(asked(ui), 1);
	assert.deepStrictEqual(notes(ui), ['']);
});

test('a path that is missing or holds no to-dos is warned about', async () => {
	for (const path of ['/dav/typo/', '/dav/work/']) {
		const ui = await add([200, FOUND], path);

		assert.deepStrictEqual(notes(ui), ['path_missing_tasks']);
		assert.strictEqual(ui.RC.config.dirty, true);
	}
});

test('a server that cannot be reached leaves a note, not an error', async () => {
	const ui = await add([200, { error: 'unreachable' }], '/dav/typo/');

	assert.deepStrictEqual(notes(ui), ['path_unchecked']);
	assert.strictEqual(ui.main.querySelectorAll('.rc-error').length, 0);
});
