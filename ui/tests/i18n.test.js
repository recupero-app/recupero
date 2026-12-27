'use strict';
const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const path = require('node:path');
const { loadUi } = require('./helpers/ui.js');

const site = path.join(__dirname, '..', 'site');
const read = (file) => fs.readFileSync(path.join(site, file), 'utf8');
const texts = JSON.parse(read('assets/i18n/en.json'));
const scripts = ['assets', 'pwa'].flatMap((dir) =>
	fs
		.readdirSync(path.join(site, dir))
		.filter((name) => name.endsWith('.js'))
		.map((name) => dir + '/' + name),
);
const code = scripts.map(read).join('\n');
const shells = ['index.html', 'pwa/index.html'].map(read).join('\n');

const literals = new Set(
	[...code.matchAll(/'([A-Za-z0-9_-]+)'/g)]
		.map((m) => m[1])
		.concat([...shells.matchAll(/data-rc-t="([^"]+)"/g)].map((m) => m[1])),
);

test('every text the scripts name is in the language file', () => {
	const named = [...code.matchAll(/\bt\('([A-Za-z0-9_]+)'\s*[,)]/g), ...shells.matchAll(/data-rc-t="([^"]+)"/g)].map(
		(m) => m[1],
	);
	assert.deepStrictEqual(
		[...new Set(named)].filter((key) => !(key in texts)),
		[],
	);
});

test('every text of the language file is used', () => {
	// Keys put together at run time: 'page_' + page, key + '_less'.
	const prefixes = [...code.matchAll(/'([a-z_]+_)' \+/g)].map((m) => m[1]);
	const suffixes = [...code.matchAll(/'(_[a-z]+)'/g)].map((m) => m[1]);
	const used = (key) =>
		literals.has(key) ||
		prefixes.some((p) => key.startsWith(p)) ||
		suffixes.some((s) => key.endsWith(s) && literals.has(key.slice(0, -s.length)));
	assert.deepStrictEqual(
		Object.keys(texts).filter((key) => key !== '_comment' && !used(key)),
		[],
	);
});

test('the scripts write no text of their own', () => {
	const own =
		/(?:\b(?:text|title|placeholder|alt)|'aria-label'): '[^']*[A-Za-z]{2}[^']*'|(?:confirm|alert|prompt)\('|\+ ' [a-z]{1,5}'/g;
	const found = scripts.flatMap((file) => (read(file).match(own) || []).map((m) => file + ': ' + m));
	// The name of the file itself, not a word of a language.
	assert.deepStrictEqual(found, ["assets/views.js: 'aria-label': 'instance.json'"]);
});

test('a text that counts takes the form of its number', async () => {
	const { RC } = await loadUi();
	RC.texts = texts;
	assert.strictEqual(RC.t('preview_days', { count: 1 }), '1 day');
	assert.strictEqual(RC.t('preview_days', { count: 2 }), '2 days');
});

test('another language is chosen by the browser and falls back to English', async () => {
	const { RC, document } = await loadUi();
	// A partial language that exists in this test only.
	const files = {
		en: { apply: 'Apply', cancel: 'Cancel', days: { one: '{count} day', other: '{count} days' } },
		pl: { apply: 'Zastosuj', days: { one: '{count} dzień', few: '{count} dni', other: '{count} dnia' } },
	};
	global.fetch = async (url) => ({ status: 200, json: async () => files[url.match(/i18n\/(.+)\.json/)[1]] });
	const before = window.MarkdownPages;
	window.MarkdownPages = { chooseLanguage: (o) => ({ lang: o.languages.includes('pl') ? 'pl' : o.languages[0] }) };
	try {
		RC.setLanguage(['en', 'pl']);
		await RC.loadTexts();
	} finally {
		window.MarkdownPages = before;
	}
	assert.strictEqual(document.documentElement.lang, 'pl');
	assert.strictEqual(RC.t('apply'), 'Zastosuj');
	assert.strictEqual(RC.t('cancel'), 'Cancel');
	assert.strictEqual(RC.t('days', { count: 1 }), '1 dzień');
	assert.strictEqual(RC.t('days', { count: 3 }), '3 dni');
});
