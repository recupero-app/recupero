// Checks the list and object bindings of configui.js on the Planning page:
// what a form and the buttons of its list write into the draft.
//
//   npm test   (in ui/; needs Node.js only)
'use strict';
const assert = require('assert');
const { test } = require('node:test');
const { openForms } = require('./helpers/forms.js');

const OBJECT = 0;
const LIST = 1;

const saved = () => ({
	schema_version: 4,
	timezone: 'UTC',
	planning: {
		horizon_days: 14,
		rhythms: [
			{ id: 'short', work_minutes: 25, break_minutes: 5 },
			{ id: 'long', work_minutes: 90, break_minutes: 20 },
		],
	},
});

const rhythmIds = (RC) => RC.config.instance.planning.rhythms.map((r) => r.id);

test('looking at a page changes nothing', async () => {
	const ui = await openForms('planning', saved());

	assert.deepStrictEqual(ui.RC.config.instance, saved());
	assert.strictEqual(ui.RC.config.dirty, false);
});

test('a changed field of an object is applied as typed', async () => {
	const ui = await openForms('planning', saved());

	ui.type(OBJECT, 'horizon_days', '21');

	assert.strictEqual(ui.RC.config.instance.planning.horizon_days, 21);
	assert.strictEqual(ui.RC.config.dirty, true);
});

test('an invalid field of an object is not applied', async () => {
	const ui = await openForms('planning', saved());

	ui.type(OBJECT, 'horizon_days', '200');

	assert.strictEqual(ui.RC.config.instance.planning.horizon_days, 14);
	assert.strictEqual(ui.input(OBJECT, 'horizon_days').getAttribute('aria-invalid'), 'true');
});

test('the form adds an entry to the list', async () => {
	const ui = await openForms('planning', saved());
	ui.type(LIST, 'id', 'deep');
	ui.type(LIST, 'work_minutes', '50');
	ui.type(LIST, 'break_minutes', '10');

	ui.submit(LIST);

	assert.deepStrictEqual(ui.RC.config.instance.planning.rhythms[2], {
		id: 'deep',
		work_minutes: 50,
		break_minutes: 10,
	});
	assert.strictEqual(ui.rows(LIST).length, 3);
});

test('an edited entry replaces the old one in its place', async () => {
	const ui = await openForms('planning', saved());
	ui.act(LIST, 0, 'edit');
	ui.type(LIST, 'work_minutes', '30');

	ui.submit(LIST);

	assert.deepStrictEqual(rhythmIds(ui.RC), ['short', 'long']);
	assert.strictEqual(ui.RC.config.instance.planning.rhythms[0].work_minutes, 30);
});

test('a second entry with the same ID is refused', async () => {
	const ui = await openForms('planning', saved());
	ui.type(LIST, 'id', 'long');
	ui.type(LIST, 'work_minutes', '50');
	ui.type(LIST, 'break_minutes', '10');

	ui.submit(LIST);

	assert.deepStrictEqual(rhythmIds(ui.RC), ['short', 'long']);
	assert.strictEqual(ui.RC.config.dirty, false);
});

test('remove takes the entry out of the list', async () => {
	const ui = await openForms('planning', saved());

	ui.act(LIST, 0, 'remove');

	assert.deepStrictEqual(rhythmIds(ui.RC), ['long']);
	assert.strictEqual(ui.rows(LIST).length, 1);
});

test('an entry can be removed after a setting beside the list changed', async () => {
	const ui = await openForms('planning', saved());
	ui.type(OBJECT, 'horizon_days', '21');

	ui.act(LIST, 0, 'remove');

	assert.deepStrictEqual(rhythmIds(ui.RC), ['long']);
	assert.strictEqual(ui.RC.config.instance.planning.horizon_days, 21);
});

test('an entry can be edited after a setting beside the list changed', async () => {
	const ui = await openForms('planning', saved());
	ui.type(OBJECT, 'horizon_days', '21');
	ui.act(LIST, 1, 'edit');
	ui.type(LIST, 'work_minutes', '60');

	ui.submit(LIST);

	assert.deepStrictEqual(rhythmIds(ui.RC), ['short', 'long']);
	assert.strictEqual(ui.RC.config.instance.planning.rhythms[1].work_minutes, 60);
});

test('an invalid field holds back Save, not the other changes of its section', async () => {
	const ui = await openForms('planning', { planning: { horizon_days: 14 } });
	const bar = ui.document.createElement('div');
	bar.setAttribute('id', 'rc-bar');
	ui.document.append(bar);
	const save = () => bar.querySelector('[id="rc-save"]');

	ui.type(0, 'horizon_days', '999');
	ui.type(0, 'buffer_minutes', '20');
	assert.strictEqual(ui.RC.config.instance.planning.buffer_minutes, 20);
	assert.strictEqual(ui.RC.config.instance.planning.horizon_days, 14);
	assert.strictEqual(save().disabled, true);
	assert.deepStrictEqual(ui.RC.configui.invalid(), ['page_planning › Horizon days']);
	assert.match(bar.textContent, /save_blocked/);
	// Leaving the page keeps the valid change.
	assert.strictEqual(JSON.parse(ui.storage.getItem('recupero-draft')).instance.planning.buffer_minutes, 20);

	ui.type(0, 'horizon_days', '30');
	assert.strictEqual(save().disabled, false);
	assert.strictEqual(ui.RC.config.instance.planning.horizon_days, 30);
});
