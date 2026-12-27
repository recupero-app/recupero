// Checks how views.js splits the preview's days into week pages, without a
// browser: the first page starts today and runs to the end of its week, the
// others start on the user's first weekday; together they hold every day
// from today to the end of the horizon.
//
//   npm test   (in ui/; needs Node.js only)
'use strict';
const fs = require('fs');
const path = require('path');
const assert = require('assert');
const { test } = require('node:test');

global.window = global;
global.RC = {
	t: (k) => k,
	el() {
		return {};
	},
	onPage() {},
};
require('vm').runInThisContext(fs.readFileSync(path.join(__dirname, '..', 'site', 'assets', 'views.js'), 'utf8'), {
	filename: 'views.js',
});
const { weeksOf } = RC.views;

const MONDAY = 1;
const SUNDAY = 0;

test('from a Friday the first page runs to the end of the week, then whole weeks follow', () => {
	// Act: 2026-12-11 is a Friday.
	const weeks = weeksOf('2026-12-11', '2026-12-17', MONDAY);

	// Assert
	assert.deepStrictEqual(weeks, [
		['2026-12-11', '2026-12-12', '2026-12-13'],
		['2026-12-14', '2026-12-15', '2026-12-16', '2026-12-17', '2026-12-18', '2026-12-19', '2026-12-20'],
	]);
});

test('no day before the first is shown', () => {
	// Act: 2026-12-16 is a Wednesday.
	const weeks = weeksOf('2026-12-16', '2026-12-29', MONDAY);

	// Assert
	assert.strictEqual(weeks[0][0], '2026-12-16');
});

test("later pages start on Sunday where the user's week does", () => {
	// Act: 2026-12-09 is a Wednesday.
	const weeks = weeksOf('2026-12-09', '2026-12-17', SUNDAY);

	// Assert
	assert.deepStrictEqual(
		weeks.map((w) => w[0]),
		['2026-12-09', '2026-12-13'],
	);
});

test('a day that starts the week starts a whole first page', () => {
	// Act: 2026-12-14 is a Monday.
	const weeks = weeksOf('2026-12-14', '2026-12-20', MONDAY);

	// Assert
	assert.deepStrictEqual(weeks, [
		['2026-12-14', '2026-12-15', '2026-12-16', '2026-12-17', '2026-12-18', '2026-12-19', '2026-12-20'],
	]);
});

test('the last two days of a week take the next week onto the first page', () => {
	// Act: 2026-12-19 is a Saturday.
	const weeks = weeksOf('2026-12-19', '2027-01-01', MONDAY);

	// Assert
	assert.deepStrictEqual(
		weeks.map((w) => [w[0], w[w.length - 1]]),
		[
			['2026-12-19', '2026-12-27'],
			['2026-12-28', '2027-01-03'],
		],
	);
});

test('the last day of a week stays alone when nothing follows it', () => {
	// Act: 2026-12-20 is a Sunday.
	const weeks = weeksOf('2026-12-20', '2026-12-20', MONDAY);

	// Assert
	assert.deepStrictEqual(weeks, [['2026-12-20']]);
});

test('thirty days cross the month and the year in five pages', () => {
	// Act
	const weeks = weeksOf('2026-12-11', '2027-01-09', MONDAY);

	// Assert
	assert.strictEqual(weeks.length, 5);
	assert.deepStrictEqual([weeks[0][0], weeks[4][6]], ['2026-12-11', '2027-01-10']);
});

test('a failed delete of the temporary calendar shows the error and leaves the button usable', async () => {
	// Arrange
	const answers = [
		{ status: 502, data: { error: 'DELETE: HTTP 500' } },
		{ status: 204, data: null },
	];
	const calls = [];
	let click;
	const note = {};
	Object.assign(RC, {
		t: (key, values) => (values ? key + ': ' + values.message : key),
		el: () => note,
		button: (_text, onclick) => {
			click = onclick;
			return { disabled: false };
		},
		api: async (method, url) => {
			calls.push(method + ' ' + url);
			return answers.shift();
		},
		reason: (result) => result.data.error,
	});
	// views.js keeps `t` and `el` from when it was loaded: load it again.
	require('vm').runInThisContext(fs.readFileSync(path.join(__dirname, '..', 'site', 'assets', 'views.js'), 'utf8'), {
		filename: 'views.js',
	});
	const [button] = RC.views.discardCalendar('a1');

	// Act and assert: the failure.
	await click();
	assert.strictEqual(button.disabled, false);
	assert.strictEqual(note.textContent, 'preview_discard_failed: DELETE: HTTP 500');
	assert.strictEqual(note.className, 'rc-msg rc-error');

	// Act and assert: the second try.
	await click();
	assert.strictEqual(button.disabled, true);
	assert.strictEqual(note.textContent, 'preview_discarded');
	assert.deepStrictEqual(calls, ['DELETE /api/preview/a1', 'DELETE /api/preview/a1']);
});
