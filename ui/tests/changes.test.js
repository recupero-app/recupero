'use strict';
const test = require('node:test');
const assert = require('node:assert');
const { openForms } = require('./helpers/forms.js');

const saved = {
	accounts: [
		{
			type: 'caldav',
			id: 'home',
			url: 'https://dav.example.test',
			username: 'alex',
			password: { secret_file: 'home-password' },
		},
	],
	planning: { horizon_days: 14 },
};

async function edited(draft) {
	const ui = await openForms('planning', saved);
	const bar = ui.document.createElement('div');
	bar.setAttribute('id', 'rc-bar');
	ui.document.append(bar);
	draft(ui.RC.config.instance);
	ui.RC.changed();
	return Object.assign(ui, { bar: bar, items: () => bar.querySelectorAll('li') });
}
const edit = (instance) => {
	instance.planning.buffer_minutes = 20;
	instance.accounts = [
		{
			type: 'caldav',
			id: 'work',
			url: 'https://dav.other.test',
			username: 'kim',
			password: { secret_file: 'work-password' },
		},
	];
};

test('the list names a changed field, an added and a removed entry', async () => {
	const ui = await edited(edit);
	const changes = ui.RC.changes();
	assert.deepStrictEqual(
		changes.map((c) => c.where),
		['page_accounts › home', 'page_accounts › work', 'page_planning › Buffer minutes'],
	);
	assert.strictEqual(changes[2].to, '20');
	assert.strictEqual(ui.items().length, 3);
});

test('secret fields are listed without their values', async () => {
	const ui = await edited((i) => {
		i.accounts[0].password = { secret_file: 'other' };
	});
	assert.strictEqual(ui.RC.changes()[0].to, undefined);
	assert.doesNotMatch(ui.bar.textContent, /other|home-password/);
});

test('reverting one change leaves the others; the last one ends the draft', async () => {
	const ui = await edited(edit);
	ui.items()[0].querySelector('button').click();
	assert.deepStrictEqual(
		ui.RC.config.instance.accounts.map((a) => a.id),
		['home', 'work'],
	);
	assert.strictEqual(ui.RC.config.instance.planning.buffer_minutes, 20);
	assert.strictEqual(ui.location.reloaded, 1);
	ui.RC.changes().forEach((c) => c.revert());
	ui.RC.changes().forEach((c) => c.revert());
	assert.deepStrictEqual(ui.RC.changes(), []);

	const one = await edited((i) => {
		i.planning.buffer_minutes = 20;
	});
	one.items()[0].querySelector('button').click();
	assert.strictEqual(one.storage.getItem('recupero-draft'), null);
});

test('discarding asks first', async () => {
	const ui = await edited(edit);
	global.confirm = () => false;
	ui.RC.discard();
	assert.notStrictEqual(ui.storage.getItem('recupero-draft'), null);
});
