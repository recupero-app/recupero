// Checks that saving cannot overwrite or lose configuration: the JSON page
// after a change made elsewhere, and a file that cannot be read.
//
//   npm test   (in ui/; needs Node.js only)
'use strict';
const assert = require('assert');
const { test } = require('node:test');
const { loadUi, fileOf, memoryStorage, settle } = require('./helpers/ui.js');
const { openForms } = require('./helpers/forms.js');
const { Element } = require('./helpers/dom.js');

const saved = () => ({ schema_version: 4, timezone: 'Europe/Berlin' });
const brokenFile = [
	200,
	{
		exists: true,
		hash: 'hash-broken',
		text: '{ "timezone": ',
		instance: null,
		error: { message: 'EOF while parsing' },
		schema_version: 4,
	},
];

/* The JSON page for `file`, with the draft `storage` holds. */
async function openJson(file, storage, routes) {
	const ui = await loadUi({
		page: 'json',
		storage: storage,
		files: ['views.js'],
		routes: Object.assign({ 'GET /api/config': file, 'POST /api/validate': [200, { ok: true }] }, routes),
	});
	await ui.RC.loadConfig();
	const root = new Element('div');
	ui.RC.views.json(root);
	return Object.assign(ui, {
		area: root.querySelector('textarea'),
		root: root,
		async save() {
			root
				.querySelectorAll('button')
				.find((b) => b.textContent === 'save')
				.click();
			await settle();
			await settle();
		},
	});
}

async function draftFrom(storage, hash) {
	const ui = await loadUi({ storage: storage, routes: { 'GET /api/config': fileOf(saved(), hash) } });
	await ui.RC.loadConfig();
	ui.RC.config.instance.timezone = 'UTC';
	ui.RC.changed();
}

test('the JSON page saves with the hash its draft was started from', async () => {
	const storage = memoryStorage();
	await draftFrom(storage, 'hash-1');
	const ui = await openJson(fileOf(saved(), 'hash-2'), storage, {
		'PUT /api/config': [409, { current: { hash: 'hash-2', text: '{}' } }],
	});

	await ui.save();

	const put = ui.requests.find((r) => r.method === 'PUT');
	assert.strictEqual(put.body.base_hash, 'hash-1');
	assert.match(ui.root.textContent, /conflict/);
	assert.ok(storage.getItem('recupero-draft'));
});

test('an unreadable file is shown as text, not as an empty configuration', async () => {
	const storage = memoryStorage();
	await draftFrom(storage, 'hash-1');

	const ui = await openJson(brokenFile, storage);

	assert.strictEqual(ui.area.value, '{ "timezone": ');
	assert.strictEqual(ui.RC.config.broken.message, 'EOF while parsing');
});

test('repairing an unreadable file keeps the draft', async () => {
	const storage = memoryStorage();
	await draftFrom(storage, 'hash-1');
	const ui = await openJson(brokenFile, storage, { 'PUT /api/config': [200, { hash: 'hash-3' }] });
	ui.area.value = JSON.stringify(saved());

	await ui.save();

	const put = ui.requests.find((r) => r.method === 'PUT');
	assert.strictEqual(put.body.base_hash, 'hash-broken');
	assert.ok(storage.getItem('recupero-draft'));
});

test('with an unreadable file no form can be used', async () => {
	const ui = await openForms('planning', null, { routes: { 'GET /api/config': brokenFile } });

	const fields = ui.main.querySelectorAll('input, button');

	assert.ok(fields.length > 0);
	assert.ok(fields.every((el) => el.disabled));
});

test('with an unreadable file nothing becomes a draft', async () => {
	const ui = await loadUi({ routes: { 'GET /api/config': brokenFile } });
	await ui.RC.loadConfig();

	ui.RC.changed();

	assert.strictEqual(ui.storage.getItem('recupero-draft'), null);
	assert.strictEqual(ui.RC.config.dirty, false);
});

test('an empty installation is not an unreadable file', async () => {
	const ui = await loadUi({
		routes: {
			'GET /api/config': [
				200,
				{ exists: false, hash: null, text: null, instance: null, error: null, schema_version: 4 },
			],
		},
	});
	await ui.RC.loadConfig();

	assert.strictEqual(ui.RC.config.broken, null);
});

test('a settings page restored by the Back button is loaded again', async () => {
	const ui = await loadUi({ routes: { 'GET /api/config': fileOf(saved()) } });

	ui.window.fire('pageshow', { persisted: false });
	const afterLoad = ui.location.reloaded;
	ui.window.fire('pageshow', { persisted: true });

	assert.deepStrictEqual([afterLoad, ui.location.reloaded], [0, 1]);
});
