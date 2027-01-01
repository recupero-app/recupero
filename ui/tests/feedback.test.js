'use strict';
const test = require('node:test');
const assert = require('node:assert');
const { loadUi, fileOf, settle } = require('./helpers/ui.js');
const { Element } = require('./helpers/dom.js');

const offline = () => {
	throw new TypeError('Failed to fetch');
};

async function show(name, options) {
	const ui = await loadUi(Object.assign({ page: name, files: ['configui.js', 'views.js'] }, options));
	const main = ui.document.createElement('main');
	main.setAttribute('id', 'main');
	const node = ui.document.createElement('div');
	node.setAttribute('data-rc-view', name);
	const bar = ui.document.createElement('div');
	bar.setAttribute('id', 'rc-bar');
	main.append(node);
	ui.document.append(bar, main);
	ui.document.fire('mdp:rendered', { detail: { region: 'main' } });
	await settle();
	await settle();
	return Object.assign(ui, { view: node, bar: bar });
}
const button = (node, text) => node.querySelectorAll('button').find((b) => b.textContent === text);

test('an offline save says that it was not saved, not that it is invalid', async () => {
	const ui = await loadUi({ routes: { 'GET /api/config': fileOf({ schema_version: 4 }), 'PUT /api/config': offline } });
	const out = new Element('div');
	assert.strictEqual(await ui.RC.save(out), false);
	assert.strictEqual(out.textContent, 'not_saved');
	assert.strictEqual(ui.RC.reason({ status: 0, data: null }), 'fail_offline');
});

test('a 500 while loading shows an error with a way to try again', async () => {
	let fail = true;
	const ui = await show('history', {
		routes: { 'GET /api/config': fileOf({}), 'GET /api/backups': () => (fail ? [500, { error: 'boom' }] : [200, []]) },
	});
	assert.match(ui.view.textContent, /^not_loaded/);
	fail = false;
	button(ui.view, 'try_again').click();
	await settle();
	assert.strictEqual(ui.view.textContent, 'history_empty');
});

test('a failed load of the configuration is shown, not a login page', async () => {
	const ui = await show('history', { routes: { 'GET /api/session': [500, null], 'GET /api/config': [500, null] } });
	assert.strictEqual(ui.location.href, '');
	assert.match(ui.bar.textContent, /not_loaded/);
	assert.ok(button(ui.bar, 'try_again'));
});

test('a rejected path leads to its page, entry and field', async () => {
	const instance = { planning: { rhythms: [{ id: 'focus', work_minutes: 1 }] } };
	const ui = await loadUi({
		files: ['configui.js'],
		routes: {
			'GET /api/config': fileOf(instance),
			'PUT /api/config': [422, { path: 'planning.rhythms[0].work_minutes', error: 'too short' }],
		},
	});
	const out = new Element('div');
	await ui.RC.save(out);
	const link = out.querySelector('a');
	assert.strictEqual(link.getAttribute('href'), '?page=planning');
	assert.strictEqual(link.textContent, 'page_planning › focus › Work minutes');
	const locate = ui.RC.configui.locate;
	assert.deepStrictEqual(locate('planning.travel.places[1].minutes', {}).parts, ['page_travel', '#2', 'Minutes']);
	assert.strictEqual(locate('timezone', {}).page, 'sync');
	assert.strictEqual(locate('schema_version', {}), null);
});

test('a second click on Save while it runs sends nothing', async () => {
	const ui = await loadUi({
		page: 'planning',
		routes: { 'GET /api/config': fileOf({}), 'PUT /api/config': [200, { hash: 'hash-2' }] },
	});
	const bar = ui.document.createElement('div');
	bar.setAttribute('id', 'rc-bar');
	ui.document.append(bar);
	ui.RC.changed();
	const save = button(bar, 'save_file');
	save.click();
	save.click();
	await settle();
	await settle();
	assert.strictEqual(ui.requests.filter((r) => r.method === 'PUT').length, 1);
	assert.strictEqual(bar.textContent, 'saved');
});

test("a server error keeps the server's own message", async () => {
	const ui = await loadUi({});
	assert.strictEqual(
		ui.RC.reason({ status: 503, data: { error: 'the worker has not reported yet' } }),
		'fail_server_detail',
	);
	assert.strictEqual(ui.RC.reason({ status: 500, data: null }), 'fail_server');
	ui.RC.texts.fail_server_detail = '{message} ({status})';
	assert.strictEqual(
		ui.RC.reason({ status: 502, data: { error: 'the worker cannot be reached' } }),
		'the worker cannot be reached (502)',
	);
});
