/* Recupero UI: binds the :::form blocks of the config pages to keys of
   instance.json. markdown-pages.js renders the forms (field names are the
   labels in lower case, spaces as "_"); a page spec below maps the forms of
   a page, in order, to an object or a list in the configuration. Input is
   checked here as it is typed; the backend checks it again, with the
   worker's own rules, before anything is saved. */
(function () {
	'use strict';

	const RC = window.RC;
	const t = RC.t;
	const ID = /^[a-z0-9][a-z0-9_-]{0,62}$/;
	const FILE = /^[A-Za-z0-9_-][A-Za-z0-9._-]*$/;
	const CLOCK = /^(([01]\d|2[0-3]):[0-5]\d|24:00)$/;
	const DAYS = [['monday', 'mon'], ['tuesday', 'tue'], ['wednesday', 'wed'], ['thursday', 'thu'], ['friday', 'fri'], ['saturday', 'sat'], ['sunday', 'sun']];

	/* ---------- values ---------- */

	function getPath(obj, path) {
		return path.split('.').reduce((v, k) => (v == null ? undefined : v[k]), obj);
	}

	/* Sets a key; `undefined` removes it, without creating the objects on
	   the way, so that a key left out stays left out. */
	function setPath(obj, path, value) {
		const keys = path.split('.');
		let target = obj;
		for (const k of keys.slice(0, -1)) {
			if (typeof target[k] !== 'object' || target[k] === null) {
				if (value === undefined) return;
				target[k] = {};
			}
			target = target[k];
		}
		const last = keys[keys.length - 1];
		if (value === undefined) delete target[last];
		else target[last] = value;
	}

	const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
	const list = (text) => String(text || '').split(',').map((s) => s.trim()).filter(Boolean);
	// How the worker compares category names and places.
	const fold = (v) => String(v).trim().split(/\s+/).join(' ').toLowerCase();

	/* Day hours as text: "08:00-12:00, 13:00-17:00 / 480". */
	function hoursToText(day) {
		if (!day || !Array.isArray(day.windows)) return '';
		const windows = day.windows.map((w) => w.start + '-' + w.end).join(', ');
		return day.max_minutes != null ? windows + ' / ' + day.max_minutes : windows;
	}

	function textToHours(text) {
		const value = String(text || '').trim();
		if (!value) return undefined;
		const parts = value.split('/');
		if (parts.length > 2) throw new Error('hours');
		const [windowsText, maxText] = parts;
		// The worker's rules: HH:MM from 00:00 to 24:00, start before end,
		// windows in order and not overlapping.
		const minutes = (s) => {
			const [h, m] = s.split(':').map(Number);
			return h * 60 + m;
		};
		let previousEnd = -1;
		const windows = list(windowsText).map((w) => {
			const m = /^(\d{1,2}:[0-5]\d)\s*-\s*(\d{1,2}:[0-5]\d)$/.exec(w);
			if (!m) throw new Error('hours');
			const pad = (s) => (s.length === 4 ? '0' + s : s);
			const start = pad(m[1]);
			const end = pad(m[2]);
			if (!CLOCK.test(start) || !CLOCK.test(end)) throw new Error('hours');
			if (minutes(start) >= minutes(end) || minutes(start) < previousEnd) throw new Error('hours');
			previousEnd = minutes(end);
			return { start: start, end: end };
		});
		const day = { windows: windows };
		if (maxText !== undefined && maxText.trim()) {
			const max = maxText.trim();
			if (!/^\d+$/.test(max) || Number(max) < 1 || Number(max) > 1440) throw new Error('hours');
			day.max_minutes = parseInt(max, 10);
		}
		return day;
	}

	/* A field descriptor maps one form field to a key:
	     { name, key, type, required, min, max, check, fallback, unique,
	       onlyOne, always }
	   type: text (default; empty = key left out), int, bool (checkbox),
	   choice (radio or select), list (comma-separated), secret
	   ({secret_file}), hours (one weekday), optbool (inherit/yes/no).
	   fallback is what the field shows for a key left out (the worker's
	   default); a key left out stays left out as long as the field shows
	   that, unless `always`. unique: true, or a function giving the value
	   to compare (fold); onlyOne: a bool that only one entry may have. */
	const FIELD = {
		read(form, f) {
			const els = Array.from(form.querySelectorAll('[name="' + CSS.escape(f.name) + '"]'));
			if (!els.length) return undefined;
			const el = els[0];
			if (el.type === 'checkbox') return els.some((c) => c.checked);
			if (el.type === 'radio') {
				const checked = els.find((r) => r.checked);
				return checked ? checked.value : '';
			}
			return el.value.trim();
		},
		write(form, f, value) {
			const els = Array.from(form.querySelectorAll('[name="' + CSS.escape(f.name) + '"]'));
			if (!els.length) return;
			if (els[0].type === 'checkbox') els.forEach((c) => { c.checked = !!value; });
			else if (els[0].type === 'radio') els.forEach((r) => { r.checked = r.value === value; });
			else els[0].value = value == null ? '' : String(value);
		},
		/* From the configuration to what the field shows. */
		show(f, obj) {
			const v = getPath(obj, f.key);
			switch (f.type) {
				case 'list': return (v || []).join(', ');
				case 'secret': return v ? v.secret_file : '';
				case 'hours': return hoursToText(v);
				case 'bool': return v === undefined ? f.fallback : v;
				case 'optbool': return v === true ? 'yes' : v === false ? 'no' : 'inherit';
				default: return v == null ? (f.fallback !== undefined ? f.fallback : '') : v;
			}
		},
		/* From the field to the configuration; throws a message if invalid. */
		parse(f, raw) {
			if (f.required && (raw === '' || raw === undefined)) throw t('required');
			switch (f.type) {
				case 'int': {
					if (raw === '') return undefined;
					const n = Number(raw);
					if (!Number.isInteger(n) || n < f.min || n > f.max) throw t('must_be_number', { min: f.min, max: f.max });
					return n;
				}
				case 'bool': return !!raw;
				case 'list': return list(raw);
				case 'secret':
					if (!FILE.test(raw)) throw t('must_be_file');
					return { secret_file: raw };
				case 'hours':
					try {
						return textToHours(raw);
					} catch (e) {
						throw t('must_be_hours');
					}
				case 'optbool': return raw === 'yes' ? true : raw === 'no' ? false : undefined;
				default:
					if (raw === '') return f.keepEmpty ? '' : undefined;
					if (f.check) {
						const problem = f.check(raw);
						if (problem) throw problem;
					}
					return raw;
			}
		},
	};

	const checkId = (v) => (ID.test(v) ? null : t('must_be_id'));
	const checkUrl = (v) => (/^https?:\/\/\S+$/.test(v) ? null : t('must_be_url'));
	const checkPath = (v) => (v.startsWith('/') ? null : t('must_be_path'));
	const int = (name, key, min, max, extra) => Object.assign({ name: name, key: key, type: 'int', min: min, max: max }, extra);

	/* ---------- page specs ---------- */

	const SPECS = {
		accounts: [{
			list: 'accounts', key: 'id', label: (a) => a.id + ' – ' + a.username + ' @ ' + a.url,
			defaults: { type: 'caldav' },
			fields: [
				{ name: 'id', key: 'id', required: true, check: checkId, unique: true },
				{ name: 'caldav_url', key: 'url', required: true, check: checkUrl },
				{ name: 'user_name', key: 'username', required: true, keepEmpty: true },
				{ name: 'password_secret_file', key: 'password', type: 'secret', required: true },
			],
			extra: (item) => (missingSecrets().indexOf(item.password && item.password.secret_file) >= 0 ? t('secret_missing') : ''),
			actions: (item) => [RC.button(t('test_connection'), () => RC.views.caldavTest(item))],
		}],
		sources: [{
			list: 'task_sources', key: 'id', label: (s) => s.id + ' – ' + s.account + (s.collection ? ' ' + s.collection : ''),
			fields: [
				{ name: 'id', key: 'id', required: true, check: checkId, unique: true },
				{ name: 'account', key: 'account', required: true, check: checkId, options: () => ids('accounts') },
				{ name: 'collection', key: 'collection', check: checkPath, options: () => collections('tasks') },
			],
		}, {
			list: 'calendars', key: 'id', label: (c) => c.id + ' – ' + c.role + ', ' + c.account + ' ' + c.collection,
			fields: [
				{ name: 'id', key: 'id', required: true, check: checkId, unique: true },
				{ name: 'account', key: 'account', required: true, check: checkId, options: () => ids('accounts') },
				{ name: 'collection', key: 'collection', required: true, check: checkPath, options: () => collections('events') },
				{ name: 'role', key: 'role', type: 'choice', fallback: 'busy', always: true },
				{ name: 'busy', key: 'busy', type: 'choice', fallback: 'auto' },
			],
		}],
		contexts: [{
			list: 'planning.contexts', key: 'id', label: (c) => c.id + (c.default ? ' (default)' : ''),
			defaults: { hours: {} },
			fields: [
				{ name: 'id', key: 'id', required: true, check: checkId, unique: true },
				{ name: 'default_context', key: 'default', type: 'bool', fallback: false, onlyOne: true },
			].concat(DAYS.map(([name, key]) => ({ name: name, key: 'hours.' + key, type: 'hours' }))).concat([
				{ name: 'calendars', key: 'calendars', type: 'list', options: () => ids('calendars') },
				{ name: 'event_categories', key: 'event_categories', type: 'list' },
				{ name: 'task_lists', key: 'task_sources', type: 'list', options: () => ids('task_sources') },
				{ name: 'task_categories', key: 'task_categories', type: 'list' },
				{ name: 'rhythm', key: 'rhythm', check: checkId, options: () => ids('planning.rhythms') },
			]),
		}],
		planning: [{
			object: 'planning',
			fields: [
				int('horizon_days', 'horizon_days', 1, 90, { fallback: 14 }),
				int('default_duration_minutes', 'default_duration_minutes', 1, 1440, { fallback: 30 }),
				int('minimum_block_minutes', 'min_block_minutes', 5, 480, { fallback: 15 }),
				int('buffer_minutes', 'buffer_minutes', 0, 240, { fallback: 10 }),
				int('freeze_minutes', 'freeze_minutes', 0, 240, { fallback: 30 }),
				{ name: 'split_tasks', key: 'split.enabled', type: 'bool', fallback: true },
				int('minimum_part_minutes', 'split.min_part_minutes', 5, 1440, { fallback: 30 }),
			],
		}, {
			list: 'planning.rhythms', key: 'id',
			label: (r) => r.id + ' – ' + r.work_minutes + '/' + r.break_minutes + ' min',
			fields: [
				{ name: 'id', key: 'id', required: true, check: checkId, unique: true },
				int('work_minutes', 'work_minutes', 5, 480, { required: true }),
				int('break_minutes', 'break_minutes', 0, 240, { required: true }),
				int('long_break_minutes', 'long_break_minutes', 0, 480),
				int('long_break_after', 'long_break_after', 1, 100),
			],
		}],
		travel: [{
			object: 'planning.travel',
			fields: [
				{ name: 'plan_travel_time', key: 'enabled', type: 'bool', fallback: false },
				int('default_minutes', 'default_minutes', 1, 480, { fallback: 15 }),
				{ name: 'way_there', key: 'outbound', type: 'bool', fallback: true },
				{ name: 'way_back', key: 'return', type: 'bool', fallback: true },
			],
		}, {
			list: 'planning.travel.places', key: 'location', label: (p) => p.location + ' – ' + p.minutes + ' min',
			fields: [
				{ name: 'location', key: 'location', required: true, unique: fold },
				int('minutes', 'minutes', 0, 480, { required: true }),
			],
		}],
		categories: [{
			list: 'planning.categories', key: 'name', label: (c) => c.name,
			fields: [
				{ name: 'name', key: 'name', required: true, unique: fold },
				int('duration_minutes', 'duration_minutes', 1, 1440),
				int('priority', 'priority', 1, 9),
				{ name: 'split', key: 'split', type: 'optbool' },
				{ name: 'rhythm', key: 'rhythm', check: checkId, options: () => ids('planning.rhythms') },
			],
		}],
		sync: [{
			object: '',
			fields: [{ name: 'time_zone', key: 'timezone', required: true, options: timezones }],
		}, {
			object: 'sync',
			fields: [
				int('interval_seconds', 'interval_seconds', 10, 86400, { fallback: 30 }),
				int('quiet_interval_seconds', 'quiet_interval_seconds', 10, 86400, { fallback: 300 }),
				int('debounce_seconds', 'debounce_seconds', 0, 300, { fallback: 10 }),
			],
		}, {
			object: 'writing',
			fields: [
				{ name: 'dry_run', key: 'dry_run', type: 'bool', fallback: false },
				{ name: 'delete_past_blocks', key: 'delete_past_blocks', type: 'bool', fallback: false },
			],
		}],
	};

	/* ---------- helpers for options ---------- */

	function ids(path) {
		return (getPath(RC.config.instance, path) || []).map((x) => x.id).filter(Boolean);
	}

	function collections(kind) {
		let found = [];
		try {
			found = JSON.parse(sessionStorage.getItem('recupero-collections') || '[]');
		} catch (e) {
			found = [];
		}
		return found.filter((c) => c[kind]).map((c) => c.path);
	}

	function timezones() {
		try {
			return Intl.supportedValuesOf('timeZone');
		} catch (e) {
			return [];
		}
	}

	function missingSecrets() {
		return (RC.status && RC.status.config && RC.status.config.missing_secrets) || [];
	}

	function attachOptions(form, f) {
		if (!f.options) return;
		const input = form.querySelector('[name="' + CSS.escape(f.name) + '"]');
		if (!input || input.tagName !== 'INPUT') return;
		const id = input.id + '-options';
		let datalist = document.getElementById(id);
		if (!datalist) {
			datalist = RC.el('datalist', { id: id });
			input.after(datalist);
			input.setAttribute('list', id);
		}
		datalist.replaceChildren(...f.options().map((v) => RC.el('option', { value: v })));
	}

	/* ---------- field errors ---------- */

	let errorCount = 0;

	function showError(form, f, message) {
		const input = form.querySelector('[name="' + CSS.escape(f.name) + '"]');
		if (!input) return;
		const holder = input.closest('fieldset') || input;
		let note = holder.parentNode.querySelector('[data-rc-error="' + CSS.escape(f.name) + '"]');
		if (message) {
			input.setAttribute('aria-invalid', 'true');
			if (!note) {
				errorCount += 1;
				note = RC.el('small', { 'data-rc-error': f.name, id: 'rc-error-' + errorCount, class: 'rc-field-error' });
				holder.after(note);
			}
			// Read out with the field, for screen readers.
			input.setAttribute('aria-describedby', note.id);
			note.textContent = message;
		} else {
			input.removeAttribute('aria-invalid');
			input.removeAttribute('aria-describedby');
			if (note) note.remove();
		}
	}

	/* Reads all fields of `form` into `target`, a copy of `existing` (or of
	   the section's object); returns false if a field is invalid (and marks
	   it). A field that still shows what `target` holds leaves the key as
	   it is – left out, null or written differently – so that loading and
	   saving changes nothing; `always` writes a key left out anyway. */
	function readForm(form, section, target, existing) {
		let ok = true;
		section.fields.forEach((f) => {
			try {
				const raw = FIELD.read(form, f);
				let value = FIELD.parse(f, raw);
				const before = getPath(target, f.key);
				if (String(raw) === String(FIELD.show(f, target)) && !(f.always && before === undefined)) value = before;
				if (section.list && value !== undefined) {
					const others = (getPath(RC.config.instance, section.list) || []).filter((item) => item !== existing);
					const key = typeof f.unique === 'function' ? f.unique : (v) => v;
					if (f.unique && others.some((item) => item[f.key] !== undefined && key(item[f.key]) === key(value))) throw t('duplicate');
					if (f.onlyOne && value === true && others.some((item) => item[f.key] === true)) throw t('only_one');
				}
				setPath(target, f.key, value);
				showError(form, f, null);
			} catch (message) {
				ok = false;
				showError(form, f, String(message));
			}
		});
		return ok;
	}

	function fillForm(form, section, obj) {
		section.fields.forEach((f) => {
			FIELD.write(form, f, FIELD.show(f, obj || {}));
			showError(form, f, null);
		});
	}

	/* ---------- object sections: applied as typed ---------- */

	function bindObject(form, section) {
		// Read only: a section left out of the file is not added by looking.
		const current = () => {
			const obj = section.object ? getPath(RC.config.instance, section.object) : RC.config.instance;
			return typeof obj === 'object' && obj !== null ? obj : undefined;
		};
		fillForm(form, section, current() || {});
		section.fields.forEach((f) => attachOptions(form, f));
		const apply = () => {
			const before = current();
			const copy = RC.clone(before) || {};
			if (!readForm(form, section, copy)) return;
			if (same(copy, before) || (before === undefined && !Object.keys(copy).length)) return;
			if (section.object) setPath(RC.config.instance, section.object, copy);
			else Object.assign(RC.config.instance, copy);
			RC.changed();
		};
		form.addEventListener('change', apply);
		form.addEventListener('mdp:form-submit', (e) => {
			e.stopPropagation();
			apply();
		});
	}

	/* ---------- list sections: a table plus the form as the editor ---------- */

	function bindList(form, section, holder) {
		let editing = null; // the item being edited, or null for a new one
		const status = RC.el('p', { class: 'rc-editing', hidden: true });
		const cancel = RC.button(t('cancel'), () => reset());
		cancel.hidden = true;
		form.appendChild(cancel);
		form.before(status);

		// The list in the configuration; created only when an entry is added,
		// so that a list left out of the file is not added by looking.
		const items = (create) => {
			let arr = getPath(RC.config.instance, section.list);
			if (!Array.isArray(arr)) {
				arr = [];
				if (create) setPath(RC.config.instance, section.list, arr);
			}
			return arr;
		};

		function reset() {
			editing = null;
			fillForm(form, section, section.defaults || {});
			status.hidden = true;
			cancel.hidden = true;
			section.fields.forEach((f) => attachOptions(form, f));
		}

		function render() {
			const arr = items();
			if (!holder) return;
			if (!arr.length) {
				holder.replaceChildren(RC.el('p', { class: 'rc-muted', text: t('none_yet') }));
				return;
			}
			holder.replaceChildren(RC.el('table', { class: 'rc-list' }, [RC.el('tbody', {}, arr.map((item) => {
				const extra = section.extra ? section.extra(item) : '';
				const name = String(item[section.key]);
				return RC.el('tr', {}, [
					RC.el('td', {}, [section.label(item), extra ? RC.el('mark', { text: ' ' + extra }) : null]),
					RC.el('td', { class: 'rc-row-actions' }, [
						RC.button(t('edit'), () => {
							editing = item;
							fillForm(form, section, item);
							status.textContent = t('editing', { name: name });
							status.hidden = false;
							cancel.hidden = false;
							form.scrollIntoView({ behavior: 'smooth', block: 'start' });
							// Keyboard users continue in the form.
							const first = form.querySelector('input, select, textarea');
							if (first) first.focus({ preventScroll: true });
						}),
						RC.button(t('remove'), () => {
							if (!window.confirm(t('confirm_remove', { name: name }))) return;
							arr.splice(arr.indexOf(item), 1);
							if (editing === item) reset();
							RC.changed();
							render();
						}),
					].concat(section.actions ? section.actions(item) : []).map((button) => {
						// "Edit" alone does not say which entry, out of the table.
						button.setAttribute('aria-label', button.textContent + ': ' + name);
						return button;
					})),
				]);
			}))]));
		}

		form.addEventListener('mdp:form-submit', (e) => {
			e.stopPropagation();
			const item = Object.assign({}, section.defaults || {}, RC.clone(editing) || {});
			if (!readForm(form, section, item, editing)) return;
			const arr = items(true);
			const at = editing ? arr.indexOf(editing) : -1;
			if (at >= 0) {
				if (!same(arr[at], item)) {
					arr[at] = item;
					RC.changed();
				}
			} else {
				arr.push(item);
				RC.changed();
			}
			reset();
			render();
		});
		// Check a field as soon as it is left.
		form.addEventListener('change', (e) => {
			const f = section.fields.find((x) => x.name === e.target.name);
			if (!f) return;
			try {
				FIELD.parse(f, FIELD.read(form, f));
				showError(form, f, null);
			} catch (message) {
				showError(form, f, String(message));
			}
		});
		reset();
		render();
		section.rerender = render;
	}

	/* ---------- page binding ---------- */

	RC.onPage(async (main) => {
		const spec = SPECS[RC.page];
		if (!spec || !RC.config.instance) return;
		if (RC.page === 'accounts') {
			const { status, data } = await RC.api('GET', '/api/status');
			if (status === 200) RC.status = data;
		}
		const forms = Array.from(main.querySelectorAll('form[data-mdp-form]'));
		spec.forEach((section, i) => {
			const form = forms[i];
			if (!form) return;
			form.setAttribute('novalidate', '');
			if (section.object !== undefined) {
				bindObject(form, section);
			} else {
				bindList(form, section, main.querySelector('[data-rc-list="' + i + '"]'));
			}
		});
		if (!RC.config.file.exists && RC.page === 'accounts') {
			main.querySelector('h1').after(RC.el('p', { class: 'rc-msg rc-info', text: t('no_config') }));
		}
	});

	/* ---------- connection test ---------- */

	/* The worker tests a saved account by id only, with the URL, user name
	   and secret file as saved; any other account needs its password typed
	   once. Returns the request for a saved, unchanged account, else null. */
	function savedTest(account, saved) {
		const same = (saved && saved.accounts || []).find((a) => a.id === account.id);
		if (!same) return null;
		const secret = (a) => (a.password && a.password.secret_file) || '';
		const unchanged = same.url === account.url && same.username === account.username && secret(same) === secret(account);
		return unchanged ? { account: account.id } : null;
	}

	/* The request for an account that is not saved like this: the password
	   goes with this one request and is kept nowhere. */
	function newTest(account, password) {
		return { new_account: { url: account.url, username: account.username, password: password } };
	}

	RC.configui = { specs: SPECS, field: FIELD, readForm: readForm, fillForm: fillForm, textToHours: textToHours, hoursToText: hoursToText, savedTest: savedTest, newTest: newTest };
})();
