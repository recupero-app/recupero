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
global.RC = { t: (k) => k, onPage() {}, config: { instance: null }, el() { return {}; }, button() { return {}; }, clone: (v) => (v === undefined ? undefined : JSON.parse(JSON.stringify(v))) };
require('vm').runInThisContext(fs.readFileSync(path.join(ui, 'site', 'assets', 'configui.js'), 'utf8'), { filename: 'configui.js' });
const C = RC.configui;

function fakeForm(fields) {
	const els = {};
	fields.forEach((f) => {
		if (f.type === 'bool') els[f.name] = [{ type: 'checkbox', checked: false }];
		else if (f.name === 'role') els[f.name] = ['busy', 'target'].map((v) => ({ type: 'radio', value: v, checked: false }));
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
	Object.entries(C.specs).forEach(([page, sections]) => sections.forEach((s) => {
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
	}));
	console.log(name + ': ' + n + ' sections/items round-trip');
}

const full = {
	schema_version: 3, timezone: 'Europe/Berlin',
	accounts: [{ type: 'caldav', id: 'home', url: 'https://dav.example.org/', username: 'me', password: { secret_file: 'home_pw' } }],
	task_sources: [{ id: 'todo', account: 'home', collection: '/cal/todo/' }, { id: 'all', account: 'home' }],
	calendars: [{ id: 'main', account: 'home', collection: '/cal/main/', role: 'target' }, { id: 'b', account: 'home', collection: '/cal/b/', role: 'busy', busy: 'always' }],
	planning: {
		horizon_days: 21, buffer_minutes: 0, split: { enabled: false },
		rhythms: [{ id: 'pomo', work_minutes: 25, break_minutes: 5, long_break_minutes: 15, long_break_after: 4 }, { id: 'p2', work_minutes: 50, break_minutes: 10, long_break_minutes: null }],
		contexts: [
			{ id: 'work', default: true, hours: { mon: { windows: [{ start: '08:00', end: '12:00' }, { start: '13:00', end: '24:00' }], max_minutes: 480 }, tue: null, sun: { windows: [] } }, calendars: ['main'], task_sources: ['todo'], event_categories: ['Work'], task_categories: ['job'], rhythm: 'pomo' },
			{ id: 'home', hours: {}, rhythm: null },
		],
		categories: [{ name: 'Errand', duration_minutes: 20, priority: 3, split: false, rhythm: 'pomo' }, { name: 'x', split: null }],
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
assert.deepStrictEqual(C.textToHours('8:00-12:00, 13:00-24:00 / 480'), { windows: [{ start: '08:00', end: '12:00' }, { start: '13:00', end: '24:00' }], max_minutes: 480 });
['25:00-26:00', '12:00-08:00', '08:00-12:00, 11:00-13:00', '08:00-12:00 / 0', '08:00-12:00 / 2000', '08:00-12:00 / 1 / 2', '08:60-09:00', '24:30-24:45']
	.forEach((bad) => assert.throws(() => C.textToHours(bad), bad));
console.log('hours ok');
// A changed field is written; a new calendar gets its role; defaults typed in stay out.
{
	RC.config.instance = { schema_version: 3, timezone: 'UTC', calendars: [{ id: 'a', account: 'x', collection: '/a/', role: 'target' }] };
	const s = C.specs.sources[1];
	const form = fakeForm(s.fields);
	C.fillForm(form, s, {});
	form.querySelectorAll('[name="id"]')[0].value = 'b';
	form.querySelectorAll('[name="account"]')[0].value = 'x';
	form.querySelectorAll('[name="collection"]')[0].value = '/b/';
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
	console.log('edits ok');
}

// A connection test names a saved, unchanged account by id; anything else
// needs a password typed for the test, and never pairs a URL with a secret file.
{
	const saved = { accounts: [{ type: 'caldav', id: 'home', url: 'https://dav.example/', username: 'u', password: { secret_file: 'home_pw' } }] };
	const home = RC.clone(saved.accounts[0]);
	assert.deepStrictEqual(C.savedTest(home, saved), { account: 'home' });
	assert.strictEqual(C.savedTest(Object.assign({}, home, { url: 'https://elsewhere.example/' }), saved), null);
	assert.strictEqual(C.savedTest(Object.assign({}, home, { username: 'v' }), saved), null);
	assert.strictEqual(C.savedTest(Object.assign({}, home, { password: { secret_file: 'other_pw' } }), saved), null);
	assert.strictEqual(C.savedTest(Object.assign({}, home, { id: 'new' }), saved), null);
	assert.strictEqual(C.savedTest(home, null), null);
	const request = C.newTest(Object.assign({}, home, { url: 'https://elsewhere.example/' }), 'typed');
	assert.deepStrictEqual(request, { new_account: { url: 'https://elsewhere.example/', username: 'u', password: 'typed' } });
	assert.ok(!JSON.stringify(request).includes('secret_file'));
	console.log('connection test requests ok');
}
