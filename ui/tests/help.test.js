// Checks the hints of help.js without a browser: every page of the menu has
// hints and a link into the documentation, pages with forms end with the
// note on Apply, and every text exists. tests/layout.test.mjs checks the
// button itself in browsers.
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
global.RC = {
	texts: texts,
	t: (key) => (Object.prototype.hasOwnProperty.call(texts, key) ? texts[key] : key),
	el: (tag, attrs) => ({ tag: tag, text: attrs && attrs.text }),
	onPage() {},
};
require('vm').runInThisContext(fs.readFileSync(path.join(site, 'assets', 'help.js'), 'utf8'), { filename: 'help.js' });
const help = RC.help;

const menu = JSON.parse(fs.readFileSync(path.join(site, 'menu.json'), 'utf8')).main;
const pages = menu.map((item) => (item.page === undefined ? '' : item.page));
const markdown = (page) =>
	fs.readFileSync(path.join(site, page ? path.join('pages', page + '.md') : 'README.md'), 'utf8');

test('every page of the menu has hints and a link into the documentation', () => {
	pages.forEach((page) => {
		// Act
		const content = help.content(page);

		// Assert
		assert.ok(content, 'hints for page "' + page + '"');
		assert.ok(content.hints.length >= 2, 'at least two hints for page "' + page + '"');
		content.hints.forEach((hint) => {
			assert.strictEqual(typeof hint, 'string', page);
			assert.ok(hint.length > 20 && hint.length <= 300, 'short hint on page "' + page + '": ' + hint);
		});
		assert.match(
			content.docs,
			/^https:\/\/recupero-app\.github\.io\/docs\/\?page=(configuration|ui|operation|installation)#[a-z0-9-]+$/,
			page,
		);
	});
});

test('pages with forms, and only those, end with the note on Apply', () => {
	pages.forEach((page) => {
		// Arrange
		const hasForm = markdown(page).includes(':::form');

		// Act
		const hints = help.content(page).hints;

		// Assert
		assert.strictEqual(hints[hints.length - 1] === texts.help_apply, hasForm, page);
	});
});

test('every page of help.js is in the menu, and its texts exist', () => {
	Object.entries(help.pages).forEach(([page, spec]) => {
		assert.ok(pages.includes(page), 'page "' + page + '" in menu.json');
		assert.ok(Array.isArray(texts[spec.hints]), spec.hints + ' in en.json');
	});
	['help_toggle', 'help_title', 'help_docs', 'help_apply'].forEach((key) =>
		assert.strictEqual(typeof texts[key], 'string', key),
	);
});

test('a page without hints gets no help', () => {
	assert.strictEqual(help.content('no-such-page'), null);
});

test('**…** in a hint becomes bold, the rest stays text', () => {
	// Act
	const nodes = help.hintNodes('**Buffer** is kept around **every** block');

	// Assert
	assert.deepStrictEqual(nodes, [
		{ tag: 'b', text: 'Buffer' },
		' is kept around ',
		{ tag: 'b', text: 'every' },
		' block',
	]);
});

test('the bold markers of every hint are paired', () => {
	pages.forEach((page) =>
		help.content(page).hints.forEach((hint) => {
			assert.strictEqual((hint.match(/\*\*/g) || []).length % 2, 0, hint);
		}),
	);
});

test('every page of the task area has hints, its own, and a link into the documentation', () => {
	const taskMenu = JSON.parse(fs.readFileSync(path.join(site, 'pwa', 'menu.json'), 'utf8')).main;
	taskMenu
		.map((item) => (item.page === undefined ? '' : item.page))
		.forEach((page) => {
			// Act
			const content = help.content(page, 'tasks');

			// Assert
			assert.ok(content && content.hints.length >= 2, 'hints for task page "' + page + '"');
			assert.notDeepStrictEqual(content.hints, help.content(page).hints, "not the configuration's");
			assert.ok(!content.hints.includes(texts.help_apply), 'no Apply in the task area');
			content.hints.forEach((hint) => assert.ok(hint.length > 20 && hint.length <= 300, hint));
			assert.match(content.docs, /^https:\/\/recupero-app\.github\.io\/docs\/\?page=ui#tasks$/);
		});
	Object.values(help.taskPages).forEach((spec) => assert.ok(Array.isArray(texts[spec.hints]), spec.hints));
});
