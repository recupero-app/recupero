// Loads the scripts of the configuration UI against the fake DOM, with a
// stubbed fetch and sessionStorage. Each call starts a fresh page.
'use strict';
const fs = require('fs');
const path = require('path');
const vm = require('vm');
const { createDocument } = require('./dom.js');

const assets = path.join(__dirname, '..', '..', 'site', 'assets');
const scripts = new Map();

function run(name) {
	if (!scripts.has(name))
		scripts.set(name, new vm.Script(fs.readFileSync(path.join(assets, name), 'utf8'), { filename: name }));
	scripts.get(name).runInThisContext();
}

// configui.js and the files it is split into, in the order the page loads them.
const CONFIGUI = [
	'configui-values.js',
	'configui-specs.js',
	'configui-changes.js',
	'configui-choices.js',
	'configui-hours.js',
	'configui.js',
];

function memoryStorage() {
	const store = new Map();
	return {
		getItem: (k) => (store.has(k) ? store.get(k) : null),
		setItem: (k, v) => {
			store.set(k, String(v));
		},
		removeItem: (k) => {
			store.delete(k);
		},
		clear: () => store.clear(),
	};
}

/* Lets pending promises, such as those of a click, finish. */
const settle = () => new Promise((resolve) => setImmediate(resolve));

/* `routes`: "METHOD /path" → [status, data], or a function of the request
   body that returns that. The session and the texts answer by default.
   `storage` keeps a draft over several pages. */
async function loadUi(options) {
	const opts = Object.assign({ page: '', files: [], routes: {} }, options);
	opts.storage = opts.storage || memoryStorage();
	const routes = Object.assign(
		{
			'GET /api/session': [200, { auth: 'totp', authenticated: true, csrf: 'token' }],
		},
		opts.routes,
	);
	const requests = [];
	const document = createDocument();
	const location = {
		search: opts.page ? '?page=' + opts.page : '',
		href: '',
		reloaded: 0,
		reload() {
			location.reloaded += 1;
		},
		replace(url) {
			location.href = url;
		},
	};

	global.window = global;
	const onWindow = createDocument();
	global.addEventListener = (type, listener) => onWindow.addEventListener(type, listener);
	global.location = location;
	global.document = document;
	global.sessionStorage = opts.storage;
	global.CSS = { escape: (s) => s };
	global.confirm = () => true;
	global.fetch = async (url, init) => {
		if (url.endsWith('.json')) return { status: 200, json: async () => ({}) };
		const method = init?.method || 'GET';
		const body = init?.body ? JSON.parse(init.body) : undefined;
		requests.push({ method: method, url: url, headers: init.headers, body: body });
		const route = routes[method + ' ' + url];
		const [status, data] = typeof route === 'function' ? route(body) : route || [404, { error: 'no route' }];
		return { status: status, json: async () => JSON.parse(JSON.stringify(data)) };
	};

	['entry.js', 'api.js'].concat(opts.files.flatMap((f) => (f === 'configui.js' ? CONFIGUI : f))).forEach(run);
	const RC = window.RC;
	await RC.ready;
	return {
		RC: RC,
		window: onWindow,
		document: document,
		location: location,
		storage: opts.storage,
		requests: requests,
		routes: routes,
	};
}

/* The answer of GET /api/config for a saved `instance`. */
const fileOf = (instance, hash) => [
	200,
	{
		exists: true,
		hash: hash || 'hash-1',
		text: JSON.stringify(instance),
		instance: instance,
		error: null,
		schema_version: 4,
	},
];

module.exports = { CONFIGUI, loadUi, fileOf, memoryStorage, settle };
