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
	const DAYS = [['monday', 'mon'], ['tuesday', 'tue'], ['wednesday', 'wed'], ['thursday', 'thu'], ['friday', 'fri'], ['saturday', 'sat'], ['sunday', 'sun']];

	/* ---------- values ---------- */

	function getPath(obj, path) {
		return path.split('.').reduce((v, k) => (v == null ? undefined : v[k]), obj);
	}

	function setPath(obj, path, value) {
		const keys = path.split('.');
		let target = obj;
		keys.slice(0, -1).forEach((k) => {
			if (typeof target[k] !== 'object' || target[k] === null) target[k] = {};
			target = target[k];
		});
		const last = keys[keys.length - 1];
		if (value === undefined) delete target[last];
		else target[last] = value;
	}

	const list = (text) => String(text || '').split(',').map((s) => s.trim()).filter(Boolean);

	/* Day hours as text: "08:00-12:00, 13:00-17:00 / 480". */
	function hoursToText(day) {
		if (!day || !Array.isArray(day.windows)) return '';
		const windows = day.windows.map((w) => w.start + '-' + w.end).join(', ');
		return day.max_minutes != null ? windows + ' / ' + day.max_minutes : windows;
	}

	function textToHours(text) {
		const value = String(text || '').trim();
		if (!value) return undefined;
		const [windowsText, maxText] = value.split('/');
		const windows = list(windowsText).map((w) => {
			const m = /^(\d{1,2}:\d{2})\s*-\s*(\d{1,2}:\d{2})$/.exec(w);
			if (!m) throw new Error('hours');
			const pad = (s) => (s.length === 4 ? '0' + s : s);
			return { start: pad(m[1]), end: pad(m[2]) };
		});
		const day = { windows: windows };
		if (maxText !== undefined && maxText.trim()) {
			if (!/^\d+$/.test(maxText.trim())) throw new Error('hours');
			day.max_minutes = parseInt(maxText.trim(), 10);
		}
		return day;
	}

	/* A field descriptor maps one form field to a key:
	     { name, key, type, required, min, max, check }
	   type: text (default; empty = key left out), int, bool (checkbox),
	   choice (radio or select), list (comma-separated), secret
	   ({secret_file}), hours (one weekday), optbool (inherit/yes/no). */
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
				default: return v === undefined ? (f.fallback !== undefined ? f.fallback : '') : v;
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
				{ name: 'role', key: 'role', type: 'choice', fallback: 'busy' },
				{ name: 'busy', key: 'busy', type: 'choice', fallback: 'auto' },
			],
		}],
		contexts: [{
			list: 'planning.contexts', key: 'id', label: (c) => c.id + (c.default ? ' (default)' : ''),
			defaults: { hours: {} },
			fields: [
				{ name: 'id', key: 'id', required: true, check: checkId, unique: true },
				{ name: 'default_context', key: 'default', type: 'bool', fallback: false },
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
				{ name: 'location', key: 'location', required: true },
				int('minutes', 'minutes', 0, 480, { required: true }),
			],
		}],
		categories: [{
			list: 'planning.categories', key: 'name', label: (c) => c.name,
			fields: [
				{ name: 'name', key: 'name', required: true, unique: true },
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

	function showError(form, f, message) {
		const input = form.querySelector('[name="' + CSS.escape(f.name) + '"]');
		if (!input) return;
		const holder = input.closest('fieldset') || input;
		let note = holder.parentNode.querySelector('[data-rc-error="' + f.name + '"]');
		if (message) {
			input.setAttribute('aria-invalid', 'true');
			if (!note) {
				note = RC.el('small', { 'data-rc-error': f.name, class: 'rc-field-error' });
				holder.after(note);
			}
			note.textContent = message;
		} else {
			input.removeAttribute('aria-invalid');
			if (note) note.remove();
		}
	}

	/* Reads all fields of `form` into `target`; returns false if a field is
	   invalid (and marks it). */
	function readForm(form, section, target, existing) {
		let ok = true;
		section.fields.forEach((f) => {
			try {
				const value = FIELD.parse(f, FIELD.read(form, f));
				if (f.unique && value !== undefined) {
					const items = getPath(RC.config.instance, section.list) || [];
					if (items.some((item) => item !== existing && item[f.key] === value)) throw t('duplicate');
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
		const target = () => {
			if (!section.object) return RC.config.instance;
			let obj = getPath(RC.config.instance, section.object);
			if (typeof obj !== 'object' || obj === null) {
				obj = {};
				setPath(RC.config.instance, section.object, obj);
			}
			return obj;
		};
		fillForm(form, section, target());
		section.fields.forEach((f) => attachOptions(form, f));
		const apply = () => {
			const copy = RC.clone(target());
			if (readForm(form, section, copy)) {
				if (section.object) setPath(RC.config.instance, section.object, copy);
				else Object.assign(RC.config.instance, copy);
				RC.changed();
			}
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

		const items = () => {
			let arr = getPath(RC.config.instance, section.list);
			if (!Array.isArray(arr)) {
				arr = [];
				setPath(RC.config.instance, section.list, arr);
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
				return RC.el('tr', {}, [
					RC.el('td', {}, [section.label(item), extra ? RC.el('mark', { text: ' ' + extra }) : null]),
					RC.el('td', { class: 'rc-row-actions' }, [
						RC.button(t('edit'), () => {
							editing = item;
							fillForm(form, section, item);
							status.textContent = t('editing', { name: item[section.key] });
							status.hidden = false;
							cancel.hidden = false;
							form.scrollIntoView({ behavior: 'smooth', block: 'start' });
						}),
						RC.button(t('remove'), () => {
							if (!window.confirm(t('confirm_remove', { name: item[section.key] }))) return;
							arr.splice(arr.indexOf(item), 1);
							if (editing === item) reset();
							RC.changed();
							render();
						}),
					].concat(section.actions ? section.actions(item) : [])),
				]);
			}))]));
		}

		form.addEventListener('mdp:form-submit', (e) => {
			e.stopPropagation();
			const item = Object.assign({}, section.defaults || {}, RC.clone(editing) || {});
			if (!readForm(form, section, item, editing)) return;
			const arr = items();
			if (editing && arr.indexOf(editing) >= 0) arr[arr.indexOf(editing)] = item;
			else arr.push(item);
			RC.changed();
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

	RC.configui = { specs: SPECS, textToHours: textToHours, hoursToText: hoursToText };
})();
