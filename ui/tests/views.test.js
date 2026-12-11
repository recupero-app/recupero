// Checks the hour range of the week grid in views.js without a browser: it
// holds the context windows of the days shown, an hour before and after,
// as well as their entries.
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

test('the range holds early and late windows of the days shown, an hour around', () => {
	// Arrange
	const entries = [[hhmm(9), hhmm(10)], [hhmm(14), hhmm(16, 30)]];

	// Act
	const range = hourRange(entries, contextWindows(dailywork, [MON, TUE]));

	// Assert
	assert.deepStrictEqual(range, [7, 23]);
});

test('windows of days not shown do not widen the range', () => {
	// Arrange
	const entries = [[hhmm(9), hhmm(10)]];

	// Act
	const range = hourRange(entries, contextWindows(dailywork, [TUE]));

	// Assert
	assert.deepStrictEqual(range, [7, 18]);
});

test('entries outside the windows widen the range to whole hours', () => {
	// Arrange
	const entries = [[hhmm(5, 15), hhmm(6)], [hhmm(23, 30), hhmm(23, 50)]];

	// Act
	const range = hourRange(entries, contextWindows(dailywork, [MON]));

	// Assert
	assert.deepStrictEqual(range, [5, 24]);
});

test('the hour around the windows stops at midnight', () => {
	// Arrange
	const night = { planning: { contexts: [{ id: 'night', hours: { sat: { windows: [{ start: '00:30', end: '03:00' }, { start: '18:00', end: '24:00' }] } } }] } };

	// Act
	const windows = contextWindows(night, [SAT]);

	// Assert
	assert.deepStrictEqual(windows, [[hhmm(0, 30), hhmm(3)], [hhmm(18), hhmm(24)]]);
	assert.deepStrictEqual(hourRange([], windows), [0, 24]);
});

test('a short range grows to eight hours', () => {
	// Arrange
	const late = { planning: { contexts: [{ id: 'late', hours: { sat: { windows: [{ start: '20:00', end: '22:00' }] } } }] } };

	// Act
	const range = hourRange([], contextWindows(late, [SAT]));

	// Assert
	assert.deepStrictEqual(range, [16, 24]);
});

test('without contexts the worker default applies on weekdays', () => {
	// Arrange
	const instance = { schema_version: 3, timezone: 'UTC' };

	// Act
	const windows = contextWindows(instance, [MON, SAT]);

	// Assert
	assert.deepStrictEqual(windows, [[hhmm(9), hhmm(17)]]);
	assert.deepStrictEqual(hourRange([], windows), [8, 18]);
});

test('without anything to show the range falls back to eight to six', () => {
	// Act
	const range = hourRange([], contextWindows(undefined, []));

	// Assert
	assert.deepStrictEqual(range, [8, 18]);
});
