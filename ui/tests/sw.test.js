// Checks the service worker of the task area (pwa/sw.js) without a
// browser: it keeps the app shell, every file of which is in the site or
// the assembled renderer, and never an answer of /api.
//
//   npm test   (in ui/; needs Node.js only)
'use strict';
const fs = require('fs');
const path = require('path');
const assert = require('assert');
const { test } = require('node:test');

const ui = path.join(__dirname, '..');
const site = path.join(ui, 'site');
const scope = 'https://recupero.example/pwa/';
const listeners = {};
global.self = {
	addEventListener: (name, fn) => {
		listeners[name] = fn;
	},
	registration: { scope: scope },
};
require('vm').runInThisContext(fs.readFileSync(path.join(site, 'pwa', 'sw.js'), 'utf8'), { filename: 'sw.js' });
const shell = self.RecuperoShell;

const get = (url, method) => ({ url: url, method: method || 'GET' });

test('it listens for install, activate and fetch', () => {
	assert.deepStrictEqual(Object.keys(listeners).sort(), ['activate', 'fetch', 'install']);
});

test('every file of the shell is in the site, or comes from the renderer', () => {
	// Files assemble.sh copies from node_modules/markdown-pages.
	const renderer = path.join(ui, 'node_modules', 'markdown-pages');
	shell.shellUrls(scope).forEach((url) => {
		const rel = new URL(url).pathname.replace(/^\//, '');
		if (rel === 'pwa/') return;
		const inSite = fs.existsSync(path.join(site, rel));
		const fromRenderer = rel === 'markdown-pages.js' || rel.startsWith('assets/vendor/');
		assert.ok(inSite || (fromRenderer && fs.existsSync(path.join(renderer, rel))), rel);
	});
});

test('the page itself is kept under one key, with or without a query', () => {
	[scope, scope + '?page=x', scope + 'index.html'].forEach((url) =>
		assert.strictEqual(shell.cacheKey(get(url), scope), scope, url),
	);
});

test('shell files are kept, other files and other sites are not', () => {
	assert.strictEqual(shell.cacheKey(get(scope + 'tasks.js'), scope), scope + 'tasks.js');
	assert.strictEqual(
		shell.cacheKey(get('https://recupero.example/assets/app.css?v=2'), scope),
		'https://recupero.example/assets/app.css',
	);
	assert.strictEqual(shell.cacheKey(get('https://recupero.example/assets/configui.js'), scope), null);
	assert.strictEqual(shell.cacheKey(get('https://elsewhere.example/pwa/tasks.js'), scope), null);
});

test('answers of the API and changes are never kept', () => {
	['/api/tasks', '/api/session', '/api/config', '/api/tasks/t%401/controls'].forEach((p) => {
		assert.strictEqual(shell.cacheKey(get('https://recupero.example' + p), scope), null, p);
	});
	assert.strictEqual(shell.cacheKey(get(scope + 'tasks.js', 'PUT'), scope), null);
	assert.strictEqual(shell.cacheKey(get(scope, 'POST'), scope), null);
});

test('the manifest offers PNG icons of 192 and 512 pixels, also maskable, all in the shell', () => {
	// Arrange
	const manifest = JSON.parse(fs.readFileSync(path.join(site, 'pwa', 'manifest.webmanifest'), 'utf8'));
	const urls = shell.shellUrls(scope);
	const png = manifest.icons.filter((icon) => icon.type === 'image/png');

	// Act
	const sizes = png.map((icon) => {
		const bytes = fs.readFileSync(path.join(site, new URL(icon.src, scope).pathname));
		assert.ok(urls.includes(new URL(icon.src, scope).href), icon.src);
		assert.strictEqual(bytes.toString('latin1', 1, 4), 'PNG', icon.src);
		// The IHDR chunk: width and height, big-endian, at bytes 16 and 20.
		assert.strictEqual(bytes.readUInt32BE(16) + 'x' + bytes.readUInt32BE(20), icon.sizes, icon.src);
		return (icon.purpose || 'any') + ' ' + icon.sizes;
	});

	// Assert
	assert.deepStrictEqual(sizes.sort(), ['any 192x192', 'any 512x512', 'maskable 192x192', 'maskable 512x512']);
});

test('the apple-touch-icon is a PNG of 180 pixels', () => {
	const html = fs.readFileSync(path.join(site, 'pwa', 'index.html'), 'utf8');
	const href = /<link rel="apple-touch-icon" href="([^"]+)">/.exec(html)[1];
	const bytes = fs.readFileSync(path.join(site, new URL(href, scope).pathname));
	assert.strictEqual(bytes.readUInt32BE(16) + 'x' + bytes.readUInt32BE(20), '180x180');
});

test('every script and style the task page loads is in the shell', () => {
	const html = fs.readFileSync(path.join(site, 'pwa', 'index.html'), 'utf8');
	const refs = [...html.matchAll(/(?:src|href)="([^"#]+)"/g)].map((m) => new URL(m[1], scope).href);
	const urls = shell.shellUrls(scope);
	refs.forEach((ref) => assert.ok(urls.includes(ref), ref));
});

test('the installed app keeps its identity and has the login and the settings in its scope', () => {
	// Arrange
	const file = scope + 'manifest.webmanifest';
	const manifest = JSON.parse(fs.readFileSync(path.join(site, 'pwa', 'manifest.webmanifest'), 'utf8'));

	// Act
	const appScope = new URL(manifest.scope, file).href;

	// Assert: `id` is read against the origin of `start_url`, so it stays as it was.
	assert.deepStrictEqual([manifest.id, manifest.start_url], ['./', './']);
	['', '?page=login', 'pwa/'].forEach((p) => assert.ok(new URL(p, appScope).href.startsWith(appScope), p));
	assert.strictEqual(appScope, new URL('/', file).href);
	[manifest.theme_color, manifest.background_color].forEach((colour) => assert.match(colour, /^#[0-9a-f]{6}$/));
});
