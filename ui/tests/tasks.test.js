// Checks the task area's logic (pwa/tasks.js) without a browser: durations
// read and shown both ways, the form's fields to controls and back, the
// body of a save holding only what changed, and the messages of refusals.
// tests/layout.test.mjs checks the page itself in browsers.
//
//   npm test   (in ui/; needs Node.js only)
'use strict';
const fs = require('fs');
const path = require('path');
const assert = require('assert');
const { test } = require('node:test');

const site = path.join(__dirname, '..', 'site');
const texts = JSON.parse(fs.readFileSync(path.join(site, 'assets', 'i18n', 'en.json'), 'utf8'));
global.window = global;
global.addEventListener = () => {};
global.RC = {
	t: (key, vars) =>
		String(Object.prototype.hasOwnProperty.call(texts, key) ? texts[key] : key).replace(/\{(\w+)\}/g, (m, n) =>
			vars && n in vars ? String(vars[n]) : m,
		),
	el: () => ({}),
	dates: { date: (value) => value },
	onPage() {},
};
require('vm').runInThisContext(fs.readFileSync(path.join(site, 'pwa', 'tasks.js'), 'utf8'), { filename: 'tasks.js' });
const T = RC.tasks;

test('minutes are shown as people read them and as iCalendar durations', () => {
	const cases = [
		[0, '0 min', 'PT0M'],
		[5, '5 min', 'PT5M'],
		[60, '1 h', 'PT1H'],
		[90, '1 h 30 min', 'PT1H30M'],
		[1440, '24 h', 'PT24H'],
	];
	cases.forEach(([minutes, human, ical]) => {
		assert.strictEqual(T.formatMinutes(minutes), human);
		assert.strictEqual(T.icalDuration(minutes), ical);
	});
});

test('a duration is read from iCalendar, human and short forms', () => {
	const cases = {
		PT30M: 30,
		pt1h30m: 90,
		PT1H: 60,
		PT90M: 90,
		P1D: 1440,
		PT0M: 0,
		PT120S: 2,
		P1DT1H: 1500,
		90: 90,
		'1:30': 90,
		'0:05': 5,
		'45 min': 45,
		'45m': 45,
		'1 h 30 min': 90,
		'1h30m': 90,
		'2h': 120,
		'2 hours': 120,
		' 15 minutes ': 15,
	};
	Object.entries(cases).forEach(([text, minutes]) => assert.strictEqual(T.parseDuration(text), minutes, text));
});

test('an empty duration is none, anything else that is not one is invalid', () => {
	assert.strictEqual(T.parseDuration(''), null);
	assert.strictEqual(T.parseDuration('   '), null);
	['P', 'PT', 'PT30S', 'PT1.5H', '-PT5M', '1:75', 'abc', '1,5 h', 'h', '30 sec'].forEach((text) => {
		assert.ok(Number.isNaN(T.parseDuration(text)), text);
	});
});

test('controls read into the form and back are unchanged', () => {
	// Arrange
	const controls = {
		exclude: false,
		estimate_minutes: 2400,
		context: 'work',
		split: true,
		min_part_minutes: 30,
		max_part_minutes: 90,
		rhythm: 'NONE',
		travel_minutes: 0,
		day: '2026-12-24',
		window: { start: '14:00', end: '17:30' },
	};

	// Act
	const fields = T.fieldsOf(controls);
	const read = T.readFields(fields);

	// Assert
	assert.strictEqual(fields.min_part_minutes, '30 min');
	assert.strictEqual(fields.max_part_minutes, '1 h 30 min');
	assert.strictEqual(fields.estimate_minutes, '40 h');
	assert.deepStrictEqual(read, { controls: controls, errors: {} });
});

test('nothing set reads as no controls', () => {
	assert.deepStrictEqual(T.readFields(T.fieldsOf({})), { controls: {}, errors: {} });
	assert.deepStrictEqual(T.readFields(T.fieldsOf(undefined)), { controls: {}, errors: {} });
});

test('fields are checked as the worker checks them', () => {
	const base = T.fieldsOf({});
	const errors = (changes) => T.readFields(Object.assign({}, base, changes)).errors;

	assert.deepStrictEqual(errors({ min_part_minutes: '0' }), { min_part_minutes: 'tasks_bad_part' });
	assert.deepStrictEqual(errors({ max_part_minutes: 'PT25H' }), { max_part_minutes: 'tasks_bad_part' });
	assert.deepStrictEqual(errors({ travel_minutes: '0' }), {});
	assert.deepStrictEqual(errors({ travel_minutes: '1441' }), { travel_minutes: 'tasks_bad_travel' });
	assert.deepStrictEqual(errors({ estimate_minutes: 'P7D' }), {});
	assert.deepStrictEqual(errors({ estimate_minutes: '10081' }), { estimate_minutes: 'tasks_bad_estimate' });
	assert.deepStrictEqual(errors({ estimate_minutes: '0' }), { estimate_minutes: 'tasks_bad_estimate' });
	assert.deepStrictEqual(errors({ estimate_minutes: 'a while' }), { estimate_minutes: 'tasks_bad_duration' });
	assert.deepStrictEqual(errors({ min_part_minutes: 'soon' }), { min_part_minutes: 'tasks_bad_duration' });
	assert.deepStrictEqual(errors({ min_part_minutes: '2 h', max_part_minutes: '1 h' }), {
		min_part_minutes: 'tasks_min_above_max',
	});
	assert.deepStrictEqual(errors({ day: '2026-02-30' }), { day: 'tasks_bad_day' });
	assert.deepStrictEqual(errors({ window_start: '14:00' }), { window_start: 'tasks_bad_window' });
	assert.deepStrictEqual(errors({ window_start: '17:00', window_end: '14:00' }), { window_start: 'tasks_bad_window' });
	assert.deepStrictEqual(errors({ window_start: '09:00', window_end: '09:00' }), { window_start: 'tasks_bad_window' });
});

test('a save sends only what changed: new values set, cleared ones null', () => {
	// Arrange
	const before = { split: true, context: 'work', window: { start: '09:00', end: '12:00' }, min_part_minutes: 30 };
	const after = { split: false, context: 'work', window: { start: '09:00', end: '13:00' }, day: '2026-12-24' };

	// Act
	const body = T.changes(before, after);

	// Assert
	assert.deepStrictEqual(body, {
		split: false,
		min_part_minutes: null,
		day: '2026-12-24',
		window: { start: '09:00', end: '13:00' },
	});
	assert.deepStrictEqual(T.changes(before, before), {});
});

test('the summary has one tag per control that is set, named like its field', () => {
	// Arrange
	const controls = {
		exclude: true,
		estimate_minutes: 90,
		context: 'work',
		split: false,
		min_part_minutes: 15,
		max_part_minutes: 60,
		rhythm: 'pomodoro',
		travel_minutes: 20,
		day: '2026-12-24',
		window: { start: '14:00', end: '17:00' },
	};

	// Act
	const tags = T.summary(controls);

	// Assert
	assert.deepStrictEqual(tags, [
		'not planned',
		'estimate: 1 h 30 min',
		'context: work',
		'never split',
		'shortest part: 15 min',
		'longest block: 1 h',
		'rhythm: pomodoro',
		'travel time each way: 20 min',
		'only on 2026-12-24',
		'time of day: 14:00–17:00',
	]);
});

test('the summary tells a control set to its opposite or to none apart', () => {
	assert.deepStrictEqual(T.summary({ exclude: false, split: true, rhythm: 'NONE', travel_minutes: 0 }), [
		'planned',
		'may be split',
		'no rhythm',
		'travel time each way: 0 min',
	]);
});

test('splitting is one of three modes: form, saved value and tag', () => {
	for (const [value, field, tag] of [
		[true, 'true', 'may be split'],
		[false, 'false', 'never split'],
		['always', 'always', 'always split'],
	]) {
		// Act
		const fields = T.fieldsOf({ split: value });
		const read = T.readFields(fields);

		// Assert
		assert.equal(fields.split, field);
		assert.deepStrictEqual(read, { controls: { split: value }, errors: {} });
		assert.deepStrictEqual(T.summary({ split: value }), [tag]);
	}
	assert.deepStrictEqual(T.changes({ split: true }, { split: 'always' }), { split: 'always' });
	assert.deepStrictEqual(T.changes({ split: 'always' }, {}), { split: null });
});

test('the summary is empty when nothing is set', () => {
	assert.deepStrictEqual(T.summary({}), []);
	assert.deepStrictEqual(T.summary(undefined), []);
});

test('to-dos with a due date come first, the soonest first, then by title', () => {
	const tasks = [
		{ title: 'b' },
		{ title: 'late', due: '2027-01-02' },
		{ title: 'a' },
		{ title: 'soon', due: '2026-12-20T09:00:00Z' },
	];
	assert.deepStrictEqual(
		tasks.sort(T.compareTasks).map((x) => x.title),
		['soon', 'late', 'a', 'b'],
	);
});

test('the filter looks at title, categories and task list, without regard to case', () => {
	const task = { title: 'Write report', source: 'todos', categories: ['Work'] };
	['', 'REPORT', 'work', 'todo'].forEach((f) => assert.ok(T.matches(task, f), f));
	assert.ok(!T.matches(task, 'garden'));
});

// The uids in the order of the list, a node's subtasks in brackets.
const ordered = (tasks, now) => {
	const walk = (nodes) =>
		nodes.map((n) => n.task.uid + (n.children.length ? '[' + walk(n.children) + ']' : '')).join(' ');
	return walk(T.order(T.tree(tasks), Date.parse(now)));
};
const block = (day) => ({ start: `2026-12-${day}T09:00:00Z`, end: `2026-12-${day}T10:00:00Z` });
const NOW = '2026-12-15T09:30:00Z';

test('to-dos with a running or coming block come first, by its start; the others follow by due date and title', () => {
	// Arrange
	const tasks = [
		{ uid: 'no-due', title: 'a' },
		{ uid: 'past-only', title: 'b', due: '2026-12-20', blocks: [block(10)] },
		{ uid: 'later', title: 'c', blocks: [block(18)] },
		{ uid: 'none-due-late', title: 'd', due: '2026-12-30' },
		{ uid: 'running', title: 'e', due: '2027-01-30', blocks: [block(15)] },
		{ uid: 'upcoming', title: 'f', blocks: [block(10), block(20), block(16)] },
	];

	// Act and assert
	assert.strictEqual(ordered(tasks, NOW), 'running upcoming later past-only none-due-late no-due');
});

test('a parent stands at the earliest coming block of its group, its subtasks in the same order', () => {
	// Arrange
	const tasks = [
		{ uid: 'alone', title: 'a', blocks: [block(17)] },
		{ uid: 'p', title: 'b', due: '2026-12-31' },
		{ uid: 'idle', title: 'c', parent: 'p' },
		{ uid: 'sub', title: 'd', parent: 'p' },
		{ uid: 'deep', title: 'e', parent: 'sub', blocks: [block(16)] },
		{ uid: 'due', title: 'f', due: '2026-12-16' },
	];

	// Act and assert
	assert.strictEqual(ordered(tasks, NOW), 'p[sub[deep] idle] alone due');
});

// The tree of the to-dos with the filter applied.
const filtered = (tasks, filter) => {
	const nodes = T.tree(tasks);
	T.mark(nodes, filter.trim().toLowerCase());
	return nodes;
};

// The shown part of a tree as uids, a node's subtasks in brackets, a to-do shown only for a
// subtask marked with "~".
const shape = (nodes) =>
	nodes
		.filter((n) => n.shown)
		.map(
			(n) => (n.match ? '' : '~') + n.task.uid + (n.children.some((c) => c.shown) ? '[' + shape(n.children) + ']' : ''),
		)
		.join(' ');

test('subtasks are grouped under their parent, in the order of the list', () => {
	// Arrange
	const tasks = [
		{ uid: 'b1', title: 'Buy paint', parent: 'p' },
		{ uid: 'p', title: 'Paint the shed' },
		{ uid: 'x', title: 'Call mum' },
		{ uid: 'b2', title: 'Sand the walls', parent: 'p' },
		{ uid: 'b2a', title: 'Get sandpaper', parent: 'b2' },
	];

	// Act
	const nodes = filtered(tasks, '');

	// Assert
	assert.strictEqual(shape(nodes), 'p[b1 b2[b2a]] x');
});

test('a subtask whose parent is missing, or which is its own ancestor, stands on its own', () => {
	const tasks = [
		{ uid: 'orphan', title: 'a', parent: 'gone' },
		{ uid: 'self', title: 'b', parent: 'self' },
		{ uid: 'l1', title: 'c', parent: 'l2' },
		{ uid: 'l2', title: 'd', parent: 'l1' },
		{ uid: 'under', title: 'e', parent: 'l1' },
	];
	assert.strictEqual(shape(filtered(tasks, '')), 'orphan self l1[under] l2');
});

test('a matching subtask is shown with its parent, a parent that matches shows only matching subtasks', () => {
	// Arrange
	const tasks = [
		{ uid: 'p', title: 'Paint the shed', categories: ['Home'] },
		{ uid: 'b1', title: 'Buy paint', parent: 'p' },
		{ uid: 'b2', title: 'Sand the walls', parent: 'p', categories: ['Garden'] },
		{ uid: 'b2a', title: 'Get sandpaper', parent: 'b2' },
		{ uid: 'x', title: 'Call mum' },
	];

	// Act and assert
	assert.strictEqual(shape(filtered(tasks, 'sandpaper')), '~p[~b2[b2a]]');
	assert.strictEqual(shape(filtered(tasks, 'paint')), 'p[b1]');
	assert.strictEqual(shape(filtered(tasks, 'garden')), '~p[b2]');
	assert.strictEqual(shape(filtered(tasks, 'nothing')), '');
	assert.strictEqual(shape(filtered([], '')), '');
});

test('the filter counts the matching to-dos, not the parents shown for them', () => {
	// Arrange
	const nodes = T.tree([
		{ uid: 'p', title: 'Paint the shed' },
		{ uid: 'b', title: 'Buy brushes', parent: 'p' },
	]);

	// Act and assert
	assert.strictEqual(T.mark(nodes, 'brushes'), 1);
	assert.strictEqual(T.mark(nodes, ''), 2);
});

test('contexts and rhythms are offered from the saved configuration', () => {
	const instance = { planning: { contexts: [{ id: 'work' }, { id: 'home' }], rhythms: [{ id: 'pomodoro' }] } };
	assert.deepStrictEqual(T.choices(instance), { contexts: ['work', 'home'], rhythms: ['pomodoro'] });
	assert.deepStrictEqual(T.choices(null), { contexts: [], rhythms: [] });
	assert.deepStrictEqual(T.choices({ planning: { contexts: {} } }), { contexts: [], rhythms: [] });
});

test('every refusal of a save has a message', () => {
	assert.strictEqual(T.refusal(409), 'tasks_conflict');
	assert.strictEqual(T.refusal(428), 'tasks_conflict');
	assert.strictEqual(T.refusal(429), 'tasks_too_many');
	assert.strictEqual(T.refusal(404), 'tasks_gone');
	assert.strictEqual(T.refusal(0), 'tasks_offline');
	[0, 400, 404, 409, 422, 428, 429, 500, 502, 503].forEach((status) => {
		assert.strictEqual(typeof texts[T.refusal(status)], 'string', String(status));
	});
});

test('every text the task area uses exists', () => {
	const source = fs.readFileSync(path.join(site, 'pwa', 'tasks.js'), 'utf8');
	const keys = new Set([...source.matchAll(/'(tasks_[a-z_]+)'/g)].map((m) => m[1]));
	assert.ok(keys.size > 40, 'texts found');
	keys.forEach((key) => assert.ok(key in texts, key));
	['yes', 'saving', 'applied_same', 'worker_unreachable', 'help_tasks'].forEach((key) => assert.ok(key in texts, key));
});

test('blocks are done, running or planned, and a reset takes those that have begun', () => {
	// Arrange
	const now = Date.parse('2026-12-15T12:00:00Z');
	const blocks = [
		{ uid: 'a', start: '2026-12-14T09:00:00Z', end: '2026-12-14T10:00:00Z' },
		{ uid: 'b', start: '2026-12-15T11:30:00Z', end: '2026-12-15T12:30:00Z' },
		{ uid: 'c', start: '2026-12-16T09:00:00Z', end: '2026-12-16T10:00:00Z' },
	];

	// Act
	const states = blocks.map((block) => T.blockState(block, now));
	const begun = T.begunBlocks({ blocks: blocks }, now).map((block) => block.uid);

	// Assert
	assert.deepStrictEqual(states, ['past', 'running', 'upcoming']);
	assert.deepStrictEqual(begun, ['a', 'b']);
	assert.deepStrictEqual(T.begunBlocks({}, now), []);
});

test('a cleared estimate is sent as null, so the worker removes it', () => {
	assert.deepStrictEqual(T.changes({ estimate_minutes: 60, split: true }, { split: true }), { estimate_minutes: null });
	assert.deepStrictEqual(
		T.readFields(Object.assign(T.fieldsOf({ estimate_minutes: 60 }), { estimate_minutes: '' })).controls,
		{},
	);
});

test('the estimate that applies now names where it comes from', () => {
	const cases = [
		['recupero', 90, '1 h 30 min (set here)'],
		['estimated-duration', 60, '1 h (from the estimate in the to-do app)'],
		['duration', 45, '45 min (from the duration in the to-do app)'],
		['category', 20, '20 min (from its category)'],
		['default', 30, '30 min (default)'],
		['something-new', 30, '30 min'],
	];
	cases.forEach(([source, minutes, text]) => {
		assert.strictEqual(T.estimateNow({ estimate_minutes: minutes, estimate_source: source }), text, source);
	});
	assert.strictEqual(T.estimateNow({}), 'none');
	assert.strictEqual(T.estimateNow(undefined), 'none');
});
