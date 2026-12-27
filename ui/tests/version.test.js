// Checks the versions below the page menu (version.js) without a browser:
// what is shown for the answers of /api/version, and that a worker without
// a version is "unknown" rather than an error. tests/layout.test.mjs checks
// where they sit in browsers.
//
//   npm test   (in ui/; needs Node.js only)
'use strict';
const fs = require('fs');
const path = require('path');
const assert = require('assert');
const { test } = require('node:test');

const site = path.join(__dirname, '..', 'site');
const texts = JSON.parse(fs.readFileSync(path.join(site, 'assets', 'i18n', 'en.json'), 'utf8'));

// A minimal DOM: elements with children, text and an id.
function element(tag, attrs, children) {
	const node = {
		tag: tag,
		id: attrs.id,
		className: attrs.class,
		text: attrs.text,
		children: (children || []).filter((c) => c !== null && c !== undefined),
		appendChild(child) {
			this.children.push(child);
			child.parent = this;
		},
		replaceWith(other) {
			const siblings = this.parent.children;
			siblings[siblings.indexOf(this)] = other;
			other.parent = this.parent;
		},
	};
	node.children.forEach((c) => {
		c.parent = node;
	});
	return node;
}

const sidebar = element('header', { id: 'sidebar' }, [element('nav', {})]);
const find = (node, id) => (node.id === id ? node : node.children.map((c) => find(c, id)).find(Boolean) || null);

global.window = global;
global.document = {
	getElementById: (id) => find(sidebar, id),
	addEventListener() {},
};
global.RC = {
	texts: texts,
	t: (key, vars) =>
		(Object.prototype.hasOwnProperty.call(texts, key) ? texts[key] : key).replace(/\{(\w+)\}/g, (m, name) =>
			vars && name in vars ? String(vars[name]) : m,
		),
	el: element,
	time: (iso) => 'T(' + iso + ')',
	ready: new Promise(() => {}),
	session: { auth: 'totp', authenticated: false },
};
require('vm').runInThisContext(fs.readFileSync(path.join(site, 'assets', 'version.js'), 'utf8'), {
	filename: 'version.js',
});
const version = RC.version;

test('both versions are shown, the same ones without a hint', () => {
	// Act
	const shown = version.lines({ web: '0.1.0', worker: '0.1.0' });

	// Assert
	assert.deepStrictEqual(shown, { web: 'Web: 0.1.0', worker: 'Worker: 0.1.0', reported: null, differ: false });
});

test('versions that differ get a hint', () => {
	// Act
	const shown = version.lines({ web: 'edge (fd52d75)', worker: 'edge (849c635)' });

	// Assert
	assert.strictEqual(shown.web, 'Web: edge (fd52d75)');
	assert.strictEqual(shown.worker, 'Worker: edge (849c635)');
	assert.strictEqual(shown.differ, true);
});

test('a worker without a version is unknown, and that is no difference', () => {
	[{ web: '0.1.0', worker: null }, { web: '0.1.0' }, { web: '0.1.0', worker: '' }, { web: '0.1.0', worker: 7 }].forEach(
		(answer) => {
			// Act
			const shown = version.lines(answer);

			// Assert
			assert.strictEqual(shown.worker, 'Worker: unknown', JSON.stringify(answer));
			assert.strictEqual(shown.differ, false, JSON.stringify(answer));
		},
	);
	assert.deepStrictEqual(version.lines({}), {
		web: 'Web: unknown',
		worker: 'Worker: unknown',
		reported: null,
		differ: false,
	});
});

test('the time the worker confirmed its version is shown, so a stale one shows', () => {
	// Act
	const shown = version.lines({ web: '0.1.0', worker: '0.1.0', worker_reported_at: '2026-12-11T10:05:00Z' });
	const unknown = version.lines({ web: '0.1.0', worker: null, worker_reported_at: '2026-12-11T10:05:00Z' });

	// Assert
	assert.deepStrictEqual(shown.reported, { iso: '2026-12-11T10:05:00Z', text: 'as of T(2026-12-11T10:05:00Z)' });
	assert.strictEqual(unknown.reported, null);
});

test('the versions go below the menu, once, as text', () => {
	// Arrange
	const answer = { web: '0.1.0', worker: '<b>0.0.9</b>', worker_reported_at: '2026-12-11T10:05:00Z' };

	// Act
	version.render(sidebar, answer);
	version.render(sidebar, answer);

	// Assert
	assert.strictEqual(sidebar.children.length, 2);
	const box = sidebar.children[1];
	assert.strictEqual(box.id, 'rc-version');
	assert.deepStrictEqual(
		box.children.map((c) => c.text),
		['Web: 0.1.0', 'Worker: <b>0.0.9</b>', 'as of T(2026-12-11T10:05:00Z)', 'Versions differ'],
	);
	assert.strictEqual(box.children[2].tag, 'time');
	assert.strictEqual(box.children[3].className, 'rc-version-differ');
});

test('every text of version.js exists', () => {
	['version_web', 'version_worker', 'version_unknown', 'version_reported', 'version_differ'].forEach((key) => {
		assert.strictEqual(typeof texts[key], 'string', key);
	});
});
