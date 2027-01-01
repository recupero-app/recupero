/* Recupero UI, configuration pages: the field descriptors and the page specs,
   which map the forms of a page to keys of instance.json. */
(() => {
	'use strict';

	const RC = window.RC;
	const t = RC.t;
	const P = RC.forms;
	const { ID, FILE, DAYS, getPath, list, fold, hoursToText, textToHours, rhythmText, weekSummary } = P;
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
					} catch {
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
		} catch {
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

	/** @type {Record<string, any[]>} */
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
				extra: (item) => (P.missingSecrets().indexOf(item.password?.secret_file) >= 0 ? t('secret_missing') : ''),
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
					{ name: 'account', key: 'account', required: true, check: checkId, options: () => P.ids('accounts') },
					{ name: 'path', key: 'collection', check: checkPath, normalize: normalizeCollection, picker: 'tasks' },
				],
			},
			{
				list: 'calendars',
				key: 'id',
				label: (c) => c.id + ' – ' + c.role + ', ' + c.account + ' ' + c.collection,
				fields: [
					{ name: 'id', key: 'id', required: true, check: checkId, unique: true },
					{ name: 'account', key: 'account', required: true, check: checkId, options: () => P.ids('accounts') },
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
				fields: /** @type {any[]} */ ([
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
				])
					.concat(DAYS.map(([name, key]) => ({ name: name, key: 'hours.' + key, type: 'hours' })))
					.concat([
						{
							name: 'calendars',
							key: 'calendars',
							type: 'list',
							choices: () => P.calendarChoices(),
							choicesLabel: 'choices_calendars',
							choicesNone: 'choices_no_calendars',
							advanced: true,
						},
						{ name: 'event_categories', key: 'event_categories', type: 'list', categories: 'many', advanced: true },
						{
							name: 'task_lists',
							key: 'task_sources',
							type: 'list',
							choices: () => P.taskListChoices(),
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
					{ name: 'rebook_unfinished_to-dos', key: 'rebook_unfinished', type: 'bool', fallback: true },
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
					{ name: 'rhythm', key: 'rhythm', check: checkId, options: () => P.ids('planning.rhythms') },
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
				fields: [{ name: 'time_zone', key: 'timezone', required: true, options: () => P.timezones() }],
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

	Object.assign(P, { FIELD, collectionPath, RHYTHM_TEMPLATES, fromTemplate, SPECS });
})();
