// Checks how views.js splits the preview's days into week pages, without a
// browser: the weeks start on the user's first weekday and hold every day
// from today to the end of the horizon.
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
const { weeksOf } = RC.views;

const MONDAY = 1;
const SUNDAY = 0;

test('seven days from a Friday span two weeks starting on Monday', () => {
	// Act: 2026-12-11 is a Friday.
	const weeks = weeksOf('2026-12-11', '2026-12-17', MONDAY);

	// Assert
	assert.deepStrictEqual(weeks.map((w) => [w[0], w[6]]), [['2026-12-07', '2026-12-13'], ['2026-12-14', '2026-12-20']]);
});

test('weeks start on Sunday where the user\'s week does', () => {
	// Act
	const weeks = weeksOf('2026-12-11', '2026-12-17', SUNDAY);

	// Assert
	assert.deepStrictEqual(weeks.map((w) => w[0]), ['2026-12-06', '2026-12-13']);
});

test('a day that starts the week starts the first page', () => {
	// Act: 2026-12-14 is a Monday.
	const weeks = weeksOf('2026-12-14', '2026-12-20', MONDAY);

	// Assert
	assert.deepStrictEqual(weeks, [['2026-12-14', '2026-12-15', '2026-12-16', '2026-12-17', '2026-12-18', '2026-12-19', '2026-12-20']]);
});

test('thirty days cross the month and the year in five weeks', () => {
	// Act
	const weeks = weeksOf('2026-12-11', '2027-01-09', MONDAY);

	// Assert
	assert.strictEqual(weeks.length, 5);
	assert.deepStrictEqual([weeks[0][0], weeks[4][6]], ['2026-12-07', '2027-01-10']);
});
