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
	const DAYS = [
		['monday', 'mon'],
		['tuesday', 'tue'],
		['wednesday', 'wed'],
		['thursday', 'thu'],
		['friday', 'fri'],
		['saturday', 'sat'],
		['sunday', 'sun'],
	];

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
	const list = (text) =>
		String(text || '')
			.split(',')
			.map((s) => s.trim())
			.filter(Boolean);
	// How the worker compares category names and places.
	const fold = (v) => String(v).trim().split(/\s+/).join(' ').toLowerCase();
	// A–Z as the browser's language sorts, without regard to case; "work-2"
	// before "work-10". `by` gives the text to sort an entry by.
	const sortAZ = (values, by) => {
		const text = (v) => String(by ? by(v) : v);
		return values
			.slice()
			.sort((a, b) => text(a).localeCompare(text(b), undefined, { sensitivity: 'base', numeric: true }));
	};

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

	const rhythmText = (r) => t('rhythm_item', { id: r.id, work: r.work_minutes, rest: r.break_minutes });

	/* Minutes as hours and minutes: 390 → "6h 30m". */
	function formatDuration(total) {
		const h = Math.floor(total / 60);
		const m = total % 60;
		if (!h) return t('short_minutes', { m: m });
		return m ? t('short_hours_minutes', { h: h, m: m }) : t('short_hours', { h: h });
	}

	/* A week's hours in a few words: days in a row with the same windows
	   and maximum together, "Mon–Fri 08:00–12:00, 13:00–17:00 (at most
	   6h)", in the order of the week. */
	function weekSummary(hours) {
		const groups = [];
		DAYS.forEach(([, key], i) => {
			const day = (hours || {})[key];
			if (!day || !Array.isArray(day.windows) || !day.windows.length) return;
			let text = day.windows.map((w) => w.start + '–' + w.end).join(', ');
			if (day.max_minutes != null) text += ' (' + t('at_most', { time: formatDuration(day.max_minutes) }) + ')';
			const last = groups[groups.length - 1];
			if (last && last.text === text && last.to === i - 1) last.to = i;
			else groups.push({ from: i, to: i, text: text });
		});
		if (!groups.length) return t('no_hours');
		const short = (i) => t('day_short_' + DAYS[i][1]);
		return groups
			.map((g) => (g.from === g.to ? short(g.from) : short(g.from) + '–' + short(g.to)) + ' ' + g.text)
			.join(' · ');
	}

	/* A field descriptor maps one form field to a key:
	     { name, key, type, required, min, max, check, fallback, unique,
	       onlyOne, always, options, picker, categories }
	   type: text (default; empty = key left out), int, bool (checkbox),
	   choice (radio or select), list (comma-separated), secret
	   ({secret_file}), hours (one weekday), optbool (inherit/yes/no).
	   fallback is what the field shows for a key left out (the worker's
	   default); a key left out stays left out as long as the field shows
	   that, unless `always`. unique: true, or a function giving the value
	   to compare (fold); onlyOne: a bool that only one entry may have.
	   move: onlyOne, but the user may move it from the entry that has it
	   (asked in the form); first: the first entry gets it by itself.
	   options: the values to suggest, A–Z; picker: the kind of calendar
	   to pick the path from; categories: 'one' or 'many' of the categories
	   found on the server to choose from. choices: the IDs to tick, A–Z, as
	   [{ value, text }], with choicesLabel and choicesNone (text keys);
	   rhythms: the rhythms to pick from, or templates to make one from. */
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
			const value = el.value.trim();
			if (!f.normalize) return value;
			const normalized = f.normalize(value, form);
			if (normalized !== value) el.value = normalized;
			return normalized;
		},
		write(form, f, value) {
			const els = Array.from(form.querySelectorAll('[name="' + CSS.escape(f.name) + '"]'));
			if (!els.length) return;
			if (els[0].type === 'checkbox')
				els.forEach((c) => {
					c.checked = !!value;
				});
			else if (els[0].type === 'radio')
				els.forEach((r) => {
					r.checked = r.value === value;
				});
			else els[0].value = value == null ? '' : String(value);
		},
		/* From the configuration to what the field shows. */
		show(f, obj) {
			const v = getPath(obj, f.key);
			switch (f.type) {
				case 'list':
					return (v || []).join(', ');
				case 'secret':
					return v ? v.secret_file : '';
				case 'hours':
					return hoursToText(v);
				case 'bool':
					return v === undefined ? f.fallback : v;
				case 'optbool':
					return v === true ? 'yes' : v === false ? 'no' : 'inherit';
				default:
					return v == null ? (f.fallback !== undefined ? f.fallback : '') : v;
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
				case 'bool':
					return !!raw;
				case 'list':
					return list(raw);
				case 'secret':
					if (raw === '') return undefined;
					if (!FILE.test(raw)) throw t('must_be_file');
					return { secret_file: raw };
				case 'hours':
					try {
						return textToHours(raw);
					} catch (e) {
						throw t('must_be_hours');
					}
				case 'optbool':
					return raw === 'yes' ? true : raw === 'no' ? false : undefined;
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
	const checkPath = (v) =>
		v.startsWith('/') ? null : t(/^https?:\/\//i.test(v) ? 'must_be_path_not_url' : 'must_be_path');
	const checkTopic = (v) => (/^[A-Za-z0-9_-]{1,64}$/.test(v) ? null : t('must_be_topic'));
	const checkServer = (v) => (/^https?:\/\/[^\s/?#@]+(\/[^\s?#]*)?$/.test(v) ? null : t('must_be_server_url'));
	// ntfy's server and topic are needed once notifications are on.
	const whenSending = (form) => FIELD.read(form, { name: 'send_notifications' }) === true;

	/* A collection is a path on the account's server. Someone who pastes
	   the calendar's whole URL means its path, if the URL is on the
	   account's server; a URL elsewhere stays as typed and is refused. */
	function collectionPath(value, accountUrl) {
		if (!/^https?:\/\//i.test(value) || !accountUrl) return value;
		try {
			const url = new URL(value);
			return url.origin === new URL(accountUrl).origin ? url.pathname : value;
		} catch (e) {
			return value;
		}
	}

	function accountUrl(form) {
		const id = FIELD.read(form, { name: 'account' });
		const account = (getPath(RC.config.instance, 'accounts') || []).find((a) => a.id === id);
		return account ? account.url : undefined;
	}
	const normalizeCollection = (value, form) => collectionPath(value, accountUrl(form));
	const int = (name, key, min, max, extra) =>
		Object.assign({ name: name, key: key, type: 'int', min: min, max: max }, extra);

	/* Well-known working rhythms to start a rhythm from. They are data of
	   the UI, not defaults: nothing gets into instance.json unless the user
	   applies the filled-in form. Named after the method or the study
	   (DeskTime: work/break pattern of its most productive users). */
	const RHYTHM_TEMPLATES = [
		{ name: '25/5 Pomodoro', work_minutes: 25, break_minutes: 5, long_break_minutes: 15, long_break_after: 4 },
		{ name: '90/20 Deep Focus', work_minutes: 90, break_minutes: 20 },
		{ name: '52/17 DeskTime 2014', work_minutes: 52, break_minutes: 17 },
		{ name: '50/10', work_minutes: 50, break_minutes: 10 },
		{ name: '75/33 DeskTime 2025', work_minutes: 75, break_minutes: 33 },
		{ name: '112/26 DeskTime 2021', work_minutes: 112, break_minutes: 26 },
		{ name: '120/15', work_minutes: 120, break_minutes: 15 },
	];

	/* A template as a new entry: its id comes from its name ("25/5
	   Pomodoro" → "25-5-pomodoro"), with -2, -3, … if that id is taken. */
	function fromTemplate(template, taken) {
		const base = template.name
			.toLowerCase()
			.replace(/[^a-z0-9]+/g, '-')
			.replace(/^-+|-+$/g, '');
		let id = base;
		for (let n = 2; taken.indexOf(id) >= 0; n++) id = base + '-' + n;
		const item = Object.assign({}, template, { id: id });
		delete item.name;
		return item;
	}

	/* ---------- page specs ---------- */

	const SPECS = {
		accounts: [
			{
				list: 'accounts',
				key: 'id',
				label: (a) => a.id + ' – ' + a.username + ' @ ' + a.url,
				defaults: { type: 'caldav' },
				fields: [
					{ name: 'id', key: 'id', required: true, check: checkId, unique: true },
					{ name: 'caldav_url', key: 'url', required: true, check: checkUrl },
					{ name: 'user_name', key: 'username', required: true, keepEmpty: true },
					{ name: 'password_secret_file', key: 'password', type: 'secret', required: true },
				],
				extra: (item) =>
					missingSecrets().indexOf(item.password && item.password.secret_file) >= 0 ? t('secret_missing') : '',
				actions: (item) => [
					RC.button(
						t('test_connection'),
						RC.busy(() => RC.views.caldavTest(item)),
					),
				],
			},
		],
		sources: [
			{
				list: 'task_sources',
				key: 'id',
				label: (s) => s.id + ' – ' + s.account + (s.collection ? ' ' + s.collection : ''),
				fields: [
					{ name: 'id', key: 'id', required: true, check: checkId, unique: true },
					{ name: 'account', key: 'account', required: true, check: checkId, options: () => ids('accounts') },
					{ name: 'path', key: 'collection', check: checkPath, normalize: normalizeCollection, picker: 'tasks' },
				],
			},
			{
				list: 'calendars',
				key: 'id',
				label: (c) => c.id + ' – ' + c.role + ', ' + c.account + ' ' + c.collection,
				fields: [
					{ name: 'id', key: 'id', required: true, check: checkId, unique: true },
					{ name: 'account', key: 'account', required: true, check: checkId, options: () => ids('accounts') },
					{
						name: 'path',
						key: 'collection',
						required: true,
						check: checkPath,
						normalize: normalizeCollection,
						picker: 'events',
					},
					{ name: 'role', key: 'role', type: 'choice', fallback: 'busy', always: true },
					{ name: 'busy', key: 'busy', type: 'choice', fallback: 'auto' },
				],
			},
		],
		contexts: [
			{
				list: 'planning.contexts',
				key: 'id',
				label: (c) => c.id + (c.default ? ' (default)' : ''),
				columns: [
					{ head: 'context', value: (c) => c.id },
					{ head: 'default_context', value: (c) => (c.default ? t('yes') : '') },
					{ head: 'working_hours', value: (c) => weekSummary(c.hours) },
				],
				defaults: { hours: {} },
				fields: [
					{ name: 'id', key: 'id', required: true, check: checkId, unique: true },
					{
						name: 'default_context',
						key: 'default',
						type: 'bool',
						fallback: false,
						onlyOne: true,
						move: true,
						first: true,
					},
				]
					.concat(DAYS.map(([name, key]) => ({ name: name, key: 'hours.' + key, type: 'hours' })))
					.concat([
						{
							name: 'calendars',
							key: 'calendars',
							type: 'list',
							choices: () => calendarChoices(),
							choicesLabel: 'choices_calendars',
							choicesNone: 'choices_no_calendars',
							advanced: true,
						},
						{ name: 'event_categories', key: 'event_categories', type: 'list', categories: 'many', advanced: true },
						{
							name: 'task_lists',
							key: 'task_sources',
							type: 'list',
							choices: () => taskListChoices(),
							choicesLabel: 'choices_task_lists',
							choicesNone: 'choices_no_task_lists',
							advanced: true,
						},
						{ name: 'to-do_categories', key: 'task_categories', type: 'list', categories: 'many', advanced: true },
						{ name: 'rhythm', key: 'rhythm', check: checkId, rhythms: true, advanced: true },
					]),
			},
		],
		planning: [
			{
				object: 'planning',
				fields: [
					int('horizon_days', 'horizon_days', 1, 90, { fallback: 14 }),
					int('default_duration_minutes', 'default_duration_minutes', 1, 1440, { fallback: 30 }),
					int('minimum_block_minutes', 'min_block_minutes', 5, 480, { fallback: 15 }),
					int('buffer_minutes', 'buffer_minutes', 0, 240, { fallback: 10 }),
					int('freeze_minutes', 'freeze_minutes', 0, 240, { fallback: 30 }),
					{ name: 'split_to-dos', key: 'split.enabled', type: 'bool', fallback: true },
					int('minimum_part_minutes', 'split.min_part_minutes', 5, 1440, { fallback: 30 }),
				],
			},
			{
				list: 'planning.rhythms',
				key: 'id',
				label: (r) => rhythmText(r),
				templates: RHYTHM_TEMPLATES,
				fields: [
					{ name: 'id', key: 'id', required: true, check: checkId, unique: true },
					int('work_minutes', 'work_minutes', 5, 480, { required: true }),
					int('break_minutes', 'break_minutes', 0, 240, { required: true }),
					int('long_break_minutes', 'long_break_minutes', 0, 480),
					int('long_break_after', 'long_break_after', 1, 100),
				],
			},
		],
		travel: [
			{
				object: 'planning.travel',
				fields: [
					{ name: 'plan_travel_time', key: 'enabled', type: 'bool', fallback: false },
					int('default_minutes', 'default_minutes', 1, 480, { fallback: 15 }),
					{ name: 'way_there', key: 'outbound', type: 'bool', fallback: true },
					{ name: 'way_back', key: 'return', type: 'bool', fallback: true },
				],
			},
			{
				list: 'planning.travel.places',
				key: 'location',
				label: (p) => t('place_item', { location: p.location, minutes: p.minutes }),
				fields: [
					{ name: 'location', key: 'location', required: true, unique: fold },
					int('minutes', 'minutes', 0, 480, { required: true }),
				],
			},
		],
		categories: [
			{
				list: 'planning.categories',
				key: 'name',
				label: (c) => c.name,
				fields: [
					{ name: 'name', key: 'name', required: true, unique: fold, categories: 'one' },
					int('duration_minutes', 'duration_minutes', 1, 1440),
					int('priority', 'priority', 1, 9),
					{ name: 'split', key: 'split', type: 'optbool' },
					{ name: 'rhythm', key: 'rhythm', check: checkId, options: () => ids('planning.rhythms') },
				],
			},
		],
		notifications: [
			{
				object: 'notifications.ntfy',
				fields: [
					{ name: 'send_notifications', key: 'enabled', type: 'bool', fallback: false, needs: ['server_url', 'topic'] },
					{ name: 'server_url', key: 'url', check: checkServer, requiredIf: whenSending },
					{ name: 'topic', key: 'topic', check: checkTopic, requiredIf: whenSending },
					{ name: 'token_secret_file', key: 'token', type: 'secret' },
					{ name: 'priority', key: 'priority', type: 'choice', fallback: 'default' },
					{ name: 'to-do_titles_in_messages', key: 'include_titles', type: 'bool', fallback: true },
					{ name: 'no_time', key: 'events.no_time', type: 'bool', fallback: true },
					{ name: 'late', key: 'events.late', type: 'bool', fallback: true },
					{ name: 'put_off', key: 'events.deferred', type: 'bool', fallback: false },
					{ name: 'other_conflicts', key: 'events.other_conflicts', type: 'bool', fallback: false },
					{ name: 'errors', key: 'events.errors', type: 'bool', fallback: true },
					{ name: 'block_starts_soon', key: 'events.block_soon', type: 'bool', fallback: false },
					int('minutes_before_a_block', 'events.block_soon_minutes', 1, 120, { fallback: 5 }),
				],
			},
		],
		sync: [
			{
				object: '',
				fields: [{ name: 'time_zone', key: 'timezone', required: true, options: timezones }],
			},
			{
				object: 'sync',
				fields: [
					int('interval_seconds', 'interval_seconds', 10, 86400, { fallback: 30 }),
					int('quiet_interval_seconds', 'quiet_interval_seconds', 10, 86400, { fallback: 300 }),
					int('debounce_seconds', 'debounce_seconds', 0, 300, { fallback: 10 }),
				],
			},
			{
				object: 'writing',
				fields: [
					{ name: 'dry_run', key: 'dry_run', type: 'bool', fallback: false },
					{ name: 'delete_past_blocks', key: 'delete_past_blocks', type: 'bool', fallback: false },
				],
			},
		],
	};

	/* ---------- where a path of the configuration is edited ---------- */

	const label = (name) => (name.charAt(0).toUpperCase() + name.slice(1)).replace(/_/g, ' ');
	const under = (path, key) => path === key || path.startsWith(key + '.') || path.startsWith(key + '[');

	/* The page, entry and field of a path the backend rejected, such as
	   `planning.rhythms[0].work_minutes`; null if no form holds it. */
	function locate(path, instance) {
		const sections = Object.keys(SPECS)
			.flatMap((page) =>
				SPECS[page].map((section) => ({ page: page, section: section, base: section.list || section.object })),
			)
			.sort((a, b) => b.base.length - a.base.length);
		for (const { page, section, base } of sections) {
			if (base && !under(path, base)) continue;
			let rest = base ? path.slice(base.length).replace(/^\./, '') : path;
			const parts = [t('page_' + page)];
			const index = section.list ? /^\[(\d+)\]\.?/.exec(rest) : null;
			if (index) {
				const item = (getPath(instance, base) || [])[Number(index[1])];
				parts.push(item && item[section.key] ? String(item[section.key]) : '#' + (Number(index[1]) + 1));
				rest = rest.slice(index[0].length);
			}
			const field = section.fields.find((f) => under(rest, f.key));
			if (field) parts.push(label(field.name));
			// The top level holds only the fields its form names.
			if (!base && !field) continue;
			return { page: page, parts: parts };
		}
		return null;
	}

	/* ---------- the unsaved changes ---------- */

	// Values that stay out of the list: an ntfy topic works like a password.
	const hidden = (f) => f.type === 'secret' || f.name === 'topic';

	function shown(value) {
		if (value === undefined || value === null || value === '') return t('not_set');
		if (typeof value === 'boolean') return t(value ? 'yes' : 'no');
		if (Array.isArray(value)) return value.join(', ') || t('not_set');
		if (value.windows)
			return (
				value.windows.map((w) => w.start + '–' + w.end).join(', ') +
				(value.max_minutes != null ? ' (' + t('at_most', { time: formatDuration(value.max_minutes) }) + ')' : '')
			);
		return typeof value === 'object' ? JSON.stringify(value) : String(value);
	}

	/* Without empty objects and lists, which say no more than a key left out. */
	function pruned(value) {
		if (Array.isArray(value)) return value.length ? value.map((v) => pruned(v)) : undefined;
		if (value === null || typeof value !== 'object') return value;
		const out = {};
		Object.keys(value)
			.sort()
			.forEach((key) => {
				const v = pruned(value[key]);
				if (v !== undefined) out[key] = v;
			});
		return Object.keys(out).length ? out : undefined;
	}

	/* Sets `path` in `obj` back to what `saved` has, without leaving empty
	   objects the saved file does not have. */
	function restore(obj, saved, path) {
		setPath(obj, path, RC.clone(getPath(saved, path)));
		const keys = path.split('.');
		while (keys.pop() && keys.length) {
			const at = keys.join('.');
			if (getPath(saved, at) === undefined && pruned(getPath(obj, at)) === undefined) setPath(obj, at, undefined);
		}
	}

	/* What the draft changes against the saved configuration, field by field
	   and entry by entry: { where, from, to, revert }. `revert` changes the
	   draft back; values are left out where they are not to be shown. */
	function changes(saved, draft) {
		const out = [];
		const rest = [RC.clone(saved), RC.clone(draft)];
		const fieldChanges = (before, after, fields, where) =>
			fields.forEach((f) => {
				const from = getPath(before, f.key);
				const to = getPath(after, f.key);
				if (same(pruned(from), pruned(to))) return;
				out.push(
					Object.assign(
						{ where: where.concat(label(f.name)).join(' › '), revert: () => restore(after, before, f.key) },
						hidden(f) ? {} : { from: shown(from), to: shown(to) },
					),
				);
			});
		Object.keys(SPECS).forEach((page) =>
			SPECS[page].forEach((section) => {
				const title = t('page_' + page);
				if (!section.list) {
					const object = (all) => (section.object ? getPath(all, section.object) : all) || {};
					section.fields.forEach((f) => {
						const path = section.object ? section.object + '.' + f.key : f.key;
						if (same(pruned(getPath(saved, path)), pruned(getPath(draft, path)))) return;
						out.push(
							Object.assign(
								{ where: title + ' › ' + label(f.name), revert: () => restore(draft, saved, path) },
								hidden(f)
									? {}
									: {
											from: shown(object(saved)[f.key] !== undefined ? object(saved)[f.key] : getPath(saved, path)),
											to: shown(getPath(draft, path)),
										},
							),
						);
						rest.forEach((r) => setPath(r, path, undefined));
					});
					return;
				}
				const old = getPath(saved, section.list) || [];
				const now = getPath(draft, section.list) || [];
				const find = (list, item) => list.find((x) => x[section.key] === item[section.key]);
				old.forEach((item, i) => {
					const other = find(now, item);
					const where = [title, String(item[section.key])];
					if (!other) {
						out.push({
							where: where.join(' › '),
							from: t('change_entry'),
							to: t('change_removed'),
							revert: () => {
								let list = getPath(draft, section.list);
								if (!Array.isArray(list)) setPath(draft, section.list, (list = []));
								list.splice(i, 0, RC.clone(item));
							},
						});
						return;
					}
					const known = out.length;
					fieldChanges(item, other, section.fields, where);
					const bare = (x) => {
						const copy = RC.clone(x);
						section.fields.forEach((f) => setPath(copy, f.key, undefined));
						return pruned(copy);
					};
					if (out.length === known && !same(bare(item), bare(other))) {
						out.push({
							where: where.join(' › '),
							revert: () => {
								now[now.indexOf(other)] = RC.clone(item);
							},
						});
					}
				});
				now
					.filter((item) => !find(old, item))
					.forEach((item) => {
						out.push({
							where: title + ' › ' + item[section.key],
							from: t('change_none'),
							to: t('change_added'),
							revert: () => {
								now.splice(now.indexOf(item), 1);
							},
						});
					});
				rest.forEach((r) => setPath(r, section.list, undefined));
			}),
		);
		// What no form shows, by its top-level key.
		const [a, b] = rest.map((r) => pruned(r) || {});
		new Set(Object.keys(a).concat(Object.keys(b))).forEach((key) => {
			if (key !== 'schema_version' && !same(a[key], b[key]))
				out.push({ where: key, revert: () => restore(draft, saved, key) });
		});
		return out;
	}

	/* ---------- helpers for options ---------- */

	function ids(path) {
		return (getPath(RC.config.instance, path) || []).map((x) => x.id).filter(Boolean);
	}

	/* The calendars a connection test found, per account id, for this
	   browser session: paths, names and kinds only. */
	const COLLECTIONS_KEY = 'recupero-collections';
	const collections = {
		all() {
			try {
				const found = JSON.parse(sessionStorage.getItem(COLLECTIONS_KEY) || '{}');
				return found && typeof found === 'object' && !Array.isArray(found) ? found : {};
			} catch (e) {
				return {};
			}
		},
		/* The account's calendars that can hold `kind` (tasks, events), or
		   undefined if the account was not tested in this session. */
		of(account, kind) {
			const found = collections.all()[account];
			return Array.isArray(found) ? found.filter((c) => c[kind]) : undefined;
		},
		remember(account, found) {
			const all = collections.all();
			all[account] = found;
			sessionStorage.setItem(COLLECTIONS_KEY, JSON.stringify(all));
			document.dispatchEvent(new CustomEvent('rc:collections'));
		},
	};

	/* ---------- path check ---------- */

	// One lookup per account and page: every entry of an account asks for the
	// same list, and the server limits connection tests.
	const lookups = new Map();

	/* The account's collections as { found }, or why they are unknown as
	   { reason }. A list found earlier in this session is used as it is. */
	async function lookUp(id) {
		const known = collections.all()[id];
		if (Array.isArray(known)) return { found: known };
		const account = (getPath(RC.config.instance, 'accounts') || []).find((a) => a.id === id);
		const request = account && savedTest(account, RC.config.file && RC.config.file.instance);
		if (!request) return { reason: t('path_account_unsaved') };
		const result = await RC.api('POST', '/api/caldav-test', request);
		if (result.status === 429) return { reason: t('too_many_tests') };
		if (result.status !== 200) return { reason: RC.reason(result) };
		if (result.data.error) return { reason: t('caldav_error_' + result.data.error) };
		return { found: result.data.collections };
	}

	/* For an entry that is new or whose account or path differs from the saved
	   file: a note that fills once the server has been asked, and stays empty
	   if the path is there. Saving stays possible. Null for any other entry. */
	function pathNote(section, item) {
		const field = section.fields.find((f) => f.picker);
		if (!field || !item.collection) return null;
		const file = RC.config.file && RC.config.file.instance;
		const saved = ((file && getPath(file, section.list)) || []).find((x) => x[section.key] === item[section.key]);
		if (saved && saved.account === item.account && saved.collection === item.collection) return null;
		const note = RC.el('div', { class: 'rc-path-note', role: 'status' });
		const vars = { name: String(item[section.key]), path: item.collection, account: item.account };
		const bare = (path) => String(path).replace(/\/+$/, '');
		if (!lookups.has(item.account)) lookups.set(item.account, lookUp(item.account));
		lookups.get(item.account).then((answer) => {
			if (!answer.found) RC.message(note, t('path_unchecked', Object.assign({ reason: answer.reason }, vars)), 'info');
			else if (!answer.found.some((c) => c[field.picker] && bare(c.path) === bare(item.collection)))
				RC.message(note, t('path_missing_' + field.picker, vars), 'warn');
		});
		return note;
	}

	/* Under a collection field: a list of the account's calendars to pick
	   from, once a connection test has found them, or a button that finds
	   them. Typing the path stays possible. */
	function attachPicker(form, f) {
		if (!f.picker) return;
		const input = form.querySelector('[name="' + CSS.escape(f.name) + '"]');
		if (!input || input.tagName !== 'INPUT') return;
		let box = form.querySelector('[data-rc-picker="' + CSS.escape(f.name) + '"]');
		if (!box) {
			box = RC.el('div', { 'data-rc-picker': f.name, class: 'rc-picker' });
			input.after(box);
		}
		const id = FIELD.read(form, { name: 'account' });
		const account = (getPath(RC.config.instance, 'accounts') || []).find((a) => a.id === id);
		if (!account) {
			box.replaceChildren(
				RC.el('small', {
					class: 'rc-muted',
					text: t(id ? 'picker_unknown_account' : 'picker_no_account', { account: id }),
				}),
			);
			return;
		}
		const find = RC.button(t('picker_find', { account: id }), () => RC.views.caldavTest(account));
		const found = collections.of(id, f.picker);
		if (!found) {
			box.replaceChildren(RC.el('div', { class: 'rc-actions' }, [find]));
			return;
		}
		const selectId = input.id + '-picker';
		const current = input.value.trim();
		const choices = [RC.el('option', { value: '', text: t(found.length ? 'picker_choose' : 'picker_none') })];
		if (f.picker === 'tasks') choices.push(RC.el('option', { value: '*', text: t('picker_all_lists') }));
		sortAZ(found, (c) => c.name || c.path).forEach((c) =>
			choices.push(RC.el('option', { value: c.path, text: (c.name ? c.name + ' – ' : '') + c.path })),
		);
		const select = RC.el(
			'select',
			{
				id: selectId,
				onchange: () => {
					if (!select.value) return;
					input.value = select.value === '*' ? '' : select.value;
					input.dispatchEvent(new Event('change', { bubbles: true }));
				},
			},
			choices,
		);
		select.value = found.some((c) => c.path === current) ? current : f.picker === 'tasks' && !current ? '*' : '';
		box.replaceChildren(
			RC.el('label', { for: selectId, text: t('picker_label', { account: id }) }),
			select,
			RC.el('div', { class: 'rc-actions' }, [find]),
		);
		find.textContent = t('picker_find_again');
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
		datalist.replaceChildren(...sortAZ(f.options()).map((v) => RC.el('option', { value: v })));
	}

	/* A number field tells the browser the limits its check uses. The forms
	   are novalidate, so the message stays the one from parse(). */
	function attachLimits(form, f) {
		if (f.type !== 'int') return;
		const input = form.querySelector('[name="' + CSS.escape(f.name) + '"]');
		if (!input) return;
		Object.entries({ min: f.min, max: f.max, step: 1, inputmode: 'numeric' }).forEach(([name, value]) =>
			input.setAttribute(name, value),
		);
	}

	/* A single checkbox is named by its setting, not by the "yes" the form
	   syntax puts next to it under a caption. */
	function nameCheckbox(form, f) {
		if (f.type !== 'bool') return;
		const input = form.querySelector('[name="' + CSS.escape(f.name) + '"]');
		const set = input && input.closest && input.closest('fieldset');
		const caption = set && set.querySelector('legend');
		if (!caption || set.querySelectorAll('input').length !== 1) return;
		const label = input.closest('label');
		label.replaceChildren(input, ' ' + caption.textContent.trim());
		label.className = 'rc-check';
		set.replaceWith(label);
	}

	/* ---------- categories: chosen from those on the server ---------- */

	/* The categories to choose from: those found on the server
	   (RC.categories) and those `current` already names, once each
	   without regard to case, A–Z. */
	function categoryChoices(current) {
		const seen = new Map();
		(RC.categories || []).concat(current || []).forEach((c) => {
			const name = String(c).trim();
			if (name && !seen.has(fold(name))) seen.set(fold(name), name);
		});
		return sortAZ(Array.from(seen.values()));
	}

	/* Under a field that takes categories: for a list ('many') a box of
	   checkboxes, for one name ('one') a list to pick from, both A–Z. The
	   text field stays the value the form reads, so a category nothing
	   uses yet can be typed. If the server has none, a hint says so. */
	function attachCategories(form, f) {
		if (!f.categories) return;
		const input = form.querySelector('[name="' + CSS.escape(f.name) + '"]');
		if (!input || input.tagName !== 'INPUT') return;
		let box = form.querySelector('[data-rc-categories="' + CSS.escape(f.name) + '"]');
		if (!box) {
			box = RC.el('div', { 'data-rc-categories': f.name, class: 'rc-picker rc-categories' });
			input.after(box);
			// What is typed shows in the list; a new name rebuilds it.
			input.addEventListener('change', () => {
				const checks = Array.from(box.querySelectorAll('input[type=checkbox]'));
				const typed = list(input.value);
				if (f.categories === 'many' && typed.every((v) => !v.trim() || checks.some((c) => fold(c.value) === fold(v)))) {
					const chosen = typed.map(fold);
					checks.forEach((c) => {
						c.checked = chosen.indexOf(fold(c.value)) >= 0;
					});
				} else {
					attachCategories(form, f);
				}
			});
		}
		const current = f.categories === 'many' ? list(input.value) : [input.value];
		const choices = categoryChoices(current);
		// Nothing to say while the categories are still asked for.
		const hint =
			!RC.categories || RC.categories.length
				? null
				: RC.el('small', {
						class: 'rc-muted',
						text: t(f.categories === 'many' ? 'categories_none_many' : 'categories_none_one'),
					});
		const id = input.id + '-categories';
		if (f.categories === 'one') {
			if (!choices.length) {
				box.replaceChildren(...[hint].filter(Boolean));
				return;
			}
			const select = RC.el(
				'select',
				{
					id: id,
					onchange: () => {
						if (!select.value) return;
						input.value = select.value;
						input.dispatchEvent(new Event('change', { bubbles: true }));
					},
				},
				[RC.el('option', { value: '', text: t('categories_choose') })].concat(
					choices.map((c) => RC.el('option', { value: c, text: c })),
				),
			);
			select.value = categoryValue(select, input.value);
			box.replaceChildren(...[RC.el('label', { for: id, text: t('categories_label') }), select, hint].filter(Boolean));
			return;
		}
		const chosen = current.map(fold);
		const checks = choices.map((c) =>
			RC.el('label', {}, [
				RC.el('input', {
					type: 'checkbox',
					value: c,
					checked: chosen.indexOf(fold(c)) >= 0,
					onchange: (e) => {
						const values = list(input.value).filter((v) => fold(v) !== fold(c));
						if (e.target.checked) values.push(c);
						input.value = values.join(', ');
						input.dispatchEvent(new Event('change', { bubbles: true }));
					},
				}),
				c,
			]),
		);
		box.replaceChildren(
			...[
				choices.length
					? RC.el(
							'fieldset',
							{ id: id, class: 'rc-category-list' },
							[RC.el('legend', { text: t('categories_label') })].concat(checks),
						)
					: null,
				hint,
			].filter(Boolean),
		);
	}

	/* The option of `select` that is `value` without regard to case, or ''. */
	function categoryValue(select, value) {
		const option = Array.from(select.options).find((o) => o.value && fold(o.value) === fold(value));
		return option ? option.value : '';
	}

	/* ---------- calendars and task lists: chosen from those set up ---------- */

	/* The name a connection test found for a collection, if any. */
	function collectionName(account, path, kind) {
		const found = collections.of(account, kind) || [];
		const hit = found.find((c) => c.path === path);
		return hit && hit.name ? hit.name : '';
	}

	/* What a context can name: the calendars and the task lists set up on
	   the Task lists & calendars page, by ID, each with its name on the
	   server (once a connection test found it) or its path. */
	function calendarChoices() {
		return (getPath(RC.config.instance, 'calendars') || [])
			.filter((c) => c.id)
			.map((c) => ({
				value: c.id,
				text: c.id + ' – ' + (collectionName(c.account, c.collection, 'events') || c.collection || ''),
			}));
	}

	function taskListChoices() {
		return (getPath(RC.config.instance, 'task_sources') || [])
			.filter((s) => s.id)
			.map((s) => ({
				value: s.id,
				text:
					s.id +
					' – ' +
					(s.collection ? collectionName(s.account, s.collection, 'tasks') || s.collection : t('picker_all_lists')),
			}));
	}

	/* Under a list field of IDs: a box of checkboxes, A–Z, of what
	   `f.choices` offers, plus any ID the field names that is not set up.
	   The text field stays the value the form reads. If nothing is set up,
	   a hint says where to do it, and typing stays possible. */
	function attachChoices(form, f) {
		if (!f.choices) return;
		const input = form.querySelector('[name="' + CSS.escape(f.name) + '"]');
		if (!input || input.tagName !== 'INPUT') return;
		let box = form.querySelector('[data-rc-choices="' + CSS.escape(f.name) + '"]');
		if (!box) {
			box = RC.el('div', { 'data-rc-choices': f.name, class: 'rc-picker rc-categories' });
			input.after(box);
			input.addEventListener('change', () => attachChoices(form, f));
		}
		const offered = f.choices();
		const current = list(input.value);
		const choices = sortAZ(
			offered.concat(
				current
					.filter((v) => !offered.some((c) => c.value === v))
					.map((v) => ({ value: v, text: t('choice_unknown', { id: v }) })),
			),
			(c) => c.value,
		);
		const id = input.id + '-choices';
		const checks = choices.map((c) =>
			RC.el('label', {}, [
				RC.el('input', {
					type: 'checkbox',
					value: c.value,
					checked: current.indexOf(c.value) >= 0,
					onchange: (e) => {
						const values = list(input.value).filter((v) => v !== c.value);
						if (e.target.checked) values.push(c.value);
						input.value = values.join(', ');
						input.dispatchEvent(new Event('change', { bubbles: true }));
					},
				}),
				c.text,
			]),
		);
		box.replaceChildren(
			...[
				choices.length
					? RC.el(
							'fieldset',
							{ id: id, class: 'rc-category-list' },
							[RC.el('legend', { text: t(f.choicesLabel) })].concat(checks),
						)
					: null,
				offered.length ? null : RC.el('small', { class: 'rc-muted', text: t(f.choicesNone) }),
			].filter(Boolean),
		);
	}

	/* ---------- rhythm: chosen, or made from a template ---------- */

	/* A rhythm made from a template in a context form, waiting to be added
	   to planning.rhythms when that context is applied: form → rhythm. */
	const pendingRhythms = new WeakMap();
	const sameRhythm = (a, b) =>
		['work_minutes', 'break_minutes', 'long_break_minutes', 'long_break_after'].every(
			(k) => (a[k] == null ? null : a[k]) === (b[k] == null ? null : b[k]),
		);

	/* The rhythm for a template: one already set up with the same minutes,
	   or a new one with an ID of its own. */
	function rhythmFor(template) {
		const rhythms = getPath(RC.config.instance, 'planning.rhythms') || [];
		const known = rhythms.find((r) => sameRhythm(r, template));
		return known
			? { rhythm: known, exists: true }
			: {
					rhythm: fromTemplate(
						template,
						rhythms.map((r) => r.id),
					),
					exists: false,
				};
	}

	/* Under the rhythm field: the rhythms set up, A–Z, to pick from; if the
	   field is empty, the templates to make one from and a link to the
	   Planning page. A rhythm from a template is added with the context. */
	function attachRhythm(form, f) {
		if (!f.rhythms) return;
		const input = form.querySelector('[name="' + CSS.escape(f.name) + '"]');
		if (!input || input.tagName !== 'INPUT') return;
		let box = form.querySelector('[data-rc-rhythm="' + CSS.escape(f.name) + '"]');
		if (!box) {
			box = RC.el('div', { 'data-rc-rhythm': f.name, class: 'rc-picker rc-rhythm' });
			input.after(box);
			input.addEventListener('change', () => attachRhythm(form, f));
		}
		const value = input.value.trim();
		const pending = pendingRhythms.get(form);
		if (pending && pending.id !== value) pendingRhythms.delete(form);
		const set = (id) => {
			input.value = id;
			input.dispatchEvent(new Event('change', { bubbles: true }));
		};
		const parts = [];
		const rhythms = sortAZ(getPath(RC.config.instance, 'planning.rhythms') || [], (r) => r.id);
		if (rhythms.length) {
			const id = input.id + '-rhythms';
			const select = RC.el(
				'select',
				{
					id: id,
					onchange: () => {
						if (select.value) set(select.value);
					},
				},
				[RC.el('option', { value: '', text: t('rhythm_choose') })].concat(
					rhythms.map((r) => RC.el('option', { value: r.id, text: rhythmText(r) })),
				),
			);
			select.value = rhythms.some((r) => r.id === value) ? value : '';
			parts.push(RC.el('label', { for: id, text: t('rhythm_label') }), select);
		}
		if (pendingRhythms.has(form)) {
			parts.push(RC.el('small', { class: 'rc-muted', text: t('rhythm_pending', { id: value }) }));
		} else if (!value) {
			parts.push(RC.el('small', { class: 'rc-muted', text: t('rhythm_none') }));
			parts.push(
				RC.el(
					'div',
					{ class: 'rc-actions', role: 'group', 'aria-label': t('rhythm_from_template') },
					[RC.el('span', { class: 'rc-muted', text: t('rhythm_from_template') })].concat(
						RHYTHM_TEMPLATES.map((template) =>
							RC.button(template.name, () => {
								const made = rhythmFor(template);
								if (!made.exists) pendingRhythms.set(form, made.rhythm);
								set(made.rhythm.id);
								input.focus();
							}),
						),
					),
				),
			);
			parts.push(
				RC.el('p', { class: 'rc-rhythm-create' }, [
					RC.el('a', { href: '?page=planning#rhythms', text: t('rhythm_create') }),
				]),
			);
		}
		box.replaceChildren(...parts);
	}

	/* When a context is applied: the rhythm a template made for it, if the
	   context still names it. */
	function addPendingRhythm(form, item) {
		const pending = pendingRhythms.get(form);
		pendingRhythms.delete(form);
		if (!pending || item.rhythm !== pending.id) return false;
		const planning = getPath(RC.config.instance, 'planning') || {};
		if (!getPath(RC.config.instance, 'planning')) setPath(RC.config.instance, 'planning', planning);
		if (!Array.isArray(planning.rhythms)) planning.rhythms = [];
		if (planning.rhythms.some((r) => r.id === pending.id)) return false;
		planning.rhythms.push(pending);
		return true;
	}

	/* ---------- working hours: a table, one row per time window ---------- */

	const clockMinutes = (s) => {
		const [h, m] = s.split(':').map(Number);
		return h * 60 + m;
	};
	const clockText = (n) => String(Math.floor(n / 60)).padStart(2, '0') + ':' + String(n % 60).padStart(2, '0');

	/* The columns of the working-hours table, in order: what each value
	   means stands above it. */
	const HOURS_COLUMNS = ['hours_day', 'window_from', 'window_to', 'hours_windows', 'hours_total', 'hours_budget'];

	/* The table all weekdays of a form share, made before the first of them. */
	function hoursTable(form, before) {
		let set = form.querySelector('.rc-hours-set');
		if (!set) {
			const head = RC.el(
				'tr',
				{},
				HOURS_COLUMNS.map((key, i) =>
					RC.el('th', { scope: 'col', class: 'rc-col-' + i }, [
						key === 'hours_windows' ? RC.el('span', { class: 'rc-sr', text: t(key) }) : t(key),
					]),
				),
			);
			set = RC.el('fieldset', { class: 'rc-hours-set', id: (form.id || 'rc-form') + '-hours' }, [
				RC.el('legend', { text: t('working_hours') }),
				RC.el('table', { class: 'rc-hours-table' }, [RC.el('thead', {}, [head])]),
			]);
			set.querySelector('table').before(hoursTools(set));
			before.before(set);
		}
		return set.querySelector('table');
	}

	/* ---------- working hours: presets and changes to all days ---------- */

	const weekdays = (keys, windows) => Object.fromEntries(keys.map((k) => [k, { windows: windows }]));
	const MON_FRI = ['mon', 'tue', 'wed', 'thu', 'fri'];

	/* Common working weeks to start from; like the rhythm templates they
	   are data of the UI and only fill the form. Their names are their
	   summaries (weekSummary), so they read like the list of contexts. */
	const HOURS_PRESETS = [
		weekdays(MON_FRI, [{ start: '09:00', end: '17:00' }]),
		weekdays(MON_FRI, [{ start: '08:00', end: '16:00' }]),
		weekdays(MON_FRI, [
			{ start: '08:00', end: '12:00' },
			{ start: '13:00', end: '17:00' },
		]),
		Object.assign(
			weekdays(['mon', 'tue', 'wed', 'thu'], [{ start: '08:00', end: '17:00' }]),
			weekdays(['fri'], [{ start: '08:00', end: '13:00' }]),
		),
		weekdays(MON_FRI, [{ start: '09:00', end: '13:00' }]),
		weekdays(MON_FRI, [{ start: '18:00', end: '21:00' }]),
		weekdays(['sat', 'sun'], [{ start: '10:00', end: '16:00' }]),
	];

	/* Daily maximums to set on every day with hours; null takes it away. */
	const BUDGET_PRESETS = [null, 120, 240, 360, 480];

	const dayEnd = (w) => (w.end === '24:00' || w.end === '00:00' ? 1440 : clockMinutes(w.end));
	const windowSum = (day) => day.windows.reduce((s, w) => s + Math.max(0, dayEnd(w) - clockMinutes(w.start)), 0);
	const endText = (n) => (n === 1440 ? '24:00' : clockText(n));

	/* A day with its first start ('start') or its last end ('end') moved by
	   `delta` minutes, or the day as it was if that would leave the day or
	   make a window empty. Moving both is shifting the day; moving one is
	   making it longer or shorter. */
	function moveHours(day, edge, delta) {
		if (!day || !day.windows.length) return day;
		const windows = day.windows.map((w) => ({ start: w.start, end: w.end }));
		if (edge === 'start') {
			const w = windows[0];
			const start = clockMinutes(w.start) + delta;
			if (start < 0 || start >= dayEnd(w)) return day;
			w.start = clockText(start);
		} else {
			const w = windows[windows.length - 1];
			const end = dayEnd(w) + delta;
			if (end > 1440 || end <= clockMinutes(w.start)) return day;
			w.end = endText(end);
		}
		return Object.assign({}, day, { windows: windows });
	}

	/* A day with its daily maximum `delta` minutes higher or lower; without
	   one, from the sum of its windows. A maximum that reaches the sum is
	   none: the windows hold no more. It never drops below an hour. */
	function moveBudget(day, delta) {
		if (!day || !day.windows.length) return day;
		const sum = windowSum(day);
		const base = day.max_minutes != null ? Math.min(day.max_minutes, sum) : sum;
		const max = Math.max(base + delta, Math.min(60, base));
		const moved = Object.assign({}, day);
		if (max >= sum) delete moved.max_minutes;
		else moved.max_minutes = max;
		return moved;
	}

	/* Above the table: a preset of working hours and of the daily maximum
	   to fill all days with, and buttons that move the start, the end or
	   the maximum of every day by an hour. They change the form only; the
	   context changes with Apply, like everything typed. */
	function hoursTools(set) {
		const days = () =>
			Array.from(set.querySelectorAll('tbody.rc-day')).map((group) => {
				const input = group.querySelector('input[type=hidden]');
				let day;
				try {
					day = textToHours(input.value) || { windows: [] };
				} catch (e) {
					day = null;
				}
				return { group: group, input: input, key: DAYS.find(([name]) => name === input.name)[1], day: day };
			});
		const said = RC.el('p', { class: 'rc-hours-said rc-muted', 'aria-live': 'polite' });
		const write = (change, message) => {
			days().forEach((d) => {
				const day = change(d.day, d.key);
				if (!day || day === d.day) return;
				d.input.value = hoursToText(day.windows.length ? day : null);
				renderHours(d.group, d.input, day);
				d.input.dispatchEvent(new Event('change', { bubbles: true }));
			});
			said.textContent = message;
		};

		const presetId = set.id + '-preset';
		const preset = RC.el(
			'select',
			{ id: presetId },
			HOURS_PRESETS.map((hours, i) => RC.el('option', { value: i, text: weekSummary(hours) })),
		);
		const usePreset = RC.button(t('preset_use'), () => {
			const hours = HOURS_PRESETS[Number(preset.value)];
			if (days().some((d) => !d.day || d.day.windows.length) && !window.confirm(t('preset_replace'))) return;
			write(
				(day, key) => (hours[key] ? { windows: hours[key].windows.slice() } : { windows: [] }),
				t('preset_used', { name: weekSummary(hours) }),
			);
		});
		const budgetId = set.id + '-budget';
		const budget = RC.el(
			'select',
			{ id: budgetId },
			BUDGET_PRESETS.map((m, i) =>
				RC.el('option', { value: i, text: m == null ? t('budget_none') : formatDuration(m) }),
			),
		);
		const useBudget = RC.button(t('budget_set'), () => {
			const max = BUDGET_PRESETS[Number(budget.value)];
			write(
				(day) => {
					if (!day || !day.windows.length) return day;
					const moved = Object.assign({}, day);
					if (max == null) delete moved.max_minutes;
					else moved.max_minutes = max;
					return moved;
				},
				t('budget_used', { name: budget.options[budget.selectedIndex].text }),
			);
		});
		useBudget.setAttribute('aria-label', t('budget_use'));

		const step = (key, change) => {
			const pair = (sign) => {
				const b = RC.button((sign < 0 ? '−' : '+') + '1 h', () =>
					write((day) => change(day, sign * 60), t(key + (sign < 0 ? '_less' : '_more'))),
				);
				b.setAttribute('aria-label', t(key + (sign < 0 ? '_less' : '_more')));
				return b;
			};
			return RC.el('span', { class: 'rc-hours-step', role: 'group', 'aria-label': t(key) }, [
				RC.el('span', { class: 'rc-muted', 'aria-hidden': 'true', text: t(key) }),
				pair(-1),
				pair(1),
			]);
		};
		return RC.el('div', { class: 'rc-hours-tools' }, [
			RC.el('div', { class: 'rc-hours-presets' }, [
				RC.el('span', {}, [RC.el('label', { for: presetId, text: t('preset_hours') }), preset, usePreset]),
				RC.el('span', {}, [RC.el('label', { for: budgetId, text: t('preset_budget') }), budget, useBudget]),
			]),
			RC.el('div', { class: 'rc-hours-steps', role: 'group', 'aria-label': t('all_days') }, [
				RC.el('span', { class: 'rc-hours-all', 'aria-hidden': 'true', text: t('all_days') }),
				step('move_start', (day, delta) => moveHours(day, 'start', delta)),
				step('move_end', (day, delta) => moveHours(day, 'end', delta)),
				step('move_budget', moveBudget),
			]),
			said,
		]);
	}

	/* The text field of a weekday ("08:00-12:00 / 480") stays the value the
	   form reads; it is hidden, and the day's rows in the table edit it: one
	   row per time window with from and to, the sum of the windows and the
	   daily budget in hours and minutes. Every day is a group of rows of its
	   own (a tbody), so a second window gets a row of its own and all time
	   pickers line up. A time picker cannot show 24:00, so an end of 00:00
	   means midnight at the end of the day. */
	function attachHours(form, f) {
		if (f.type !== 'hours') return;
		const input = form.querySelector('[name="' + CSS.escape(f.name) + '"]');
		if (!input || input.tagName !== 'INPUT') return;
		let group = input.closest('tbody.rc-day');
		if (!group) {
			const label = form.querySelector('label[for="' + CSS.escape(input.id) + '"]');
			const table = hoursTable(form, label || input);
			const name = RC.el('th', { scope: 'rowgroup', class: 'rc-day-name' });
			if (label) {
				label.removeAttribute('for');
				label.id = input.id + '-label';
				name.appendChild(label);
			}
			input.type = 'hidden';
			name.appendChild(input);
			group = RC.el('tbody', { class: 'rc-day', 'aria-labelledby': input.id + '-label' });
			group.appendChild(RC.el('tr', {}, [name]));
			table.appendChild(group);
		}
		let day;
		try {
			day = textToHours(input.value) || { windows: [] };
		} catch (e) {
			day = { windows: [] };
		}
		renderHours(group, input, day);
	}

	function renderHours(group, input, day) {
		const name = group.querySelector('th.rc-day-name');
		const dayName = name.textContent.trim();
		const errorRow = group.querySelector('tr.rc-day-error');
		const windows = day.windows.map((w) => ({ start: w.start, end: w.end === '24:00' ? '00:00' : w.end }));
		const span = Math.max(windows.length, 1);
		const total = RC.el('td', { class: 'rc-day-total', 'data-label': t('hours_total') });
		const hoursIn = RC.el('input', {
			type: 'number',
			min: 0,
			max: 24,
			inputmode: 'numeric',
			'aria-label': t('budget_hours_of', { day: dayName }),
		});
		const minutesIn = RC.el('input', {
			type: 'number',
			min: 0,
			max: 59,
			step: 5,
			inputmode: 'numeric',
			'aria-label': t('budget_minutes_of', { day: dayName }),
		});
		if (day.max_minutes != null) {
			hoursIn.value = Math.floor(day.max_minutes / 60);
			minutesIn.value = day.max_minutes % 60;
		}
		const endOf = (w) => (w.end === '00:00' ? 1440 : clockMinutes(w.end));
		const showTotal = () => {
			const sum = windows.reduce(
				(s, w) => (w.start && w.end ? s + Math.max(0, endOf(w) - clockMinutes(w.start)) : s),
				0,
			);
			total.textContent = windows.length ? formatDuration(sum) : '';
		};

		// Writes the rows back into the hidden field, which checks it.
		const sync = () => {
			const text = windows.map((w) => w.start + '-' + (w.end === '00:00' ? '24:00' : w.end)).join(', ');
			const h = hoursIn.value.trim();
			const m = minutesIn.value.trim();
			let budget = '';
			if (h || m) budget = ' / ' + ((Number(h) || 0) * 60 + (Number(m) || 0) || 'none');
			input.value = windows.length ? text + budget : '';
			showTotal();
			input.dispatchEvent(new Event('change', { bubbles: true }));
		};
		const redraw = () => {
			sync();
			renderHours(group, input, textToHoursLoose(input.value));
			const times = group.querySelectorAll('input[type=time]');
			if (times.length) times[times.length - 2].focus();
			else group.querySelector('.rc-day-add').focus();
		};

		const lastEnd = windows.length ? endOf(windows[windows.length - 1]) : 0;
		const add = RC.button(
			windows.length ? '+' : t('add_hours'),
			() => {
				const start = windows.length && Number.isFinite(lastEnd) ? lastEnd : 9 * 60;
				const end = windows.length ? Math.min(start + 60, 1440) : 17 * 60;
				windows.push({ start: clockText(start), end: end === 1440 ? '00:00' : clockText(end) });
				redraw();
			},
			'secondary rc-day-add',
		);
		if (windows.length) add.setAttribute('aria-label', t('add_window_of', { day: dayName }));
		add.disabled = windows.length > 0 && lastEnd >= 1440;

		const budget = RC.el(
			'td',
			{ class: 'rc-day-budget', 'data-label': t('hours_budget') },
			windows.length
				? [
						RC.el('span', { class: 'rc-budget-fields' }, [
							hoursIn,
							RC.el('span', { 'aria-hidden': 'true', text: t('unit_hours') }),
							minutesIn,
							RC.el('span', { 'aria-hidden': 'true', text: t('unit_minutes') }),
						]),
					]
				: [],
		);
		hoursIn.addEventListener('change', sync);
		minutesIn.addEventListener('change', sync);

		name.rowSpan = span;
		let rows;
		if (!windows.length) {
			rows = [
				RC.el('tr', {}, [
					name,
					RC.el('td', { colspan: 2, class: 'rc-day-off' }, [RC.el('span', { class: 'rc-muted', text: t('day_off') })]),
					RC.el('td', { class: 'rc-window-actions' }, [add]),
					total,
					budget,
				]),
			];
		} else {
			rows = windows.map((w, i) => {
				const n = i + 1;
				const from = RC.el('input', {
					type: 'time',
					value: w.start,
					'aria-label': t('window_from_of', { day: dayName, n: n }),
					onchange: () => {
						w.start = from.value;
						sync();
					},
				});
				const to = RC.el('input', {
					type: 'time',
					value: w.end,
					'aria-label': t('window_to_of', { day: dayName, n: n }),
					onchange: () => {
						w.end = to.value;
						sync();
					},
				});
				const drop = RC.button(
					'×',
					() => {
						windows.splice(i, 1);
						redraw();
					},
					'secondary rc-range-remove',
				);
				drop.setAttribute('aria-label', t('remove_window_of', { day: dayName, n: n }));
				const last = i === windows.length - 1;
				return RC.el('tr', { class: last ? 'rc-window rc-window-last' : 'rc-window' }, [
					i === 0 ? name : null,
					RC.el('td', { class: 'rc-window-from' }, [from]),
					RC.el('td', { class: 'rc-window-to' }, [to]),
					RC.el('td', { class: 'rc-window-actions' }, [drop, last ? add : null]),
					// Below all windows of the day, so that the focus order is the visual one.
					last ? total : RC.el('td', { class: 'rc-day-blank' }),
					last ? budget : RC.el('td', { class: 'rc-day-blank' }),
				]);
			});
		}
		group.replaceChildren(...rows.concat(errorRow ? [errorRow] : []));
		showTotal();
		markDay(group);
	}

	/* The windows of a day as typed so far, even if not valid yet. */
	function textToHoursLoose(text) {
		const [windowsText, maxText] = String(text || '').split('/');
		const windows = list(windowsText).map((w) => {
			const [start, end] = w.split('-');
			return { start: start || '', end: end || '' };
		});
		const max = parseInt(maxText, 10);
		return { windows: windows, max_minutes: Number.isNaN(max) ? undefined : max };
	}

	/* ---------- advanced options: folded away ---------- */

	/* Fields marked `advanced` go into a closed <details>; its summary says
	   which of them are set, so that nothing set is hidden unnoticed. */
	function foldAdvanced(form, section, obj) {
		const fields = section.fields.filter((f) => f.advanced);
		if (!fields.length || !form.querySelector('[name="' + CSS.escape(fields[0].name) + '"]')) return;
		let box = form.querySelector('details.rc-advanced');
		if (!box) {
			box = RC.el('details', { class: 'rc-advanced' }, [
				RC.el('summary', {}, [t('advanced_options'), RC.el('span', { class: 'rc-advanced-set' })]),
			]);
			let placed = false;
			fields.forEach((f) => {
				const input = form.querySelector('[name="' + CSS.escape(f.name) + '"]');
				if (!input) return;
				const label = form.querySelector('label[for="' + CSS.escape(input.id) + '"]');
				if (!placed) {
					(label || input).before(box);
					placed = true;
				}
				const extras = [];
				for (
					let n = input.nextElementSibling;
					n && (n.tagName === 'DATALIST' || n.classList.contains('rc-picker'));
					n = n.nextElementSibling
				)
					extras.push(n);
				box.append(...[label, input].concat(extras).filter(Boolean));
			});
		}
		const set = fields
			.filter((f) => {
				const v = getPath(obj || {}, f.key);
				return v != null && !(Array.isArray(v) && !v.length) && v !== '';
			})
			.map((f) => {
				const input = form.querySelector('[name="' + CSS.escape(f.name) + '"]');
				const label = input && form.querySelector('label[for="' + CSS.escape(input.id) + '"]');
				return label ? label.textContent.trim() : f.name;
			});
		box.querySelector('.rc-advanced-set').textContent = set.length ? ' · ' + set.join(', ') : '';
	}

	/* ---------- field errors ---------- */

	let errorCount = 0;

	function fieldLabel(form, input, f) {
		const node = input.id && form.querySelector('label[for="' + CSS.escape(input.id) + '"]');
		return (node && node.textContent.replace(/\s*\*\s*$/, '').trim()) || label(f.name);
	}

	function showError(form, f, message) {
		const input = form.querySelector('[name="' + CSS.escape(f.name) + '"]');
		if (!input) return;
		// A weekday's note is a row of its own below the day's windows.
		const day = input.closest('tbody.rc-day');
		const holder = day || input.closest('fieldset') || (input.type === 'checkbox' && input.closest('label')) || input;
		const box = input.closest('details');
		if (message && box) box.open = true;
		let note = (day || holder.parentNode).querySelector('[data-rc-error="' + CSS.escape(f.name) + '"]');
		if (message) {
			input.setAttribute('aria-invalid', 'true');
			if (!note) {
				errorCount += 1;
				note = RC.el('small', { 'data-rc-error': f.name, id: 'rc-error-' + errorCount, class: 'rc-field-error' });
				if (day)
					day.appendChild(
						RC.el('tr', { class: 'rc-day-error' }, [RC.el('td', { colspan: HOURS_COLUMNS.length }, [note])]),
					);
				else holder.after(note);
			}
			// Read out with the field, for screen readers.
			input.setAttribute('aria-describedby', note.id);
			// The message names the field by its label on the page.
			note.textContent = message.replace('{field}', fieldLabel(form, input, f));
		} else {
			input.removeAttribute('aria-invalid');
			input.removeAttribute('aria-describedby');
			if (note) (note.closest('tr.rc-day-error') || note).remove();
		}
		if (day) markDay(day);
	}

	/* A weekday's error belongs to the fields one sees, not only to the
	   hidden one that holds the day's text. */
	function markDay(day) {
		const note = day.querySelector('tr.rc-day-error [data-rc-error]');
		day.querySelectorAll('input[type=time], input[type=number]').forEach((input) => {
			if (note) {
				input.setAttribute('aria-invalid', 'true');
				input.setAttribute('aria-describedby', note.id);
			} else {
				input.removeAttribute('aria-invalid');
				input.removeAttribute('aria-describedby');
			}
		});
	}

	/* Reads all fields of `form` into `target`, a copy of `existing` (or of
	   the section's object); returns false if a field is invalid (and marks
	   it). A field that still shows what `target` holds leaves the key as
	   it is – left out, null or written differently – so that loading and
	   saving changes nothing; `always` writes a key left out anyway. */
	// Forms whose user agreed to take a `move` field from the entry that has it.
	const moveConfirmed = new WeakSet();

	function readForm(form, section, target, existing) {
		let ok = true;
		section.fields.forEach((f) => {
			try {
				const raw = FIELD.read(form, f);
				const needed = !f.required && f.requiredIf && f.requiredIf(form);
				let value = FIELD.parse(needed ? Object.assign({}, f, { required: true }) : f, raw);
				const before = getPath(target, f.key);
				if (String(raw) === String(FIELD.show(f, target)) && !(f.always && before === undefined)) value = before;
				if (section.list && value !== undefined) {
					const others = (getPath(RC.config.instance, section.list) || []).filter((item) => item !== existing);
					const key = typeof f.unique === 'function' ? f.unique : (v) => v;
					if (f.unique && others.some((item) => item[f.key] !== undefined && key(item[f.key]) === key(value)))
						throw t('duplicate');
					const holder = f.onlyOne && value === true ? others.find((item) => item[f.key] === true) : undefined;
					if (holder && !(f.move && moveConfirmed.has(form)))
						throw f.move ? t('moved_not_confirmed', { name: holder[section.key] }) : t('only_one');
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
		section.fields.forEach((f) => {
			attachPicker(form, f);
			attachHours(form, f);
			attachCategories(form, f);
			attachChoices(form, f);
			attachRhythm(form, f);
		});
		foldAdvanced(form, section, obj);
	}

	/* ---------- object sections: applied as typed ---------- */

	// The marked fields of each section of this page, by page and label. While
	// there is one, the bar does not save: the draft holds its value from before.
	const invalidSections = new Map();
	const invalid = () => Array.from(invalidSections.values()).flat();

	/* Notes the marked fields of `form`; true if they differ from before. */
	function noteInvalid(form, section) {
		const names = section.fields
			.filter((f) => {
				const input = form.querySelector('[name="' + CSS.escape(f.name) + '"]');
				return input && input.getAttribute('aria-invalid') === 'true';
			})
			.map((f) => t('page_' + RC.page) + ' › ' + label(f.name));
		const before = invalidSections.get(form) || [];
		invalidSections.set(form, names);
		return !same(before, names);
	}

	function bindObject(form, section) {
		// Read only: a section left out of the file is not added by looking.
		const current = () => {
			const obj = section.object ? getPath(RC.config.instance, section.object) : RC.config.instance;
			return typeof obj === 'object' && obj !== null ? obj : undefined;
		};
		fillForm(form, section, current() || {});
		section.fields.forEach((f) => {
			nameCheckbox(form, f);
			attachOptions(form, f);
			attachLimits(form, f);
		});
		const apply = () => {
			const before = current();
			const copy = RC.clone(before) || {};
			// A field that is invalid keeps its value; the others are applied.
			readForm(form, section, copy);
			const marked = noteInvalid(form, section);
			// A switch is not applied while what it needs is missing.
			section.fields
				.filter(
					(f) =>
						f.needs &&
						f.needs.some((name) => form.querySelector('[name="' + CSS.escape(name) + '"][aria-invalid="true"]')),
				)
				.forEach((f) => setPath(copy, f.key, getPath(before || {}, f.key)));
			if (same(copy, before) || (before === undefined && !Object.keys(copy).length)) {
				if (marked) RC.renderBar();
				return;
			}
			if (before === undefined) {
				setPath(RC.config.instance, section.object, copy);
			} else {
				// Only the form's own keys, into the object that is there: the
				// lists below it stay the arrays their tables work on.
				section.fields.forEach((f) => {
					const value = getPath(copy, f.key);
					if (!same(value, getPath(before, f.key))) setPath(before, f.key, value);
				});
			}
			RC.changed();
		};
		form.addEventListener('change', apply);
		form.addEventListener('mdp:form-submit', (e) => {
			e.stopPropagation();
			apply();
		});
	}

	/* ---------- list sections: a table plus the form as the editor ---------- */

	/* What a form's button did: the form changes the draft only, and the
	   file changes with the bar's button. Saying so here, next to the
	   form, keeps the two steps from looking like one. */
	function appliedText(changed, dirty) {
		if (dirty) return 'applied_draft';
		return changed ? null : 'applied_same';
	}

	function showApplied(outcome, changed) {
		const key = appliedText(changed, RC.config.dirty);
		if (!key) {
			outcome.replaceChildren();
			return;
		}
		RC.message(outcome, t(key), 'info');
		outcome.classList.add('rc-applied');
		if (key !== 'applied_draft') return;
		outcome.firstChild.append(
			' ',
			RC.button(t('go_to_save'), () => {
				const save = document.getElementById('rc-save');
				if (!save) return;
				save.scrollIntoView({ behavior: RC.scrollBehavior(), block: 'center' });
				save.focus({ preventScroll: true });
			}),
		);
	}

	/* The entries that name `item` of the list `list`. */
	const REFERENCES = {
		accounts: [
			['task_sources', 'account'],
			['calendars', 'account'],
		],
		task_sources: [['planning.contexts', 'task_lists']],
		calendars: [['planning.contexts', 'calendars']],
		'planning.rhythms': [
			['planning.contexts', 'rhythm'],
			['planning.categories', 'rhythm'],
		],
	};
	function usedBy(list, item, instance) {
		return (REFERENCES[list] || []).flatMap(([from, key]) =>
			(getPath(instance || RC.config.instance, from) || [])
				.filter((other) => [].concat(other[key] || []).includes(item.id))
				.map((other) => String(other.id || other.name)),
		);
	}

	function bindList(form, section, holder) {
		let editing = null; // the item being edited, or null for a new one
		const status = RC.el('p', { class: 'rc-editing', hidden: true });
		const cancel = RC.button(t('cancel'), () => reset());
		cancel.hidden = true;
		form.appendChild(cancel);
		form.before(status);
		// Why a click on the form's button changed nothing.
		const outcome = RC.el('div');
		form.after(outcome);
		const refreshPickers = () => {
			if (!form.isConnected) {
				document.removeEventListener('rc:collections', refreshPickers);
				return;
			}
			section.fields.forEach((f) => {
				attachPicker(form, f);
				attachChoices(form, f);
			});
		};
		document.addEventListener('rc:collections', refreshPickers);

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

		// A `move` field (the default context): checking it while another
		// entry has it says which one and asks whether to move it here; the
		// other entry loses it once this one is applied.
		const movable = section.fields.find((f) => f.onlyOne && f.move);
		const moveBox = movable ? form.querySelector('[name="' + CSS.escape(movable.name) + '"]') : null;
		const moveNote = RC.el('div', { class: 'rc-move-note' });
		if (moveBox) (moveBox.closest('fieldset') || moveBox.closest('label') || moveBox).after(moveNote);
		const moveHolder = () => items().find((item) => item !== editing && item[movable.key] === true);
		function updateMove() {
			if (!moveBox) return;
			const holder = FIELD.read(form, movable) === true ? moveHolder() : undefined;
			if (!holder) {
				moveConfirmed.delete(form);
				moveNote.replaceChildren();
				return;
			}
			const other = String(holder[section.key]);
			if (moveConfirmed.has(form)) {
				RC.message(moveNote, t('moved_on_apply', { name: other }), 'info');
				return;
			}
			RC.message(moveNote, t('move_active', { name: other }), 'warn');
			moveNote.firstChild.append(
				' ',
				RC.button(t('move_here'), () => {
					moveConfirmed.add(form);
					showError(form, movable, null);
					updateMove();
					moveBox.focus();
				}),
				RC.button(t('move_keep', { name: other }), () => {
					FIELD.write(form, movable, false);
					showError(form, movable, null);
					updateMove();
					moveBox.focus();
				}),
			);
		}
		// The first entry gets a `first` field by itself (the first context is the
		// default), also once the last one is removed.
		const markFirst = () => {
			if (!items().length && !editing) section.fields.filter((f) => f.first).forEach((f) => FIELD.write(form, f, true));
		};
		const fill = (obj) => {
			pendingRhythms.delete(form);
			fillForm(form, section, obj);
			moveConfirmed.delete(form);
			updateMove();
		};

		// Templates fill the form as a new entry; the user checks it and
		// applies it like one typed in.
		if (section.templates) {
			status.before(
				RC.el(
					'div',
					{ class: 'rc-actions rc-templates', role: 'group', 'aria-label': t('from_template') },
					[RC.el('span', { class: 'rc-muted', text: t('from_template') })].concat(
						section.templates.map((template) =>
							RC.button(template.name, () => {
								editing = null;
								fill(
									fromTemplate(
										template,
										items().map((item) => item[section.key]),
									),
								);
								status.textContent = t('from_template_filled', { name: template.name });
								status.hidden = false;
								cancel.hidden = false;
								outcome.replaceChildren();
								const first = form.querySelector('input, select, textarea');
								if (first) first.focus();
							}),
						),
					),
				),
			);
		}

		function reset() {
			editing = null;
			fill(section.defaults || {});
			markFirst();
			// With a single account there is nothing to choose.
			const accounts = ids('accounts');
			const account = section.fields.find((f) => f.name === 'account');
			if (account && accounts.length === 1) {
				FIELD.write(form, account, accounts[0]);
				section.fields.forEach((f) => attachPicker(form, f));
			}
			status.hidden = true;
			cancel.hidden = true;
			section.fields.forEach((f) => {
				nameCheckbox(form, f);
				attachOptions(form, f);
				attachLimits(form, f);
			});
		}

		function render() {
			const arr = items();
			if (!holder) return;
			if (!arr.length) {
				holder.replaceChildren(RC.el('p', { class: 'rc-muted', text: t('none_yet') }));
				return;
			}
			// With columns, a head names what each value means.
			const head = section.columns
				? RC.el('thead', {}, [
						RC.el(
							'tr',
							{},
							section.columns
								.map((c) => RC.el('th', { scope: 'col', text: t(c.head) }))
								.concat([RC.el('th', { scope: 'col' }, [RC.el('span', { class: 'rc-sr', text: t('actions') })])]),
						),
					])
				: null;
			holder.replaceChildren(
				RC.el('table', { class: 'rc-list' }, [
					head,
					RC.el(
						'tbody',
						{},
						arr.map((item) => {
							const extra = section.extra ? section.extra(item) : '';
							const name = String(item[section.key]);
							const cells = section.columns
								? section.columns.map((c, i) =>
										RC.el(i ? 'td' : 'th', { scope: i ? null : 'row', 'data-label': t(c.head) }, [c.value(item)]),
									)
								: [
										RC.el('td', {}, [
											section.label(item),
											extra ? RC.el('mark', { text: ' ' + extra }) : null,
											pathNote(section, item),
										]),
									];
							return RC.el(
								'tr',
								{},
								cells.concat([
									RC.el(
										'td',
										{ class: 'rc-row-actions' },
										[
											RC.button(t('edit'), () => {
												editing = item;
												fill(item);
												status.textContent = t('editing', { name: name });
												status.hidden = false;
												cancel.hidden = false;
												form.scrollIntoView({ behavior: RC.scrollBehavior(), block: 'start' });
												// Keyboard users continue in the form.
												const first = form.querySelector('input, select, textarea');
												if (first) first.focus({ preventScroll: true });
											}),
											RC.button(t('remove'), () => {
												const users = usedBy(section.list, item);
												if (
													!window.confirm(
														users.length
															? t('confirm_remove_used', { name: name, users: users.join(', ') })
															: t('confirm_remove', { name: name }),
													)
												)
													return;
												arr.splice(arr.indexOf(item), 1);
												if (editing === item) reset();
												else markFirst();
												RC.changed();
												render();
											}),
										]
											.concat(section.actions ? section.actions(item) : [])
											.map((button) => {
												// "Edit" alone does not say which entry, out of the table.
												button.setAttribute('aria-label', button.textContent + ': ' + name);
												return button;
											}),
									),
								]),
							);
						}),
					),
				]),
			);
		}

		form.addEventListener('mdp:form-submit', (e) => {
			e.stopPropagation();
			const item = Object.assign({}, section.defaults || {}, RC.clone(editing) || {});
			if (!readForm(form, section, item, editing)) {
				RC.message(outcome, t('not_applied'), 'error');
				const invalid = form.querySelector('[aria-invalid="true"]');
				// A weekday's field is hidden; its rows have the pickers.
				const first =
					invalid && invalid.type === 'hidden'
						? invalid.closest('tbody').querySelector('input:not([type=hidden]), button')
						: invalid;
				if (first) first.focus();
				return;
			}
			const arr = items(true);
			const at = editing ? arr.indexOf(editing) : -1;
			let changed = true;
			// readForm let it through, so the user agreed to move it here.
			let moved = false;
			// A rhythm made from a template comes along with its context.
			const rhythmAdded = addPendingRhythm(form, item);
			if (movable && item[movable.key] === true) {
				arr
					.filter((other) => other !== editing && other[movable.key] === true)
					.forEach((other) => {
						delete other[movable.key];
						moved = true;
					});
			}
			if (at >= 0) {
				if (same(arr[at], item)) changed = moved || rhythmAdded;
				else arr[at] = item;
			} else {
				arr.push(item);
			}
			if (changed) RC.changed();
			reset();
			render();
			showApplied(outcome, changed);
		});
		// Check a field as soon as it is left.
		form.addEventListener('change', (e) => {
			const f = section.fields.find((x) => x.name === e.target.name);
			if (!f) return;
			if (f.name === 'account') refreshPickers();
			if (f === movable) updateMove();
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

	// The forms are in the page before the configuration is. What is typed
	// there meanwhile would be overwritten when they are bound, so they wait.
	const waiting = new Set();
	document.addEventListener('mdp:rendered', (event) => {
		if (!event.detail || event.detail.region !== 'main' || !SPECS[RC.page]) return;
		document
			.getElementById('main')
			.querySelectorAll('form[data-mdp-form]')
			.forEach((form) =>
				form.querySelectorAll('input, select, textarea, button').forEach((el) => {
					if (el.disabled) return;
					el.disabled = true;
					waiting.add(el);
				}),
			);
	});

	RC.onPage(async (main) => {
		const spec = SPECS[RC.page];
		if (!spec) return;
		// Without the configuration there is nothing to show or to change.
		if (RC.loadError) {
			main.querySelectorAll('form[data-mdp-form]').forEach((form) =>
				form.querySelectorAll('input, select, textarea, button').forEach((el) => {
					el.disabled = true;
				}),
			);
			return;
		}
		if (!RC.config.instance) return;
		const forms = Array.from(main.querySelectorAll('form[data-mdp-form]'));
		// Nothing is edited over a file that cannot be read.
		if (RC.config.broken) {
			forms.forEach((form) =>
				form.querySelectorAll('input, select, textarea, button').forEach((el) => {
					el.disabled = true;
				}),
			);
			return;
		}
		waiting.forEach((el) => {
			el.disabled = false;
		});
		waiting.clear();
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
			// Below the page's hints, if help.js has put them up already.
			(main.querySelector('#rc-help') || main.querySelector('h1')).after(
				RC.el('p', { class: 'rc-msg rc-info', text: t('no_config') }),
			);
		}
		if (RC.page === 'accounts') {
			// After the forms are bound, so a slow worker holds nothing up.
			const { status, data } = await RC.api('GET', '/api/status');
			if (status === 200) RC.status = data;
		}
		if (spec.some((section) => section.fields.some((f) => f.categories))) {
			// Asked for after the forms are bound, so a slow or absent worker
			// holds nothing up; none if it has not read the server yet.
			RC.categories = undefined;
			const { status, data } = await RC.api('GET', '/api/categories');
			RC.categories = status === 200 && data && Array.isArray(data.categories) ? data.categories : [];
			spec.forEach((section, i) => {
				if (forms[i]) section.fields.forEach((f) => attachCategories(forms[i], f));
			});
		}
	});

	/* ---------- connection test ---------- */

	/* The worker tests a saved account by id only, with the URL, user name
	   and secret file as saved; any other account needs its password typed
	   once. Returns the request for a saved, unchanged account, else null. */
	function savedTest(account, saved) {
		const same = ((saved && saved.accounts) || []).find((a) => a.id === account.id);
		if (!same) return null;
		const secret = (a) => (a.password && a.password.secret_file) || '';
		const unchanged =
			same.url === account.url && same.username === account.username && secret(same) === secret(account);
		return unchanged ? { account: account.id } : null;
	}

	/* The request for an account that is not saved like this: the password
	   goes with this one request and is kept nowhere. */
	function newTest(account, password) {
		return { new_account: { url: account.url, username: account.username, password: password } };
	}

	// A script's own `behavior` wins over CSS, so the setting is asked here.
	RC.scrollBehavior = () => (window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth');

	RC.configui = {
		specs: SPECS,
		usedBy: usedBy,
		locate: locate,
		changes: changes,
		invalid: invalid,
		calendarChoices: calendarChoices,
		taskListChoices: taskListChoices,
		rhythmFor: rhythmFor,
		addPendingRhythm: addPendingRhythm,
		pendingRhythms: pendingRhythms,
		moveConfirmed: moveConfirmed,
		weekSummary: weekSummary,
		moveHours: moveHours,
		moveBudget: moveBudget,
		hoursPresets: HOURS_PRESETS,
		budgetPresets: BUDGET_PRESETS,
		field: FIELD,
		readForm: readForm,
		fillForm: fillForm,
		textToHours: textToHours,
		savedTest: savedTest,
		newTest: newTest,
		collections: collections,
		collectionPath: collectionPath,
		appliedText: appliedText,
		fromTemplate: fromTemplate,
		sortAZ: sortAZ,
		categoryChoices: categoryChoices,
	};
})();
