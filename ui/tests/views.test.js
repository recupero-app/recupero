// Checks the hour range of the week grid in views.js without a browser: it
// holds the context windows of the days shown as well as their entries.
//
//   npm test   (in ui/; needs Node.js only)
'use strict';
const fs = require('fs');
const path = require('path');
const assert = require('assert');
const { test } = require('node:test');

global.window = global;
global.RC = { t: (k) => k, el() { return {}; }, onPage() {} };
require('vm').runInThisContext(fs.readFileSync(path.join(__dirname, '..', 'site', 'assets', 'views.js'), 'utf8'), { filename: 'views.js' });
const { contextWindows, hourRange } = RC.views;

const hhmm = (h, m = 0) => h * 60 + m;
// 2026-12-07 is a Monday.
const MON = '2026-12-07';
const TUE = '2026-12-08';
const SAT = '2026-12-12';

const dailywork = {
	planning: {
		contexts: [{
			id: 'dailywork',
			hours: {
				mon: { windows: [{ start: '08:00', end: '18:30' }, { start: '20:00', end: '22:00' }], max_minutes: 600 },
				tue: { windows: [{ start: '08:00', end: '16:30' }], max_minutes: 480 },
			},
		}],
	},
};

test('the range holds early and late windows of the days shown', () => {
	// Arrange
	const entries = [[hhmm(9), hhmm(10)], [hhmm(14), hhmm(16, 30)]];

	// Act
	const range = hourRange(entries.concat(contextWindows(dailywork, [MON, TUE])));

	// Assert
	assert.deepStrictEqual(range, [8, 22]);
});

test('windows of days not shown do not widen the range', () => {
	// Arrange
	const entries = [[hhmm(9), hhmm(10)]];

	// Act
	const range = hourRange(entries.concat(contextWindows(dailywork, [TUE])));

	// Assert
	assert.deepStrictEqual(range, [8, 17]);
});

test('entries outside the windows widen the range to whole hours', () => {
	// Arrange
	const entries = [[hhmm(6, 15), hhmm(7)], [hhmm(22, 30), hhmm(23, 10)]];

	// Act
	const range = hourRange(entries.concat(contextWindows(dailywork, [MON])));

	// Assert
	assert.deepStrictEqual(range, [6, 24]);
});

test('a window that ends at 24:00 reaches the end of the day', () => {
	// Arrange
	const late = { planning: { contexts: [{ id: 'late', hours: { sat: { windows: [{ start: '18:00', end: '24:00' }] } } }] } };

	// Act
	const windows = contextWindows(late, [SAT]);

	// Assert
	assert.deepStrictEqual(windows, [[hhmm(18), hhmm(24)]]);
	assert.deepStrictEqual(hourRange(windows), [16, 24]);
});

test('without contexts the worker default applies on weekdays', () => {
	// Arrange
	const instance = { schema_version: 3, timezone: 'UTC' };

	// Act
	const windows = contextWindows(instance, [MON, SAT]);

	// Assert
	assert.deepStrictEqual(windows, [[hhmm(9), hhmm(17)]]);
});

test('without anything to show the range falls back to eight to six', () => {
	// Act
	const range = hourRange(contextWindows(undefined, []));

	// Assert
	assert.deepStrictEqual(range, [8, 18]);
});
