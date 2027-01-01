'use strict';
// The browser's zone, so that the instance's zone differs from it in some tests.
process.env.TZ = 'Europe/Berlin';
const test = require('node:test');
const assert = require('node:assert');
const { loadUi, fileOf } = require('./helpers/ui.js');

const BERLIN = 'Europe/Berlin';
const load = (timezone) =>
	loadUi({ routes: { 'GET /api/config': fileOf({ schema_version: 4, timezone: timezone || BERLIN }) } }).then(
		async (ui) => {
			await ui.RC.loadConfig();
			return ui.RC;
		},
	);

test('a date has the month as a word and no time', async () => {
	const RC = await load();
	assert.strictEqual(RC.dates.date('2026-12-05'), '5 Dec 2026');
	assert.strictEqual(RC.dates.date('2026-12-05T23:30:00Z'), '6 Dec 2026');
});

test('a time has no seconds and is that of the instance', async () => {
	const RC = await load();
	assert.strictEqual(RC.dates.clock('2026-12-25T16:00:30Z'), '17:00');
	assert.strictEqual(RC.time('2026-12-25T16:00:30Z'), '25 Dec 2026, 17:00');
	assert.strictEqual(RC.time(null), 'never');
	assert.strictEqual(RC.time('soon'), 'soon');
});

test('a range on one day names the day once', async () => {
	const RC = await load();
	assert.strictEqual(RC.dates.range('2026-12-25T16:00:00Z', '2026-12-25T17:30:00Z'), '25 Dec 2026, 17:00–18:30');
});

test('a range over midnight names both days', async () => {
	const RC = await load();
	assert.strictEqual(
		RC.dates.range('2026-12-25T22:00:00Z', '2026-12-26T00:00:00Z'),
		'25 Dec 2026, 23:00 – 26 Dec 2026, 01:00',
	);
});

test('an all-day event says so instead of midnight to midnight', async () => {
	const RC = await load();
	const day = ['2026-12-24T23:00:00Z', '2026-12-25T23:00:00Z'];
	assert.strictEqual(RC.dates.span(...day), 'all_day');
	assert.strictEqual(RC.dates.range(...day), '25 Dec 2026, all_day');
	assert.strictEqual(RC.dates.range(day[0], '2026-12-27T23:00:00Z'), '25 Dec 2026 – 27 Dec 2026, all_day');
});

test("a zone that differs from the browser's is named", async () => {
	const RC = await load('America/New_York');
	assert.strictEqual(RC.time('2026-12-25T16:00:00Z'), '25 Dec 2026, 11:00 GMT-5');
	assert.strictEqual(RC.dates.range('2026-12-25T16:00:00Z', '2026-12-25T17:00:00Z'), '25 Dec 2026, 11:00–12:00 GMT-5');
	assert.strictEqual(RC.dates.zoneName('2026-12-25T16:00:00Z', BERLIN), '');
});

test('a date is a time element with the value as written', async () => {
	const RC = await load();
	const node = RC.timeEl('2026-12-25T16:00:00Z');
	assert.strictEqual(node.getAttribute('datetime'), '2026-12-25T16:00:00Z');
	assert.strictEqual(node.textContent, '25 Dec 2026, 17:00');
});
