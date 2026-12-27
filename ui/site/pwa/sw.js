/* Recupero task area: the service worker. It keeps the app shell (the
   pages, scripts, styles and markdown-pages.js with its libraries) so the
   task area opens without a network, and says there that it is offline.
   Answers of /api are never kept and never answered from here: tasks are
   read and changed online only, and nothing is written later.

   The network comes first, so a new version of the shell is used as soon
   as it can be loaded; the kept copy is only for when it cannot. */
'use strict';

const CACHE_PREFIX = 'recupero-shell-';
const CACHE = CACHE_PREFIX + 'v1';

/* The app shell, relative to this file (pwa/). */
const SHELL = [
	'./',
	'README.md',
	'header.md',
	'footer.md',
	'menu.json',
	'tasks.js',
	'pwa.js',
	'manifest.webmanifest',
	'../markdown-pages.js',
	'../assets/vendor/showdown/showdown.min.js',
	'../assets/vendor/dompurify/purify.min.js',
	'../assets/vendor/showdown-forms/showdown-forms.js',
	'../assets/setup.js',
	'../assets/entry.js',
	'../assets/api.js',
	'../assets/help.js',
	'../assets/version.js',
	'../assets/app.css',
	'../assets/favicon.svg',
	'../assets/icons/apple-touch-icon.png',
	'../assets/icons/icon-192.png',
	'../assets/icons/icon-512.png',
	'../assets/icons/icon-maskable-192.png',
	'../assets/icons/icon-maskable-512.png',
	'../assets/i18n/en.json',
	'../assets/fonts/inter-latin-wght-normal.woff2',
	'../assets/fonts/ibm-plex-mono-latin-400-normal.woff2',
];

/* The shell's absolute URLs for a service worker with this scope. */
function shellUrls(scope) {
	return SHELL.map((path) => new URL(path, scope).href);
}

/* The key a request is kept under, or null if it is not part of the shell:
   only GET of this origin, never /api; the page itself with any query
   (?page=…) or as index.html is the scope's own URL. */
function cacheKey(request, scope) {
	if (request.method !== 'GET') return null;
	const url = new URL(request.url);
	const base = new URL(scope);
	if (url.origin !== base.origin || url.pathname.startsWith('/api/')) return null;
	if (url.pathname === base.pathname || url.pathname === base.pathname + 'index.html') return base.href;
	url.search = '';
	url.hash = '';
	return shellUrls(scope).includes(url.href) ? url.href : null;
}

self.RecuperoShell = { CACHE: CACHE, SHELL: SHELL, shellUrls: shellUrls, cacheKey: cacheKey };

self.addEventListener('install', (/** @type {any} */ event) => {
	// One file that cannot be loaded does not stop the rest.
	event.waitUntil(
		caches
			.open(CACHE)
			.then((cache) =>
				Promise.all(shellUrls(self.registration.scope).map((url) => cache.add(url).catch(() => undefined))),
			)
			.then(() => self.skipWaiting()),
	);
});

self.addEventListener('activate', (/** @type {any} */ event) => {
	event.waitUntil(
		caches
			.keys()
			.then((keys) =>
				Promise.all(
					keys.filter((key) => key.startsWith(CACHE_PREFIX) && key !== CACHE).map((key) => caches.delete(key)),
				),
			)
			.then(() => self.clients.claim()),
	);
});

self.addEventListener('fetch', (/** @type {any} */ event) => {
	const key = cacheKey(event.request, self.registration.scope);
	if (!key) return;
	event.respondWith(
		fetch(event.request)
			.then((response) => {
				if (response.ok && response.type === 'basic') {
					const copy = response.clone();
					event.waitUntil(caches.open(CACHE).then((cache) => cache.put(key, copy)));
				}
				return response;
			})
			.catch(() => caches.match(key).then((kept) => kept || Response.error())),
	);
});
