/* Recupero UI: talking to the backend, texts, the draft of the
   configuration being edited, and small DOM helpers. Everything goes to
   this site's own /api; nothing leaves the browser for anywhere else. */
(function () {
	'use strict';

	const RC = window.RC = {};
	const DRAFT_KEY = 'recupero-draft';
	RC.page = new URLSearchParams(window.location.search).get('page') || '';
	// The site's root, from where this script is (assets/): the same for the
	// configuration at / and the task area at /pwa/.
	RC.root = document.currentScript ? new URL('../', document.currentScript.src).pathname : '';
	// Which area this page belongs to: 'settings' (the configuration) or
	// 'tasks' (the task area, <html data-rc-area="tasks">).
	RC.area = document.documentElement.dataset.rcArea || 'settings';
	RC.loginUrl = RC.root + '?page=login';

	/* ---------- texts (i18n hook) ---------- */

	// All texts of the scripts live in assets/i18n/<lang>.json. English is
	// the only one so far; a translation is another file, chosen here.
	RC.lang = 'en';
	RC.texts = {};
	RC.t = function (key, vars) {
		const text = Object.prototype.hasOwnProperty.call(RC.texts, key) ? RC.texts[key] : key;
		return String(text).replace(/\{(\w+)\}/g, (m, name) => (vars && name in vars ? String(vars[name]) : m));
	};

	/* ---------- DOM ---------- */

	RC.el = function (tag, attrs, children) {
		const node = document.createElement(tag);
		Object.keys(attrs || {}).forEach((key) => {
			const value = attrs[key];
			if (value === undefined || value === null || value === false) return;
			if (key === 'text') node.textContent = value;
			else if (key === 'class') node.className = value;
			else if (key.startsWith('on')) node.addEventListener(key.slice(2), value);
			else node.setAttribute(key, value === true ? '' : value);
		});
		(children || []).forEach((child) => {
			if (child !== null && child !== undefined) {
				node.appendChild(typeof child === 'string' ? document.createTextNode(child) : child);
			}
		});
		return node;
	};

	RC.button = function (text, onclick, cls) {
		return RC.el('button', { type: 'button', class: cls || 'secondary', text: text, onclick: onclick });
	};

	RC.message = function (target, text, kind) {
		target.replaceChildren(RC.el('p', { class: 'rc-msg rc-' + (kind || 'info'), role: kind === 'error' ? 'alert' : 'status', text: text }));
	};

	RC.clone = (value) => (value === undefined ? undefined : JSON.parse(JSON.stringify(value)));

	RC.time = function (iso) {
		if (!iso) return RC.t('never');
		const date = new Date(iso);
		return isNaN(date) ? iso : date.toLocaleString();
	};

	/* ---------- backend ---------- */

	RC.session = { auth: 'totp', authenticated: false, csrf: null };

	RC.api = async function (method, path, body, extraHeaders) {
		const headers = Object.assign({}, extraHeaders);
		if (method !== 'GET') {
			headers['X-CSRF-Token'] = RC.session.csrf || '';
			if (body !== undefined) headers['Content-Type'] = 'application/json';
		}
		let response;
		try {
			response = await fetch(path, {
				method: method,
				headers: headers,
				credentials: 'same-origin',
				cache: 'no-store',
				body: body === undefined ? undefined : JSON.stringify(body),
			});
		} catch (e) {
			return { status: 0, data: { error: String(e) } };
		}
		let data = null;
		try {
			data = await response.json();
		} catch (e) {
			data = null;
		}
		if (response.status === 401 && RC.page !== 'login') {
			window.location.href = RC.loginUrl;
		}
		return { status: response.status, data: data };
	};

	/* The next step of an incomplete setup as a sentence with a link to it;
	   null once the worker can plan. */
	RC.setupHint = function () {
		const step = window.RecuperoEntry.missingStep(RC.config.file);
		if (!step) return null;
		return RC.el('p', { class: 'rc-msg rc-warn' }, [
			RC.t('setup_missing') + ' ',
			RC.el('a', { href: RC.root + '?page=' + step.page, text: RC.t('setup_' + step.id) }),
		]);
	};

	/* ---------- the configuration being edited ---------- */

	// The draft survives page changes (sessionStorage), so several pages can
	// be edited and saved at once. It remembers the hash of the file it
	// started from, to notice changes made meanwhile. `broken` is the problem
	// of a file that cannot be read as a configuration.
	RC.config = { file: null, instance: null, base: null, dirty: false, broken: null };

	function defaultTimezone() {
		try {
			return Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
		} catch (e) {
			return 'UTC';
		}
	}

	RC.emptyInstance = () => ({ schema_version: 4, timezone: defaultTimezone() });

	RC.loadConfig = async function () {
		const { status, data } = await RC.api('GET', '/api/config');
		if (status !== 200) return null;
		RC.config.file = data;
		let draft = null;
		try {
			draft = JSON.parse(sessionStorage.getItem(DRAFT_KEY) || 'null');
		} catch (e) {
			draft = null;
		}
		const readable = !!data.instance && typeof data.instance === 'object' && !Array.isArray(data.instance);
		// A file that is there but unreadable must not look like a new
		// installation. The forms stay off, and a draft waits for the repair.
		RC.config.broken = data.exists && !readable ? data.error || { message: '' } : null;
		const fromFile = readable ? data.instance : RC.emptyInstance();
		if (draft && draft.instance && !RC.config.broken) {
			RC.config.instance = draft.instance;
			RC.config.base = draft.base === undefined ? null : draft.base;
			RC.config.dirty = true;
		} else {
			RC.config.instance = RC.clone(fromFile);
			RC.config.base = data.hash || null;
			RC.config.dirty = false;
		}
		if (RC.config.instance.schema_version !== undefined && RC.config.instance.schema_version < data.schema_version) {
			RC.config.instance.schema_version = data.schema_version;
		}
		return data;
	};

	RC.changed = function () {
		if (RC.config.broken) return;
		RC.config.dirty = true;
		sessionStorage.setItem(DRAFT_KEY, JSON.stringify({ base: RC.config.base, instance: RC.config.instance }));
		RC.renderBar();
	};

	RC.discard = function () {
		sessionStorage.removeItem(DRAFT_KEY);
		window.location.reload();
	};

	RC.draftInstance = () => (RC.config.dirty ? RC.config.instance : null);

	/* Line-based difference of two texts (longest common subsequence). */
	RC.diff = function (a, b) {
		const x = String(a || '').split('\n');
		const y = String(b || '').split('\n');
		const n = x.length;
		const m = y.length;
		if (n * m > 4000000) {
			return [{ op: '-', text: '(too long to compare)' }];
		}
		const lcs = Array.from({ length: n + 1 }, () => new Uint32Array(m + 1));
		for (let i = n - 1; i >= 0; i--) {
			for (let j = m - 1; j >= 0; j--) {
				lcs[i][j] = x[i] === y[j] ? lcs[i + 1][j + 1] + 1 : Math.max(lcs[i + 1][j], lcs[i][j + 1]);
			}
		}
		const out = [];
		let i = 0;
		let j = 0;
		while (i < n || j < m) {
			if (i < n && j < m && x[i] === y[j]) {
				out.push({ op: ' ', text: x[i] });
				i++;
				j++;
			} else if (j < m && (i >= n || lcs[i][j + 1] >= lcs[i + 1][j])) {
				out.push({ op: '+', text: y[j++] });
			} else {
				out.push({ op: '-', text: x[i++] });
			}
		}
		return out;
	};

	RC.diffView = function (a, b) {
		const lines = RC.diff(a, b);
		// Unchanged runs are shortened to three lines of context.
		const keep = lines.map((l, k) => l.op !== ' ' || lines.slice(Math.max(0, k - 3), k + 4).some((o) => o.op !== ' '));
		const pre = RC.el('pre', { class: 'rc-diff' });
		let skipped = false;
		lines.forEach((line, k) => {
			if (!keep[k]) {
				if (!skipped) pre.appendChild(RC.el('span', { class: 'rc-skip', text: '…\n' }));
				skipped = true;
				return;
			}
			skipped = false;
			const cls = line.op === '+' ? 'rc-add' : line.op === '-' ? 'rc-del' : '';
			pre.appendChild(RC.el('span', { class: cls, text: line.op + ' ' + line.text + '\n' }));
		});
		return pre;
	};

	/* The text the backend writes for a configuration from the forms: keys
	   sorted, two spaces, a final line break. Differences against the file
	   then show what changed, not the order of keys. */
	const sorted = (value) => {
		if (Array.isArray(value)) return value.map(sorted);
		if (value === null || typeof value !== 'object') return value;
		return Object.keys(value).sort().reduce((out, key) => {
			out[key] = sorted(value[key]);
			return out;
		}, {});
	};
	RC.pretty = (value) => JSON.stringify(sorted(value), null, 2) + '\n';

	/* Saves the draft (or `text` from the JSON page). Shows conflicts with
	   a difference and "overwrite anyway". Resolves to true when saved. */
	RC.save = async function (target, options) {
		const opts = options || {};
		const body = opts.text !== undefined ? { text: opts.text } : { instance: RC.config.instance };
		body.base_hash = opts.base !== undefined ? opts.base : RC.config.base;
		if (opts.force) body.force = true;
		RC.message(target, RC.t('saving'));
		const { status, data } = await RC.api('PUT', '/api/config', body);
		if (status === 200) {
			// Repairing the file is no save of the draft, which stays.
			if (!RC.config.broken) sessionStorage.removeItem(DRAFT_KEY);
			RC.config.broken = null;
			RC.config.base = data.hash;
			RC.config.dirty = false;
			RC.message(target, RC.t('saved'), 'ok');
			RC.renderBar();
			if (opts.onSaved) opts.onSaved(data.hash);
			return true;
		}
		if (status === 422) {
			RC.message(target, data.path ? RC.t('invalid_at', { path: data.path, message: data.error }) : RC.t('invalid', { message: data.error }), 'error');
		} else if (status === 409) {
			const mine = opts.text !== undefined ? opts.text : RC.pretty(RC.config.instance);
			target.replaceChildren(
				RC.el('p', { class: 'rc-msg rc-error', role: 'alert', text: RC.t('conflict') }),
				RC.diffView(data.current.text || '', mine),
				RC.el('div', { class: 'rc-actions' }, [
					RC.button(RC.t('overwrite'), () => RC.save(target, Object.assign({}, opts, { force: true, base: data.current.hash || null })), 'contrast'),
					RC.button(RC.t('discard'), RC.discard),
				]),
			);
		} else {
			RC.message(target, RC.t('invalid', { message: (data && data.error) || status }), 'error');
		}
		return false;
	};

	/* The bar above every page while there are unsaved changes. */
	RC.renderBar = function () {
		const bar = document.getElementById('rc-bar');
		if (!bar) return;
		if (RC.config.broken && RC.page !== 'login') {
			const problem = RC.config.broken;
			const message = (problem.path ? problem.path + ': ' : '') + problem.message;
			bar.replaceChildren(
				RC.el('p', { class: 'rc-msg rc-error', role: 'alert', text: RC.t('file_broken', { message: message }) }),
				RC.el('div', { class: 'rc-actions' }, [
					RC.el('a', { href: '?page=json', role: 'button', class: 'secondary', text: RC.t('file_repair') }),
					RC.el('a', { href: '?page=history', role: 'button', class: 'secondary', text: RC.t('file_history') }),
				]),
			);
			bar.hidden = false;
			return;
		}
		if (!RC.config.dirty) {
			// "Not saved yet" next to a form is out of date once saved; the
			// bar, with its own message, goes away.
			document.querySelectorAll('.rc-applied').forEach((note) => {
				if (note.firstChild) RC.message(note, RC.t('saved'), 'ok');
			});
		}
		if (!RC.config.dirty || RC.page === 'json' || RC.page === 'login') {
			bar.hidden = true;
			return;
		}
		const file = RC.config.file || {};
		const baseChanged = (file.hash || null) !== RC.config.base;
		const out = RC.el('div', { class: 'rc-bar-out' });
		bar.replaceChildren(
			RC.el('p', { text: RC.t(baseChanged ? 'unsaved_base_changed' : 'unsaved') }),
			RC.el('div', { class: 'rc-actions' }, [
				RC.el('button', { type: 'button', id: 'rc-save', text: RC.t('save_file'), onclick: () => RC.save(out, { onSaved: () => { RC.config.file.hash = RC.config.base; RC.renderBar(); } }) }),
				RC.el('a', { href: '?page=preview', role: 'button', class: 'secondary', text: RC.t('preview') }),
				RC.button(RC.t('discard'), RC.discard),
			]),
			out,
		);
		bar.hidden = false;
	};

	/* ---------- start ---------- */

	// A settings page restored from the back/forward cache still holds the
	// draft as it was when left, and the next change would write that back:
	// load it again. The task area writes no draft and may hold typed edits.
	window.addEventListener('pageshow', (event) => {
		if (event.persisted && RC.area === 'settings') window.location.reload();
	});

	RC.ready = (async function () {
		try {
			const response = await fetch(RC.root + 'assets/i18n/' + RC.lang + '.json', { cache: 'no-cache' });
			RC.texts = await response.json();
		} catch (e) {
			RC.texts = {};
		}
		const { status, data } = await RC.api('GET', '/api/session');
		if (status === 200 && data) RC.session = data;
		// Not reachable (offline): stay on the page, which says so, rather
		// than going to a login page that cannot load either.
		RC.offline = status === 0;
		if (RC.offline) return;
		if (RC.session.auth !== 'none' && !RC.session.authenticated) {
			if (RC.page !== 'login' || RC.area !== 'settings') window.location.href = RC.loginUrl;
			return;
		}
		const first = window.RecuperoEntry.firstPage(sessionStorage);
		if (RC.page === 'login' && RC.area === 'settings') return;
		const file = await RC.loadConfig();
		// A visit starts in the PWA area once the setup is complete, else on
		// the Status page. Later in the visit both can be opened.
		const complete = !window.RecuperoEntry.missingStep(file);
		if (RC.area === 'tasks') {
			if (first && file && !complete) {
				window.location.replace(RC.root);
				await new Promise(() => {});
			}
			return;
		}
		if (first && RC.page === '' && complete) {
			window.location.replace('pwa/');
			await new Promise(() => {});
		}
	})();

	/* Calls `fn` once the page's main region is rendered and RC is ready. */
	RC.onPage = function (fn) {
		document.addEventListener('mdp:rendered', (event) => {
			if (event.detail && event.detail.region === 'main') {
				RC.ready.then(() => fn(document.getElementById('main'))).then(() => RC.renderBar());
			}
		});
	};
})();
