// Checks where a visit starts while the setup is not complete, and what the
// Status page then shows.
//
//   npm test   (in ui/; needs Node.js only)
'use strict';
const assert = require('assert');
const { test } = require('node:test');
const { loadUi, fileOf, settle } = require('./helpers/ui.js');
const { Element } = require('./helpers/dom.js');

const account = { schema_version: 4, timezone: 'UTC', accounts: [{ id: 'home' }] };
const complete = Object.assign(
	{ task_sources: [{ id: 'todo' }], calendars: [{ id: 'main', role: 'target' }] },
	account,
);

const visit = (instance) => loadUi({ files: ['views.js'], routes: { 'GET /api/config': fileOf(instance) } });

async function status(ui) {
	const root = new Element('div');
	await ui.RC.views.status(root);
	await settle();
	return root;
}

test('with only an account saved, the first visit shows Status with the steps', async () => {
	const ui = await visit(account);

	const root = await status(ui);

	assert.strictEqual(ui.location.href, '');
	assert.deepStrictEqual(
		root.querySelectorAll('li').map((li) => li.textContent),
		['setup_account – setup_done', 'setup_task_list', 'setup_target', 'setup_contexts – setup_optional'],
	);
	assert.deepStrictEqual(
		root.querySelectorAll('a').map((a) => a.getAttribute('href')),
		['?page=accounts', '?page=sources', '?page=sources', '?page=contexts'],
	);
});

test('once the setup is complete, a visit starts in the task area', async () => {
	// The redirect leaves the page, so the scripts do not finish.
	visit(complete);
	await settle();
	await settle();

	assert.strictEqual(window.location.href, 'pwa/');
});

test('the next step is named with a link, and not once set up', async () => {
	const ui = await visit(account);
	await ui.RC.loadConfig();

	const hint = ui.RC.setupHint();
	ui.RC.config.file.instance = complete;

	assert.strictEqual(hint.querySelector('a').getAttribute('href'), '?page=sources');
	assert.strictEqual(ui.RC.setupHint(), null);
});

test('Status names the blocks that are kept', async () => {
	const kept = [
		{ reason: 'unread_task_list', id: 'todo', count: 2 },
		{ reason: 'unread_task_list', count: 1 },
		{ reason: 'unreadable', id: 'main', count: 3 },
	];
	const ui = await loadUi({
		files: ['views.js'],
		routes: {
			'GET /api/config': fileOf(account),
			'GET /api/status': [200, { config: { state: 'active' } }],
			'GET /api/plan': [
				200,
				{
					timezone: 'UTC',
					horizon_end: new Date(Date.now() + 864e5).toISOString(),
					blocks: [],
					busy: [],
					tasks: [],
					conflicts: [],
					kept,
				},
			],
		},
	});

	const root = await status(ui);

	const said = root
		.querySelectorAll('p')
		.map((p) => p.textContent)
		.filter((text) => text.includes('kept'));
	assert.strictEqual(said.length, 3, said.join('\n'));
});
