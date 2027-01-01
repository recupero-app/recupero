// Checks api.js without a browser: loading the configuration, the draft,
// saving with its conflicts and refusals, and an expired session.
//
//   npm test   (in ui/; needs Node.js only)
'use strict';
const assert = require('assert');
const { test } = require('node:test');
const { loadUi, fileOf, memoryStorage, settle } = require('./helpers/ui.js');
const { Element } = require('./helpers/dom.js');

const saved = () => ({ schema_version: 4, timezone: 'Europe/Berlin' });

async function open(routes, storage) {
	const ui = await loadUi({ storage: storage, routes: Object.assign({ 'GET /api/config': fileOf(saved()) }, routes) });
	await ui.RC.loadConfig();
	return ui;
}

const draftOf = (storage) => JSON.parse(storage.getItem('recupero-draft'));
const button = (root, text) => root.querySelectorAll('button').find((b) => b.textContent === text);

test('without a draft the saved file is edited', async () => {
	const { RC } = await open();

	assert.deepStrictEqual(RC.config.instance, saved());
	assert.strictEqual(RC.config.base, 'hash-1');
	assert.strictEqual(RC.config.dirty, false);
});

test('a change starts a draft, which the next page continues', async () => {
	const storage = memoryStorage();
	const first = await open({}, storage);
	first.RC.config.instance.timezone = 'UTC';
	first.RC.changed();

	const next = await open({ 'GET /api/config': fileOf(saved(), 'hash-2') }, storage);

	assert.strictEqual(next.RC.config.instance.timezone, 'UTC');
	assert.strictEqual(next.RC.config.base, 'hash-1');
	assert.strictEqual(next.RC.config.dirty, true);
});

test('discarding removes the draft and loads the page again', async () => {
	const { RC, storage, location } = await open();
	RC.changed();

	RC.discard();

	assert.strictEqual(storage.getItem('recupero-draft'), null);
	assert.strictEqual(location.reloaded, 1);
});

test('saving sends the draft with its base and removes it', async () => {
	const { RC, storage, requests } = await open({ 'PUT /api/config': [200, { hash: 'hash-2' }] });
	RC.config.instance.timezone = 'UTC';
	RC.changed();

	const ok = await RC.save(new Element('div'));

	const put = requests.find((r) => r.method === 'PUT');
	assert.strictEqual(ok, true);
	assert.deepStrictEqual(put.body, { instance: { schema_version: 4, timezone: 'UTC' }, base_hash: 'hash-1' });
	assert.strictEqual(put.headers['X-CSRF-Token'], 'token');
	assert.strictEqual(storage.getItem('recupero-draft'), null);
	assert.strictEqual(RC.config.base, 'hash-2');
	assert.strictEqual(RC.config.dirty, false);
});

test('a conflict keeps the draft and can be overwritten', async () => {
	const current = { hash: 'hash-9', text: '{}' };
	const { RC, storage, requests } = await open({
		'PUT /api/config': (body) => (body.force ? [200, { hash: 'hash-10' }] : [409, { current: current }]),
	});
	RC.changed();
	const target = new Element('div');

	const ok = await RC.save(target);

	assert.strictEqual(ok, false);
	assert.strictEqual(draftOf(storage).base, 'hash-1');
	assert.match(target.textContent, /conflict/);

	button(target, 'overwrite').click();
	await settle();

	const put = requests.filter((r) => r.method === 'PUT').pop();
	assert.deepStrictEqual([put.body.force, put.body.base_hash], [true, 'hash-9']);
	assert.strictEqual(storage.getItem('recupero-draft'), null);
});

test('a refused save names the place and keeps the draft', async () => {
	const { RC, storage } = await open({ 'PUT /api/config': [422, { path: '/timezone', error: 'unknown' }] });
	RC.changed();
	RC.texts = { invalid_at: '{path}: {message}' };
	const target = new Element('div');

	const ok = await RC.save(target);

	assert.strictEqual(ok, false);
	assert.strictEqual(target.textContent, '/timezone: unknown');
	assert.ok(draftOf(storage));
});

test('an expired session leads to the login, and the draft stays', async () => {
	const { RC, storage, location } = await open({ 'PUT /api/config': [401, { error: 'login' }] });
	RC.changed();

	await RC.save(new Element('div'));

	assert.strictEqual(location.href, '?page=login');
	assert.ok(draftOf(storage));
});
