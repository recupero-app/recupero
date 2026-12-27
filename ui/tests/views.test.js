// Checks the week grid in views.js without a browser: its hour range holds
// the context windows of the days shown, an hour before and after, as well
// as their entries, and each context keeps its colour. Also the deferred
// tasks that the status page lists with their reason.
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
const { contextWindows, hourRange, planEntries } = RC.views;

const hhmm = (h, m = 0) => h * 60 + m;
// 2026-12-07 is a Monday.
const MON = '2026-12-07';
const TUE = '2026-12-08';
const SAT = '2026-12-12';

const dailywork = {
	planning: {
		contexts: [
			{
				id: 'dailywork',
				hours: {
					mon: {
						windows: [
							{ start: '08:00', end: '18:30' },
							{ start: '20:00', end: '22:00' },
						],
						max_minutes: 600,
					},
					tue: { windows: [{ start: '08:00', end: '16:30' }], max_minutes: 480 },
				},
			},
		],
	},
};

test('the range holds early and late windows of the days shown, an hour around', () => {
	// Arrange
	const entries = [
		[hhmm(9), hhmm(10)],
		[hhmm(14), hhmm(16, 30)],
	];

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
	const entries = [
		[hhmm(5, 15), hhmm(6)],
		[hhmm(23, 30), hhmm(23, 50)],
	];

	// Act
	const range = hourRange(entries, contextWindows(dailywork, [MON]));

	// Assert
	assert.deepStrictEqual(range, [5, 24]);
});

test('the hour around the windows stops at midnight', () => {
	// Arrange
	const night = {
		planning: {
			contexts: [
				{
					id: 'night',
					hours: {
						sat: {
							windows: [
								{ start: '00:30', end: '03:00' },
								{ start: '18:00', end: '24:00' },
							],
						},
					},
				},
			],
		},
	};

	// Act
	const windows = contextWindows(night, [SAT]);

	// Assert
	assert.deepStrictEqual(windows, [
		[hhmm(0, 30), hhmm(3)],
		[hhmm(18), hhmm(24)],
	]);
	assert.deepStrictEqual(hourRange([], windows), [0, 24]);
});

test('a short range grows to eight hours', () => {
	// Arrange
	const late = {
		planning: { contexts: [{ id: 'late', hours: { sat: { windows: [{ start: '20:00', end: '22:00' }] } } }] },
	};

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

const block = (context) => ({
	start: '2026-12-07T09:00:00Z',
	end: '2026-12-07T10:00:00Z',
	title: 'Task',
	context: context,
});
const plan = (contexts) => ({ blocks: contexts.map(block), busy: [] });
const configured = { planning: { contexts: [{ id: 'work' }, { id: 'home' }, { id: 'sport' }] } };

test('each context is coloured by its place in planning.contexts', () => {
	// Arrange
	const view = plan(['sport', 'work', 'home']);

	// Act
	const { entries } = planEntries(view, configured);

	// Assert
	assert.deepStrictEqual(
		entries.map((e) => e.cls),
		['rc-block rc-ctx-2', 'rc-block rc-ctx-0', 'rc-block rc-ctx-1'],
	);
});

test('contexts the instance does not know follow the configured ones', () => {
	// Arrange
	const view = plan(['gone', 'home']);

	// Act
	const { entries } = planEntries(view, configured);

	// Assert
	assert.deepStrictEqual(
		entries.map((e) => e.cls),
		['rc-block rc-ctx-3', 'rc-block rc-ctx-1'],
	);
});

test('without an instance contexts are coloured in the order of the plan', () => {
	// Arrange
	const view = plan(['home', 'work', 'home']);

	// Act
	const { entries } = planEntries(view, undefined);

	// Assert
	assert.deepStrictEqual(
		entries.map((e) => e.cls),
		['rc-block rc-ctx-0', 'rc-block rc-ctx-1', 'rc-block rc-ctx-0'],
	);
});

// The deferred tasks of the status page.
const task = (title, outcome, minutes) => ({
	task: title.toLowerCase(),
	title: title,
	outcome: outcome,
	overdue: false,
	planned_minutes: minutes,
});

test('only deferred tasks are listed, in the order of the plan', () => {
	// Arrange
	const view = {
		tasks: [
			task('Done', 'scheduled', 60),
			task('Report', 'deferred', 0),
			task('Late', 'late', 30),
			task('Tax', 'no_time', 0),
			task('Garden', 'deferred', 0),
		],
	};

	// Act
	const deferred = RC.views.deferredTasks(view);

	// Assert
	assert.deepStrictEqual(
		deferred.map((d) => d.title),
		['Report', 'Garden'],
	);
});

test('a deferred task is partly planned or not planned at all', () => {
	// Arrange
	const view = { tasks: [task('Report', 'deferred', 0), task('Move', 'deferred', 90)] };

	// Act
	const deferred = RC.views.deferredTasks(view);

	// Assert
	assert.deepStrictEqual(deferred, [
		{ title: 'Report', reason: 'deferred_unplanned', minutes: 0 },
		{ title: 'Move', reason: 'deferred_partly', minutes: 90 },
	]);
});

test('a deferred task without a title is named by its UID', () => {
	// Arrange
	const view = { tasks: [{ task: 'uid-1', title: '', outcome: 'deferred', overdue: false, planned_minutes: 0 }] };

	// Act
	const [deferred] = RC.views.deferredTasks(view);

	// Assert
	assert.strictEqual(deferred.title, 'uid-1');
});

test('every reason of a deferred task has a text', () => {
	// Arrange
	const texts = JSON.parse(fs.readFileSync(path.join(__dirname, '..', 'site', 'assets', 'i18n', 'en.json'), 'utf8'));
	const view = { tasks: [task('Report', 'deferred', 0), task('Move', 'deferred', 90)] };

	// Act
	const reasons = RC.views
		.deferredTasks(view)
		.map((d) => d.reason)
		.concat('deferred_tasks');

	// Assert
	reasons.forEach((key) => assert.ok(typeof texts[key] === 'string' && texts[key].length > 0, key));
	assert.match(texts.deferred_partly, /\{minutes\}/);
});
