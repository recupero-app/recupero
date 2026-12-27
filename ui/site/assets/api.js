/* Recupero UI: talking to the backend, texts, the draft of the
   configuration being edited, and small DOM helpers. Everything goes to
   this site's own /api; nothing leaves the browser for anywhere else. */
(function () {
	'use strict';

	const RC = (window.RC = {});
	const DRAFT_KEY = 'recupero-draft';
	const REVERTED_KEY = 'recupero-reverted';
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
	// the only one so far; a translation is another file, named in setup.js.
	// The first language is the default and the fallback.
	RC.languages = ['en'];
	RC.texts = {};

	/* The language of the page: the stored choice, then the browser's, then
	   the default. The choice is made by the page library's rules, so the
	   Markdown pages follow the same ones. */
	RC.chooseLanguage = function (languages) {
		const pages = window.MarkdownPages;
		let stored = null;
		try {
			stored = localStorage.getItem('markdown-pages.language');
		} catch (e) {
			// Storage is switched off.
		}
		const choice =
			pages &&
			pages.chooseLanguage &&
			pages.chooseLanguage({
				languages: languages,
				search: window.location.search,
				stored: stored,
				remember: true,
				preferred: navigator.languages,
				detect: true,
			});
		return choice ? choice.lang : languages[0];
	};

	/* Sets the language of the scripts, the document and the dates. */
	RC.setLanguage = function (languages) {
		RC.languages = languages;
		RC.lang = RC.chooseLanguage(languages);
		document.documentElement.lang = RC.lang;
	};
	RC.setLanguage(window.RecuperoLanguages || RC.languages);

	/* A text with its {placeholders} filled. A text that counts has one form
	   per plural category, chosen by {count}: { "one": …, "other": … }. */
	RC.t = function (key, vars) {
		let text = Object.prototype.hasOwnProperty.call(RC.texts, key) ? RC.texts[key] : key;
		if (text && typeof text === 'object' && !Array.isArray(text)) {
			const form = new Intl.PluralRules(RC.lang).select(Number(vars && vars.count));
			text = Object.prototype.hasOwnProperty.call(text, form) ? text[form] : text.other;
		}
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

	/* A click or submit handler that runs one request at a time: the button
	   is disabled and marked busy until `run` is done. */
	RC.busy = function (run) {
		return async function (event) {
			const button = event && (event.submitter || event.currentTarget || event.target);
			if (!button) return run(event);
			if (button.disabled) return undefined;
			button.disabled = true;
			button.setAttribute('aria-busy', 'true');
			try {
				return await run(event);
			} finally {
				button.disabled = false;
				button.removeAttribute('aria-busy');
			}
		};
	};

	RC.button = function (text, onclick, cls) {
		return RC.el('button', { type: 'button', class: cls || 'secondary', text: text, onclick: onclick });
	};

	/* A screen reader announces changes of a live region that is there
	   already, not one that arrives filled. So status messages are read out
	   through this one, which stays in the page. */
	let live;
	function liveRegion() {
		if (!live && typeof document !== 'undefined' && document.body) {
			live = RC.el('p', { id: 'rc-live', class: 'rc-sr', role: 'status' });
			document.body.appendChild(live);
		}
		return live;
	}
	liveRegion();

	RC.say = function (text) {
		const region = liveRegion();
		if (!region) return;
		// Emptied first, so that the same text is read again.
		region.textContent = '';
		setTimeout(() => {
			region.textContent = text;
		}, 100);
	};

	/* An error is an alert, which is announced as it arrives. */
	RC.message = function (target, text, kind) {
		target.replaceChildren(
			RC.el('p', { class: 'rc-msg rc-' + (kind || 'info'), role: kind === 'error' ? 'alert' : null, text: text }),
		);
		if (kind !== 'error') RC.say(text);
	};

	RC.loading = function (target) {
		target.replaceChildren(RC.el('p', { class: 'rc-msg rc-info', 'aria-busy': 'true', text: RC.t('loading') }));
		RC.say(RC.t('loading'));
	};

	/* Why a request failed, as a sentence with the next step. `result` is
	   what RC.api resolved to. */
	RC.reason = function (result) {
		const { status, data, timeout } = result;
		if (status === 0) return RC.t(timeout ? 'fail_timeout' : 'fail_offline');
		if (status === 401) return RC.t('fail_session');
		if (status === 403) return RC.t('fail_forbidden');
		if (status === 429) return RC.t('fail_rate');
		// The server's own words say what is wrong, such as a worker that has not reported yet.
		if (status >= 500)
			return data && data.error
				? RC.t('fail_server_detail', { message: data.error, status: status })
				: RC.t('fail_server', { status: status });
		return (data && data.error) || String(status);
	};

	/* An error with a way out; `key` says what did not happen. */
	RC.failed = function (target, key, result, retry) {
		target.replaceChildren(
			...[
				RC.el('p', { class: 'rc-msg rc-error', role: 'alert', text: RC.t(key, { reason: RC.reason(result) }) }),
				retry ? RC.button(RC.t('try_again'), retry) : null,
			].filter(Boolean),
		);
	};

	/* A rejected configuration: the message and, where the path is known, a
	   link to the page that holds the field. */
	RC.invalid = function (target, data) {
		const where = data.path && RC.configui && RC.configui.locate(data.path, RC.config.instance);
		const text =
			!data.path || where
				? RC.t('invalid', { message: data.error })
				: RC.t('invalid_at', { path: data.path, message: data.error });
		target.replaceChildren(
			RC.el(
				'p',
				{ class: 'rc-msg rc-error', role: 'alert' },
				where
					? [
							text + ' ',
							RC.el('a', { href: RC.root + '?page=' + where.page, text: where.parts.join(' › ') }),
							' ',
							RC.el('small', { class: 'rc-muted', text: data.path }),
						]
					: [text],
			),
		);
	};

	RC.clone = (value) => (value === undefined ? undefined : JSON.parse(JSON.stringify(value)));

	/* ---------- dates and times ---------- */

	/* Every date on a page is written here: in the page's language, in the
	   time zone the instance plans in, the month as a word, without seconds.
	   A function takes an instant (ISO 8601) and, where the data brings its
	   own, the time zone to show it in. */
	RC.dates = (function () {
		const DATE = { day: 'numeric', month: 'short', year: 'numeric' };
		const CLOCK = { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' };
		const KEY = { year: 'numeric', month: '2-digit', day: '2-digit' };
		const formatters = new Map();

		// English is British: day before month, 24 hours.
		const locale = () => (RC.lang === 'en' ? 'en-GB' : RC.lang);

		/* Formatters are costly to make: one per language, zone and form.
		   Without `zone` it is the browser's. */
		function formatter(zone, options) {
			const id = [locale(), zone, JSON.stringify(options)].join('|');
			let found = formatters.get(id);
			if (!found) {
				try {
					found = new Intl.DateTimeFormat(locale(), Object.assign({ timeZone: zone }, options));
				} catch (e) {
					// A zone the browser does not know, typed into the settings.
					found = new Intl.DateTimeFormat(locale(), options);
				}
				formatters.set(id, found);
			}
			return found;
		}

		const browserZone = () => formatter(undefined, DATE).resolvedOptions().timeZone;
		const configured = () => {
			const file = RC.config.file;
			return ((file && file.instance) || RC.config.instance || {}).timezone || browserZone();
		};
		const parts = (zone, options, date) =>
			Object.fromEntries(
				formatter(zone, options)
					.formatToParts(date)
					.map((p) => [p.type, p.value]),
			);

		/* The day of an instant as YYYY-MM-DD, to sort and compare. */
		function key(iso, zone) {
			const p = parts(zone || configured(), KEY, new Date(iso));
			return p.year + '-' + p.month + '-' + p.day;
		}

		/* The minutes since the start of the day. */
		function minutes(iso, zone) {
			const p = parts(zone || configured(), CLOCK, new Date(iso));
			return Number(p.hour) * 60 + Number(p.minute);
		}

		const clock = (iso, zone) => formatter(zone || configured(), CLOCK).format(new Date(iso));

		/* Writes the day `value` (YYYY-MM-DD) with the given fields. */
		const calendar = (value, options) => formatter('UTC', options).format(new Date(value + 'T12:00:00Z'));
		/* The days from `first` to `last` (YYYY-MM-DD), without the year. */
		const period = (first, last) =>
			formatter('UTC', { day: 'numeric', month: 'short' }).formatRange(
				new Date(first + 'T12:00:00Z'),
				new Date(last + 'T12:00:00Z'),
			);

		/* A day: YYYY-MM-DD as it is, an instant in the zone. */
		const date = (value, zone) =>
			/^\d{4}-\d{2}-\d{2}$/.test(value)
				? calendar(value, DATE)
				: formatter(zone || configured(), DATE).format(new Date(value));

		/* The name of the zone, where its time at `iso` is not the
		   browser's; else ''. */
		function zoneName(iso, zone) {
			const shown = zone || configured();
			const browser = browserZone();
			if (shown === browser || (key(iso, shown) === key(iso, browser) && minutes(iso, shown) === minutes(iso, browser)))
				return '';
			return parts(shown, { timeZoneName: 'short' }, new Date(iso)).timeZoneName || shown;
		}
		const named = (text, iso, zone) => {
			const name = zoneName(iso, zone);
			return name ? text + ' ' + name : text;
		};

		/* Whole days, as an all-day event is: from midnight to midnight. */
		const allDay = (start, end, zone) =>
			Date.parse(end) > Date.parse(start) && minutes(start, zone) === 0 && minutes(end, zone) === 0;

		/* The times of day of an entry whose day is shown beside it. */
		const span = (start, end, zone) =>
			allDay(start, end, zone) ? RC.t('all_day') : clock(start, zone) + '–' + clock(end, zone);

		const dateTime = (iso, zone) => named(date(iso, zone) + ', ' + clock(iso, zone), iso, zone);

		function range(start, end, zone) {
			if (allDay(start, end, zone)) {
				const last = new Date(Date.parse(end) - 1).toISOString();
				const days =
					key(start, zone) === key(last, zone) ? date(start, zone) : date(start, zone) + ' – ' + date(last, zone);
				return days + ', ' + RC.t('all_day');
			}
			const text =
				key(start, zone) === key(end, zone)
					? date(start, zone) + ', ' + clock(start, zone) + '–' + clock(end, zone)
					: date(start, zone) + ', ' + clock(start, zone) + ' – ' + date(end, zone) + ', ' + clock(end, zone);
			return named(text, start, zone);
		}

		/* A <time> element; `iso` is an instant or a day. */
		const el = (iso, text) => RC.el('time', { datetime: iso, text: text });

		return { key, minutes, clock, calendar, period, date, zoneName, allDay, span, dateTime, range, el };
	})();

	/* A date with its time, "never" for none, the value itself if it is not
	   a date. */
	RC.time = function (iso, zone) {
		if (!iso) return RC.t('never');
		return isNaN(Date.parse(iso)) ? iso : RC.dates.dateTime(iso, zone);
	};

	/* The same as an element, where it stands on its own. */
	RC.timeEl = (iso, zone) =>
		iso && !isNaN(Date.parse(iso)) ? RC.dates.el(iso, RC.time(iso, zone)) : RC.time(iso, zone);

	/* ---------- backend ---------- */

	RC.session = { auth: 'totp', authenticated: false, csrf: null };

	// Several requests of a start may answer 401: go to the login once.
	let leaving = false;
	function toLogin() {
		if (leaving) return;
		leaving = true;
		window.location.href = RC.loginUrl;
	}

	// The scripts run before the page library has loaded its own.
	const parsed =
		document.readyState === 'interactive'
			? new Promise((resolve) => document.addEventListener('DOMContentLoaded', resolve, { once: true }))
			: Promise.resolve();

	RC.api = async function (method, path, body, extraHeaders) {
		const headers = Object.assign({}, extraHeaders);
		if (method !== 'GET') {
			headers['X-CSRF-Token'] = RC.session.csrf || '';
			if (body !== undefined) headers['Content-Type'] = 'application/json';
		}
		// Planning and connection tests wait for the CalDAV server.
		const limit = /^\/api\/(preview|caldav-test)$/.test(path) ? 120000 : 30000;
		const abort = new AbortController();
		const timer = setTimeout(() => abort.abort(), limit);
		let response;
		let data = null;
		try {
			response = await fetch(path, {
				method: method,
				headers: headers,
				credentials: 'same-origin',
				cache: 'no-store',
				signal: abort.signal,
				body: body === undefined ? undefined : JSON.stringify(body),
			});
			try {
				data = await response.json();
			} catch (e) {
				if (abort.signal.aborted) throw e;
				data = null;
			}
		} catch (e) {
			return { status: 0, data: { error: String(e) }, timeout: abort.signal.aborted };
		} finally {
			clearTimeout(timer);
		}
		if (response.status === 401 && RC.page !== 'login') toLogin();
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

	// Why the settings could not be loaded; null once they are.
	RC.loadError = null;

	/* `pending` is a request for the configuration already on its way. */
	RC.loadConfig = async function (pending) {
		const result = await (pending || RC.api('GET', '/api/config'));
		const { status, data } = result;
		if (status !== 200) {
			RC.loadError = result;
			return null;
		}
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
		RC.config.saved = false;
		sessionStorage.setItem(DRAFT_KEY, JSON.stringify({ base: RC.config.base, instance: RC.config.instance }));
		RC.renderBar();
	};

	const savedInstance = () => {
		const file = RC.config.file;
		return file && file.instance && typeof file.instance === 'object' ? file.instance : RC.emptyInstance();
	};

	RC.changes = () =>
		RC.config.dirty && RC.configui && RC.configui.changes
			? RC.configui.changes(savedInstance(), RC.config.instance)
			: [];

	/* Takes one change back and loads the page again, so that its forms show
	   the draft; the list opens there again. */
	function revert(change) {
		change.revert();
		if (RC.changes().length) RC.changed();
		else sessionStorage.removeItem(DRAFT_KEY);
		sessionStorage.setItem(REVERTED_KEY, '1');
		window.location.reload();
	}

	function changeList(changes) {
		const summary = RC.el('summary', { text: RC.t('changes_show', { count: changes.length }) });
		const list = RC.el('details', { class: 'rc-changes' }, [
			summary,
			RC.el(
				'ul',
				{},
				changes.map((change) => {
					const button = RC.button(RC.t('revert'), () => revert(change));
					button.setAttribute('aria-label', RC.t('revert_named', { name: change.where }));
					const values = change.to === undefined ? RC.t('change_changed') : change.from + ' → ' + change.to;
					return RC.el('li', {}, [RC.el('span', { text: change.where + ': ' + values + ' ' }), button]);
				}),
			),
		]);
		if (sessionStorage.getItem(REVERTED_KEY)) {
			sessionStorage.removeItem(REVERTED_KEY);
			list.open = true;
			setTimeout(() => summary.focus(), 0);
		}
		return list;
	}

	RC.discard = function () {
		if (!window.confirm(RC.t('confirm_discard', { count: RC.changes().length }))) return;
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
			return [{ op: '-', text: RC.t('diff_too_long') }];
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
		return Object.keys(value)
			.sort()
			.reduce((out, key) => {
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
		const result = await RC.api('PUT', '/api/config', body);
		const { status, data } = result;
		if (status === 200) {
			// Repairing the file is no save of the draft, which stays.
			if (!RC.config.broken) sessionStorage.removeItem(DRAFT_KEY);
			RC.config.broken = null;
			RC.config.base = data.hash;
			RC.config.dirty = false;
			RC.config.saved = true;
			RC.message(target, RC.t('saved'), 'ok');
			RC.renderBar();
			if (opts.onSaved) opts.onSaved(data.hash);
			return true;
		}
		if (status === 422) {
			RC.invalid(target, data);
		} else if (status === 409) {
			const mine = opts.text !== undefined ? opts.text : RC.pretty(RC.config.instance);
			target.replaceChildren(
				RC.el('p', { class: 'rc-msg rc-error', role: 'alert', text: RC.t('conflict') }),
				RC.diffView(data.current.text || '', mine),
				RC.el('div', { class: 'rc-actions' }, [
					RC.button(
						RC.t('overwrite'),
						RC.busy(() => RC.save(target, Object.assign({}, opts, { force: true, base: data.current.hash || null }))),
					),
					RC.button(RC.t('discard'), RC.discard),
				]),
			);
		} else {
			RC.failed(target, 'not_saved', result);
		}
		return false;
	};

	/* The bar above every page while there are unsaved changes. */
	RC.renderBar = function () {
		const bar = document.getElementById('rc-bar');
		if (!bar) return;
		if (RC.loadError && RC.page !== 'login') {
			RC.failed(bar, 'not_loaded', RC.loadError, () => window.location.reload());
			bar.hidden = false;
			return;
		}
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
		const blocked = RC.configui && RC.configui.invalid ? RC.configui.invalid() : [];
		if (!RC.config.dirty && RC.config.saved && !blocked.length && RC.page !== 'json' && RC.page !== 'login') {
			RC.message(bar, RC.t('saved'), 'ok');
			bar.hidden = false;
			return;
		}
		if (!RC.config.dirty || RC.page === 'json' || RC.page === 'login') {
			bar.hidden = true;
			return;
		}
		const file = RC.config.file || {};
		const baseChanged = (file.hash || null) !== RC.config.base;
		const out = RC.el('div', { class: 'rc-bar-out' });
		const save = RC.el('button', {
			type: 'button',
			id: 'rc-save',
			text: RC.t('save_file'),
			onclick: RC.busy(() =>
				RC.save(out, {
					onSaved: () => {
						RC.config.file.hash = RC.config.base;
						RC.renderBar();
					},
				}),
			),
		});
		if (blocked.length) {
			save.disabled = true;
			save.setAttribute('aria-describedby', 'rc-save-blocked');
		}
		const changes = RC.changes();
		bar.replaceChildren(
			RC.el('p', { text: RC.t(baseChanged ? 'unsaved_base_changed' : 'unsaved') }),
			RC.el('div', { class: 'rc-actions' }, [
				save,
				RC.el('a', { href: '?page=preview', role: 'button', class: 'secondary', text: RC.t('preview') }),
				RC.button(RC.t('discard'), RC.discard),
			]),
			...(blocked.length
				? [
						RC.el('p', {
							class: 'rc-msg rc-error',
							id: 'rc-save-blocked',
							role: 'status',
							text: RC.t('save_blocked', { fields: blocked.join(', ') }),
						}),
					]
				: []),
			...(changes.length ? [changeList(changes)] : []),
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

	/* The texts of the chosen language over those of the default, so a text
	   not translated yet shows in the default. */
	RC.loadTexts = async function () {
		const load = async (lang) => {
			try {
				const response = await fetch(RC.root + 'assets/i18n/' + lang + '.json', { cache: 'no-cache' });
				return await response.json();
			} catch (e) {
				return {};
			}
		};
		const chain = [...new Set([RC.languages[0], RC.lang])];
		RC.texts = Object.assign({}, ...(await Promise.all(chain.map(load))));
	};

	/* The texts written in the page's shell, marked with their key. */
	function translateShell() {
		if (!document.querySelectorAll) return;
		for (const node of document.querySelectorAll('[data-rc-t]')) {
			const key = node.getAttribute('data-rc-t');
			if (Object.prototype.hasOwnProperty.call(RC.texts, key)) node.textContent = RC.t(key);
		}
	}

	RC.ready = (async function () {
		// Asked for together; each is used only when its turn comes.
		const sessionAnswer = RC.api('GET', '/api/session');
		const configAnswer = RC.page === 'login' && RC.area === 'settings' ? null : RC.api('GET', '/api/config');
		await parsed;
		RC.setLanguage(window.RecuperoLanguages || RC.languages);
		await RC.loadTexts();
		translateShell();
		const session = await sessionAnswer;
		const { status, data } = session;
		if (status === 200 && data) RC.session = data;
		// Not reachable (offline): stay on the page, which says so, rather
		// than going to a login page that cannot load either.
		RC.offline = status === 0;
		// Only 401 means logged out; anything else is a failure to show.
		if (status !== 200 && status !== 401) {
			RC.loadError = session;
			return;
		}
		if (RC.session.auth !== 'none' && !RC.session.authenticated) {
			if (RC.page !== 'login' || RC.area !== 'settings') toLogin();
			return;
		}
		const first = window.RecuperoEntry.firstPage(sessionStorage);
		if (RC.page === 'login' && RC.area === 'settings') return;
		const file = await RC.loadConfig(configAnswer);
		// Unsaved changes are known now; the bar does not wait for the page.
		if (RC.config.dirty) RC.renderBar();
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
				const main = document.getElementById('main');
				RC.ready
					.then(() => fn(main))
					.then(() => RC.renderBar())
					.catch((error) => {
						console.error(error);
						const note = RC.el('div');
						RC.failed(note, 'not_loaded', { status: 0, data: null }, () => window.location.reload());
						main.appendChild(note);
					});
			}
		});
	};
})();
