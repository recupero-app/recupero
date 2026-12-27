// Checks configui.js without a browser: loading a configuration into the
// forms and reading it back changes nothing, edits write what they should,
// and the rules for working hours match the worker's.
//
//   npm test   (in ui/; needs Node.js only)
'use strict';
const fs = require('fs');
const assert = require('assert');
const path = require('path');
const ui = path.join(__dirname, '..');
const example = path.join(ui, '..', 'deploy', 'instance.example.json');
global.CSS = { escape: (s) => s };
global.sessionStorage = { getItem: () => null, setItem() {} };
const listeners = [];
global.document = { addEventListener: (n, f) => listeners.push(f), getElementById: () => null };
global.window = global;
global.RC = {
	t: (k) => k,
	onPage() {},
	config: { instance: null },
	el() {
		return {};
	},
	button() {
		return {};
	},
	clone: (v) => (v === undefined ? undefined : JSON.parse(JSON.stringify(v))),
};
require('vm').runInThisContext(fs.readFileSync(path.join(ui, 'site', 'assets', 'configui.js'), 'utf8'), {
	filename: 'configui.js',
});
const C = RC.configui;

function fakeForm(fields) {
	const els = {};
	fields.forEach((f) => {
		if (f.type === 'bool') els[f.name] = [{ type: 'checkbox', checked: false }];
		else if (f.name === 'role')
			els[f.name] = ['busy', 'target'].map((v) => ({ type: 'radio', value: v, checked: false }));
		else els[f.name] = [{ type: 'text', value: '' }];
	});
	return { querySelectorAll: (sel) => els[/name="(.*)"/.exec(sel)[1]] || [], querySelector: () => null };
}
const get = (o, p) => p.split('.').reduce((v, k) => (v == null ? undefined : v[k]), o);
// What serde reads: null and absent are the same for Option fields.
const norm = (v) => JSON.parse(JSON.stringify(v, (k, x) => (x === null ? undefined : x)));

function check(instance, name) {
	RC.config.instance = instance;
	let n = 0;
	Object.entries(C.specs).forEach(([page, sections]) =>
		sections.forEach((s) => {
			const form = fakeForm(s.fields);
			if (s.object !== undefined) {
				const obj = s.object ? get(instance, s.object) : instance;
				C.fillForm(form, s, obj || {});
				const copy = RC.clone(obj) || {};
				assert.ok(C.readForm(form, s, copy), page + ' ' + s.object + ' invalid');
				assert.deepStrictEqual(copy, obj || {}, page + ' ' + s.object);
				n++;
			} else {
				(get(instance, s.list) || []).forEach((item) => {
					C.fillForm(form, s, item);
					const copy = Object.assign({}, s.defaults || {}, RC.clone(item));
					assert.ok(C.readForm(form, s, copy, item), page + ' ' + s.list + ' invalid');
					assert.deepStrictEqual(copy, item, page + ' ' + s.list);
					n++;
				});
			}
		}),
	);
	console.log(name + ': ' + n + ' sections/items round-trip');
}

const full = {
	schema_version: 3,
	timezone: 'Europe/Berlin',
	accounts: [
		{
			type: 'caldav',
			id: 'home',
			url: 'https://dav.example.test/',
			username: 'me',
			password: { secret_file: 'home_pw' },
		},
	],
	task_sources: [
		{ id: 'todo', account: 'home', collection: '/cal/todo/' },
		{ id: 'all', account: 'home' },
	],
	calendars: [
		{ id: 'main', account: 'home', collection: '/cal/main/', role: 'target' },
		{ id: 'b', account: 'home', collection: '/cal/b/', role: 'busy', busy: 'always' },
	],
	planning: {
		horizon_days: 21,
		buffer_minutes: 0,
		split: { enabled: false },
		rhythms: [
			{ id: 'pomo', work_minutes: 25, break_minutes: 5, long_break_minutes: 15, long_break_after: 4 },
			{ id: 'p2', work_minutes: 50, break_minutes: 10, long_break_minutes: null },
		],
		contexts: [
			{
				id: 'work',
				default: true,
				hours: {
					mon: {
						windows: [
							{ start: '08:00', end: '12:00' },
							{ start: '13:00', end: '24:00' },
						],
						max_minutes: 480,
					},
					tue: null,
					sun: { windows: [] },
				},
				calendars: ['main'],
				task_sources: ['todo'],
				event_categories: ['Work'],
				task_categories: ['job'],
				rhythm: 'pomo',
			},
			{ id: 'home', hours: {}, rhythm: null },
		],
		categories: [
			{ name: 'Errand', duration_minutes: 20, priority: 3, split: false, rhythm: 'pomo' },
			{ name: 'x', split: null },
		],
		travel: { enabled: true, outbound: false, places: [{ location: 'Office', minutes: 25 }] },
	},
	sync: { interval_seconds: 60 },
	writing: { dry_run: true },
};
check(full, 'full');
check(JSON.parse(fs.readFileSync(example, 'utf8')), 'instance.example.json');
check({ schema_version: 3, timezone: 'UTC' }, 'minimal');
assert.deepStrictEqual({ schema_version: 3, timezone: 'UTC' }, RC.config.instance, 'minimal stays minimal');

// Hours rules.
assert.deepStrictEqual(C.textToHours('8:00-12:00, 13:00-24:00 / 480'), {
	windows: [
		{ start: '08:00', end: '12:00' },
		{ start: '13:00', end: '24:00' },
	],
	max_minutes: 480,
});
[
	'25:00-26:00',
	'12:00-08:00',
	'08:00-12:00, 11:00-13:00',
	'08:00-12:00 / 0',
	'08:00-12:00 / 2000',
	'08:00-12:00 / 1 / 2',
	'08:60-09:00',
	'24:30-24:45',
].forEach((bad) => assert.throws(() => C.textToHours(bad), bad));
console.log('hours ok');
// A changed field is written; a new calendar gets its role; defaults typed in stay out.
{
	RC.config.instance = {
		schema_version: 3,
		timezone: 'UTC',
		calendars: [{ id: 'a', account: 'x', collection: '/a/', role: 'target' }],
	};
	const s = C.specs.sources[1];
	const form = fakeForm(s.fields);
	C.fillForm(form, s, {});
	form.querySelectorAll('[name="id"]')[0].value = 'b';
	form.querySelectorAll('[name="account"]')[0].value = 'x';
	form.querySelectorAll('[name="path"]')[0].value = '/b/';
	form.querySelectorAll('[name="busy"]')[0].value = 'auto';
	const item = {};
	assert.ok(C.readForm(form, s, item, null));
	assert.deepStrictEqual(item, { id: 'b', account: 'x', collection: '/b/', role: 'busy' });
	form.querySelectorAll('[name="id"]')[0].value = 'a';
	assert.ok(!C.readForm(form, s, {}, null), 'duplicate id');
	const p = C.specs.planning[0];
	const pf = fakeForm(p.fields);
	C.fillForm(pf, p, {});
	pf.querySelectorAll('[name="horizon_days"]')[0].value = '30';
	const obj = {};
	assert.ok(C.readForm(pf, p, obj));
	assert.deepStrictEqual(obj, { horizon_days: 30 });
	const cat = C.specs.categories[0];
	RC.config.instance = { planning: { categories: [{ name: 'Errand' }] } };
	const cf = fakeForm(cat.fields);
	C.fillForm(cf, cat, {});
	cf.querySelectorAll('[name="name"]')[0].value = ' errand ';
	assert.ok(!C.readForm(cf, cat, {}, null), 'category names compare without case');
	RC.config.instance = { planning: { categories: [{ name: 'Geschäft' }] } };
	cf.querySelectorAll('[name="name"]')[0].value = 'GESCHÄFT';
	assert.ok(!C.readForm(cf, cat, {}, null), 'category names compare without case beyond ASCII');
	console.log('edits ok');
}

// Notifications: nothing is written until switched on; then server and topic
// are needed, the token is optional, and defaults typed in stay out.
{
	const s = C.specs.notifications[0];
	const form = fakeForm(s.fields);
	const field = (name) => form.querySelectorAll('[name="' + name + '"]')[0];
	RC.config.instance = { schema_version: 4, timezone: 'UTC' };
	C.fillForm(form, s, {});
	const untouched = {};
	assert.ok(C.readForm(form, s, untouched));
	assert.deepStrictEqual(untouched, {});
	field('send_notifications').checked = true;
	assert.ok(!C.readForm(form, s, {}), 'server and topic needed once on');
	field('server_url').value = 'http://ntfy:80';
	field('topic').value = 'a/b';
	assert.ok(!C.readForm(form, s, {}), 'topic without slash');
	field('topic').value = 'recupero';
	const on = {};
	assert.ok(C.readForm(form, s, on));
	assert.deepStrictEqual(on, { enabled: true, url: 'http://ntfy:80', topic: 'recupero' });
	field('token_secret_file').value = 'ntfy-token';
	field('block_starts_soon').checked = true;
	field('minutes_before_a_block').value = '10';
	const more = {};
	assert.ok(C.readForm(form, s, more));
	assert.deepStrictEqual(more.token, { secret_file: 'ntfy-token' });
	assert.deepStrictEqual(more.events, { block_soon: true, block_soon_minutes: 10 });
	field('server_url').value = 'https://user:pw@ntfy.test';
	assert.ok(!C.readForm(form, s, {}), 'no user name in the server URL');
	console.log('notifications ok');
}

// A connection test names a saved, unchanged account by id; anything else
// needs a password typed for the test, and never pairs a URL with a secret file.
{
	const saved = {
		accounts: [
			{ type: 'caldav', id: 'home', url: 'https://dav.example/', username: 'u', password: { secret_file: 'home_pw' } },
		],
	};
	const home = RC.clone(saved.accounts[0]);
	assert.deepStrictEqual(C.savedTest(home, saved), { account: 'home' });
	assert.strictEqual(C.savedTest(Object.assign({}, home, { url: 'https://elsewhere.example/' }), saved), null);
	assert.strictEqual(C.savedTest(Object.assign({}, home, { username: 'v' }), saved), null);
	assert.strictEqual(C.savedTest(Object.assign({}, home, { password: { secret_file: 'other_pw' } }), saved), null);
	assert.strictEqual(C.savedTest(Object.assign({}, home, { id: 'new' }), saved), null);
	assert.strictEqual(C.savedTest(home, null), null);
	const request = C.newTest(Object.assign({}, home, { url: 'https://elsewhere.example/' }), 'typed');
	assert.deepStrictEqual(request, {
		new_account: { url: 'https://elsewhere.example/', username: 'u', password: 'typed' },
	});
	assert.ok(!JSON.stringify(request).includes('secret_file'));
	console.log('connection test requests ok');
}

// Calendar paths: a whole URL on the account's server becomes its path;
// anything else that is not a path is refused with a message that says why.
{
	const path = C.collectionPath;
	assert.strictEqual(
		path('https://dav.example/dav.php/calendars/u/default/', 'https://dav.example/dav.php/'),
		'/dav.php/calendars/u/default/',
	);
	assert.strictEqual(path('HTTPS://DAV.example/x/', 'https://dav.example/'), '/x/');
	assert.strictEqual(path('https://other.example/x/', 'https://dav.example/'), 'https://other.example/x/');
	assert.strictEqual(path('https://dav.example:8443/x/', 'https://dav.example/'), 'https://dav.example:8443/x/');
	assert.strictEqual(path('https://dav.example/x/', undefined), 'https://dav.example/x/');
	assert.strictEqual(path('/x/', 'https://dav.example/'), '/x/');
	assert.strictEqual(path('calendars/x', 'https://dav.example/'), 'calendars/x');

	RC.config.instance = {
		schema_version: 3,
		timezone: 'UTC',
		accounts: [
			{ type: 'caldav', id: 'x', url: 'https://dav.example/dav.php/', username: 'u', password: { secret_file: 'p' } },
		],
	};
	const s = C.specs.sources[1];
	const form = fakeForm(s.fields);
	C.fillForm(form, s, {});
	const set = (name, value) => {
		form.querySelectorAll('[name="' + name + '"]')[0].value = value;
	};
	set('id', 'main');
	set('account', 'x');
	set('path', 'https://dav.example/dav.php/calendars/u/default/');
	const item = {};
	assert.ok(C.readForm(form, s, item, null), 'URL on the account server');
	assert.strictEqual(item.collection, '/dav.php/calendars/u/default/');
	assert.strictEqual(
		form.querySelectorAll('[name="path"]')[0].value,
		'/dav.php/calendars/u/default/',
		'the field shows the path',
	);
	set('path', 'https://other.example/cal/');
	assert.throws(() => C.field.parse(s.fields[2], C.field.read(form, s.fields[2])), /must_be_path_not_url/);
	set('path', 'default');
	assert.throws(() => C.field.parse(s.fields[2], C.field.read(form, s.fields[2])), /^must_be_path$/);
	console.log('calendar paths ok');
}

// The calendars a connection test found are kept per account.
{
	const store = {};
	global.sessionStorage = {
		getItem: (k) => (k in store ? store[k] : null),
		setItem: (k, v) => {
			store[k] = String(v);
		},
	};
	let events = 0;
	global.document.dispatchEvent = () => {
		events++;
	};
	global.CustomEvent = function (name) {
		this.type = name;
	};
	const found = [
		{ path: '/t/', name: 'Tasks', tasks: true, events: false },
		{ path: '/c/', tasks: true, events: true },
	];
	assert.strictEqual(C.collections.of('x', 'tasks'), undefined, 'not tested yet');
	C.collections.remember('x', found);
	C.collections.remember('y', []);
	assert.strictEqual(events, 2);
	assert.deepStrictEqual(
		C.collections.of('x', 'tasks').map((c) => c.path),
		['/t/', '/c/'],
	);
	assert.deepStrictEqual(
		C.collections.of('x', 'events').map((c) => c.path),
		['/c/'],
	);
	assert.deepStrictEqual(C.collections.of('y', 'events'), []);
	store['recupero-collections'] = '[{"path":"/old/"}]';
	assert.strictEqual(C.collections.of('x', 'tasks'), undefined, 'the old list format is ignored');
	console.log('found calendars ok');
}

// A form's button changes the draft only; it says so, and that the file
// changes with the bar's button.
{
	assert.strictEqual(C.appliedText(true, true), 'applied_draft');
	assert.strictEqual(C.appliedText(false, true), 'applied_draft', 'earlier changes are not saved either');
	assert.strictEqual(C.appliedText(false, false), 'applied_same');
	assert.strictEqual(C.appliedText(true, false), null);
	const texts = JSON.parse(fs.readFileSync(path.join(ui, 'site', 'assets', 'i18n', 'en.json'), 'utf8'));
	assert.ok(texts.applied_draft.includes(texts.save_file), "the note names the bar's button as it reads");
	const pages = fs
		.readdirSync(path.join(ui, 'site', 'pages'))
		.map((f) => fs.readFileSync(path.join(ui, 'site', 'pages', f), 'utf8'));
	pages.forEach((text) =>
		(text.match(/^\[\[.*\]\]$/gm) || []).forEach((button) => {
			assert.ok(!/\bSave\b/.test(button), button + ": a form only applies; saving is the bar's");
		}),
	);
	console.log('applied note ok');
}

// Rhythm templates fill the form as a valid new entry with an id from the
// template's name, a free one if that is taken; they add nothing by themselves.
{
	const s = C.specs.planning[1];
	assert.ok(s.templates.length >= 2, 'templates on the rhythm section');
	RC.config.instance = { schema_version: 3, timezone: 'UTC', planning: { rhythms: [] } };
	const ids = [];
	s.templates.forEach((template) => {
		const item = C.fromTemplate(template, ids);
		const form = fakeForm(s.fields);
		C.fillForm(form, s, item);
		const read = {};
		assert.ok(C.readForm(form, s, read, null), template.name + ' is valid');
		assert.deepStrictEqual(read, item, template.name + ' fills every field');
		assert.ok(!('name' in item), 'the name is not a key of a rhythm');
		ids.push(item.id);
	});
	assert.strictEqual(new Set(ids).size, ids.length, 'template ids differ');
	assert.deepStrictEqual(C.fromTemplate({ name: '25/5 Pomodoro', work_minutes: 25, break_minutes: 5 }, []), {
		id: '25-5-pomodoro',
		work_minutes: 25,
		break_minutes: 5,
	});
	assert.strictEqual(C.fromTemplate({ name: '50/10' }, ['50-10', '50-10-2']).id, '50-10-3', 'a taken id gets a number');
	assert.deepStrictEqual(RC.config.instance.planning.rhythms, [], 'templates add nothing by themselves');
	const texts = JSON.parse(fs.readFileSync(path.join(ui, 'site', 'assets', 'i18n', 'en.json'), 'utf8'));
	['from_template', 'from_template_filled'].forEach((key) => assert.ok(texts[key], key + ' has a text'));
	console.log('rhythm templates ok');
}

// Fields that take categories choose from those found on the server, and
// every list to choose from is sorted A–Z as the language sorts.
{
	// Arrange
	const byField = (page, i, name) => C.specs[page][i].fields.find((f) => f.name === name);
	RC.categories = ['Projekte', 'anrufe', 'Ärger', 'Besprechung'];

	// Act
	const sorted = C.sortAZ(['work-10', 'Zeta', 'alpha', 'work-2', 'Beta']);
	const byName = C.sortAZ(
		[{ path: '/b/', name: 'Work' }, { path: '/a/' }, { path: '/c/', name: 'home' }],
		(c) => c.name || c.path,
	);
	const choices = C.categoryChoices(['ANRUFE', 'ÄRGER', 'Kunde', '']);
	RC.categories = undefined;
	const offline = C.categoryChoices(['Kunde']);

	// Assert
	assert.strictEqual(byField('contexts', 0, 'to-do_categories').categories, 'many');
	assert.strictEqual(byField('contexts', 0, 'event_categories').categories, 'many');
	assert.strictEqual(byField('categories', 0, 'name').categories, 'one');
	assert.deepStrictEqual(sorted, ['alpha', 'Beta', 'work-2', 'work-10', 'Zeta']);
	assert.deepStrictEqual(
		byName.map((c) => c.path),
		['/a/', '/c/', '/b/'],
	);
	assert.deepStrictEqual(
		choices,
		['anrufe', 'Ärger', 'Besprechung', 'Kunde', 'Projekte'],
		'server first, once each, A–Z',
	);
	assert.deepStrictEqual(offline, ['Kunde'], 'without the server, what the field names');
	const texts = JSON.parse(fs.readFileSync(path.join(ui, 'site', 'assets', 'i18n', 'en.json'), 'utf8'));
	['categories_label', 'categories_choose', 'categories_none_many', 'categories_none_one'].forEach((key) =>
		assert.ok(texts[key], key + ' has a text'),
	);
	console.log('category choices ok');
}

// The list of contexts names its columns, and sums a week up in a few
// words: days in a row with the same hours together, in the order of the week.
{
	// Arrange
	const s = C.specs.contexts[0];
	const hours = {
		mon: {
			windows: [
				{ start: '08:00', end: '12:00' },
				{ start: '13:00', end: '17:00' },
			],
			max_minutes: 360,
		},
		tue: {
			windows: [
				{ start: '08:00', end: '12:00' },
				{ start: '13:00', end: '17:00' },
			],
			max_minutes: 360,
		},
		wed: {
			windows: [
				{ start: '08:00', end: '12:00' },
				{ start: '13:00', end: '17:00' },
			],
			max_minutes: 360,
		},
		fri: {
			windows: [
				{ start: '08:00', end: '12:00' },
				{ start: '13:00', end: '17:00' },
			],
			max_minutes: 360,
		},
		sat: { windows: [{ start: '10:00', end: '14:00' }] },
		sun: { windows: [] },
	};

	// Act
	const summary = C.weekSummary(hours);

	// Assert
	assert.deepStrictEqual(
		s.columns.map((c) => c.head),
		['context', 'default_context', 'working_hours'],
	);
	assert.strictEqual(
		summary,
		'day_short_mon–day_short_wed 08:00–12:00, 13:00–17:00 (at_most) · day_short_fri 08:00–12:00, 13:00–17:00 (at_most) · day_short_sat 10:00–14:00',
	);
	assert.strictEqual(C.weekSummary({}), 'no_hours');
	assert.strictEqual(C.weekSummary(undefined), 'no_hours');
	const texts = JSON.parse(fs.readFileSync(path.join(ui, 'site', 'assets', 'i18n', 'en.json'), 'utf8'));
	[
		'context',
		'default_context',
		'yes',
		'actions',
		'no_hours',
		'at_most',
		'hours_day',
		'window_from',
		'window_to',
		'hours_windows',
		'hours_total',
		'hours_budget',
		'window_from_of',
		'window_to_of',
		'add_window_of',
		'remove_window_of',
		'budget_hours_of',
		'budget_minutes_of',
	]
		.concat(['mon', 'tue', 'wed', 'thu', 'fri', 'sat', 'sun'].map((d) => 'day_short_' + d))
		.forEach((key) => assert.ok(texts[key], key + ' has a text'));
	console.log('context columns ok');
}

// Presets of working hours are valid weeks; moving the start, the end or the
// daily maximum of a day by an hour keeps it valid, or leaves it as it was.
{
	// Arrange
	const s = C.specs.contexts[0];
	const day = (windows, max) =>
		Object.assign(
			{ windows: windows.map(([start, end]) => ({ start: start, end: end })) },
			max ? { max_minutes: max } : {},
		);
	const split = day([
		['08:00', '12:00'],
		['13:00', '17:00'],
	]);

	// Act and assert: every preset fills a valid context with a name of its own.
	RC.config.instance = { schema_version: 3, timezone: 'UTC', planning: { contexts: [] } };
	const names = C.hoursPresets.map((hours) => {
		const form = fakeForm(s.fields);
		const item = { id: 'x', hours: hours };
		C.fillForm(form, s, item);
		const read = { hours: {} };
		assert.ok(C.readForm(form, s, read, null), C.weekSummary(hours) + ' is valid');
		assert.deepStrictEqual(read.hours, hours, C.weekSummary(hours) + ' fills the days');
		return C.weekSummary(hours);
	});
	assert.strictEqual(new Set(names).size, names.length, 'presets differ');
	assert.strictEqual(names[0], 'day_short_mon–day_short_fri 09:00–17:00', 'the most common week first');
	assert.deepStrictEqual(C.budgetPresets.slice(0, 1), [null], 'a preset takes the maximum away');

	assert.deepStrictEqual(
		C.moveHours(split, 'start', -60),
		day([
			['07:00', '12:00'],
			['13:00', '17:00'],
		]),
		'earlier start',
	);
	assert.deepStrictEqual(
		C.moveHours(split, 'end', 60),
		day([
			['08:00', '12:00'],
			['13:00', '18:00'],
		]),
		'later end',
	);
	assert.deepStrictEqual(
		C.moveHours(day([['20:00', '23:00']]), 'end', 60),
		day([['20:00', '24:00']]),
		'up to midnight',
	);
	const late = day([['20:00', '24:00']]);
	assert.strictEqual(C.moveHours(late, 'end', 60), late, 'not past midnight');
	const early = day([['00:30', '06:00']]);
	assert.strictEqual(C.moveHours(early, 'start', -60), early, 'not before midnight');
	const short = day([['09:00', '09:30']]);
	assert.strictEqual(C.moveHours(short, 'start', 60), short, 'no empty window');
	assert.strictEqual(C.moveHours(short, 'end', -60), short, 'no window ending before it starts');
	const off = { windows: [] };
	assert.strictEqual(C.moveHours(off, 'end', 60), off, 'a day without hours stays without');

	assert.deepStrictEqual(
		C.moveBudget(split, -60),
		day(
			[
				['08:00', '12:00'],
				['13:00', '17:00'],
			],
			420,
		),
		'from the sum of the windows',
	);
	assert.deepStrictEqual(C.moveBudget(day([['08:00', '17:00']], 300), 60), day([['08:00', '17:00']], 360), 'higher');
	assert.deepStrictEqual(
		C.moveBudget(day([['08:00', '17:00']], 500), 60),
		day([['08:00', '17:00']]),
		'reaching the windows is no maximum',
	);
	assert.deepStrictEqual(
		C.moveBudget(day([['08:00', '17:00']], 60), -60),
		day([['08:00', '17:00']], 60),
		'never below an hour',
	);
	assert.strictEqual(C.moveBudget(off, -60), off);
	const texts = JSON.parse(fs.readFileSync(path.join(ui, 'site', 'assets', 'i18n', 'en.json'), 'utf8'));
	[
		'preset_hours',
		'preset_budget',
		'preset_use',
		'budget_use',
		'budget_none',
		'preset_replace',
		'preset_used',
		'budget_used',
		'all_days',
	]
		.concat(['move_start', 'move_end', 'move_budget'].flatMap((k) => [k, k + '_less', k + '_more']))
		.forEach((key) => assert.ok(texts[key], key + ' has a text'));
	console.log('hours presets ok');
}

// One context is the default. Marking another one is refused with the name
// of the one that has it, until the user agrees to move it.
{
	// Arrange
	const s = C.specs.contexts[0];
	const home = { id: 'home', hours: {} };
	RC.config.instance = {
		schema_version: 3,
		timezone: 'UTC',
		planning: { contexts: [{ id: 'work', default: true, hours: {} }, home] },
	};
	const form = fakeForm(s.fields);
	const field = s.fields.find((f) => f.name === 'default_context');
	C.fillForm(form, s, home);
	form.querySelectorAll('[name="default_context"]')[0].checked = true;

	// Act
	const refused = C.readForm(form, s, RC.clone(home), home);
	C.moveConfirmed.add(form);
	const moved = RC.clone(home);
	const accepted = C.readForm(form, s, moved, home);

	// Assert
	assert.ok(field.onlyOne && field.move && field.first, 'the default context can be moved and goes to the first');
	assert.strictEqual(refused, false, 'not without asking');
	assert.strictEqual(accepted, true, 'once agreed');
	assert.strictEqual(moved.default, true);
	assert.ok(!C.specs.categories[0].fields.some((f) => f.move), 'other unique fields are not moved');
	const texts = JSON.parse(fs.readFileSync(path.join(ui, 'site', 'assets', 'i18n', 'en.json'), 'utf8'));
	['move_active', 'move_here', 'move_keep', 'moved_on_apply', 'moved_not_confirmed'].forEach((key) =>
		assert.ok(texts[key].length > 0, key + ' has a text'),
	);
	assert.ok(texts.move_active.startsWith('Default is active in {name}'), 'says where the default is');
	console.log('default context ok');
}

// Advanced context options: calendars and task lists are ticked from those
// set up, with the name a connection test found, A–Z by ID; a rhythm made
// from a template is one already set up with the same minutes, or a new one
// added with the context.
{
	// Arrange
	const store = {
		'recupero-collections': JSON.stringify({
			dav: [
				{ path: '/c/work/', name: 'Work', events: true },
				{ path: '/t/inbox/', name: 'Inbox', tasks: true },
			],
		}),
	};
	global.sessionStorage = {
		getItem: (k) => (k in store ? store[k] : null),
		setItem: (k, v) => {
			store[k] = String(v);
		},
	};
	RC.config.instance = {
		schema_version: 3,
		timezone: 'UTC',
		calendars: [
			{ id: 'work', account: 'dav', collection: '/c/work/', role: 'busy' },
			{ id: 'b', account: 'dav', collection: '/c/b/', role: 'target' },
		],
		task_sources: [
			{ id: 'inbox', account: 'dav', collection: '/t/inbox/' },
			{ id: 'all', account: 'dav' },
		],
		planning: {
			rhythms: [{ id: 'pomo', work_minutes: 25, break_minutes: 5, long_break_minutes: 15, long_break_after: 4 }],
		},
	};
	const s = C.specs.contexts[0];
	const byName = (name) => s.fields.find((f) => f.name === name);
	const form = {};

	// Act
	const calendars = C.calendarChoices();
	const lists = C.taskListChoices();
	const pomodoro = C.rhythmFor({
		name: '25/5 Pomodoro',
		work_minutes: 25,
		break_minutes: 5,
		long_break_minutes: 15,
		long_break_after: 4,
	});
	const fresh = C.rhythmFor({ name: '50/10', work_minutes: 50, break_minutes: 10 });
	C.pendingRhythms.set(form, fresh.rhythm);
	const other = C.addPendingRhythm(form, { rhythm: 'pomo' });
	C.pendingRhythms.set(form, fresh.rhythm);
	const added = C.addPendingRhythm(form, { rhythm: '50-10' });

	// Assert
	assert.deepStrictEqual(calendars, [
		{ value: 'work', text: 'work – Work' },
		{ value: 'b', text: 'b – /c/b/' },
	]);
	assert.deepStrictEqual(lists, [
		{ value: 'inbox', text: 'inbox – Inbox' },
		{ value: 'all', text: 'all – picker_all_lists' },
	]);
	assert.deepStrictEqual(
		C.sortAZ(calendars, (c) => c.value).map((c) => c.value),
		['b', 'work'],
		'A–Z by ID',
	);
	assert.ok(
		byName('calendars').choices && byName('task_lists').choices && byName('rhythm').rhythms,
		'the fields offer them',
	);
	assert.ok(!byName('calendars').options && !byName('task_lists').options, 'no second list to pick from');
	assert.deepStrictEqual([pomodoro.exists, pomodoro.rhythm.id], [true, 'pomo'], 'the same minutes reuse a rhythm');
	assert.deepStrictEqual([fresh.exists, fresh.rhythm], [false, { id: '50-10', work_minutes: 50, break_minutes: 10 }]);
	assert.strictEqual(other, false, 'not added if the context names another rhythm');
	assert.strictEqual(added, true);
	assert.deepStrictEqual(
		RC.config.instance.planning.rhythms.map((r) => r.id),
		['pomo', '50-10'],
	);
	assert.strictEqual(C.addPendingRhythm(form, { rhythm: '50-10' }), false, 'added once');
	RC.config.instance = { schema_version: 3, timezone: 'UTC' };
	C.pendingRhythms.set(form, fresh.rhythm);
	assert.strictEqual(C.addPendingRhythm(form, { rhythm: '50-10' }), true, 'also without planning settings yet');
	assert.deepStrictEqual(RC.config.instance.planning, { rhythms: [fresh.rhythm] });
	const texts = JSON.parse(fs.readFileSync(path.join(ui, 'site', 'assets', 'i18n', 'en.json'), 'utf8'));
	[
		'choices_calendars',
		'choices_no_calendars',
		'choices_task_lists',
		'choices_no_task_lists',
		'choice_unknown',
		'rhythm_label',
		'rhythm_choose',
		'rhythm_none',
		'rhythm_from_template',
		'rhythm_create',
		'rhythm_pending',
	].forEach((key) => assert.ok(texts[key], key + ' has a text'));
	console.log('advanced context options ok');
}
