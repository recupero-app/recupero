/* Recupero task area: the open to-dos as the worker last read them, and
   recupero's controls (X-RECUPERO-*) of each, to view and change. The
   browser talks only to recupero-web (/api/tasks), which passes the request
   on to the worker; the worker reads and writes the to-do with the
   account's credentials, which never reach the browser. A to-do is written
   only when its Save button is pressed, never on its own. */
(function () {
	'use strict';

	const RC = window.RC;
	const t = RC.t;
	const el = RC.el;

	/* The worker's limit for a duration of a control, in minutes. */
	const MAX_MINUTES = 24 * 60;
	/* The worker's limit for an estimate: a week. */
	const MAX_ESTIMATE_MINUTES = 7 * 24 * 60;

	/* ---------- durations ---------- */

	/* Whole minutes as people read them: "1 h 30 min". */
	function formatMinutes(minutes) {
		const h = Math.floor(minutes / 60);
		const m = minutes % 60;
		if (!h) return t('minutes', { m: m });
		return m ? t('hours_minutes', { h: h, m: m }) : t('hours', { h: h });
	}

	/* Whole minutes as an iCalendar DURATION, as the worker stores them in
	   the to-do: "PT1H30M". */
	function icalDuration(minutes) {
		const h = Math.floor(minutes / 60);
		const m = minutes % 60;
		return 'PT' + (h ? h + 'H' : '') + (m || !h ? m + 'M' : '');
	}

	const ISO = /^P(?:(\d+)W)?(?:(\d+)D)?(?:T(?:(\d+)H)?(?:(\d+)M)?(?:(\d+)S)?)?$/i;
	const HUMAN = /^(?:(\d+)\s*h(?:ours?|rs?)?)?\s*(?:(\d+)\s*m(?:in(?:utes?)?)?)?$/i;

	/* A duration as typed: an iCalendar DURATION (PT1H30M), "1 h 30 min",
	   "90 min", "1:30" or a number of minutes. Whole minutes; null for an
	   empty field, NaN for anything else. */
	function parseDuration(text) {
		const s = String(text || '').trim();
		if (!s) return null;
		if (/^\d+$/.test(s)) return Number(s);
		let match = /^(\d+):([0-5]\d)$/.exec(s);
		if (match) return Number(match[1]) * 60 + Number(match[2]);
		match = ISO.exec(s);
		if (match && s.length > 1 && !/T$/i.test(s)) {
			const [, w, d, h, m, sec] = match.map((v) => Number(v || 0));
			const seconds = (((w * 7 + d) * 24 + h) * 60 + m) * 60 + sec;
			return seconds % 60 ? NaN : seconds / 60;
		}
		match = HUMAN.exec(s);
		if (match && (match[1] || match[2])) return Number(match[1] || 0) * 60 + Number(match[2] || 0);
		return NaN;
	}

	/* ---------- controls and the form ---------- */

	/* The controls in the order of the form, each with how its field reads. */
	const DURATIONS = ['estimate_minutes', 'min_part_minutes', 'max_part_minutes', 'travel_minutes'];
	const KEYS = [
		'exclude',
		'estimate_minutes',
		'context',
		'split',
		'min_part_minutes',
		'max_part_minutes',
		'rhythm',
		'travel_minutes',
		'day',
		'window',
	];

	/* Lowest and highest minutes of a duration control and the message for
	   a value outside; the others are parts: 1 minute to MAX_MINUTES. */
	const LIMITS = {
		estimate_minutes: [1, MAX_ESTIMATE_MINUTES, 'tasks_bad_estimate'],
		travel_minutes: [0, MAX_MINUTES, 'tasks_bad_travel'],
	};

	const boolField = (value) => (value === true ? 'true' : value === false ? 'false' : '');

	/* Splitting is a yes or no, or "always". */
	const splitField = (value) => (value === 'always' ? 'always' : boolField(value));

	/* The fields of the form (all strings) for a to-do's controls as set. */
	function fieldsOf(controls) {
		const c = controls || {};
		const fields = {
			exclude: boolField(c.exclude),
			context: c.context || '',
			split: splitField(c.split),
			rhythm: c.rhythm || '',
			day: c.day || '',
			window_start: c.window ? c.window.start : '',
			window_end: c.window ? c.window.end : '',
		};
		DURATIONS.forEach((key) => {
			fields[key] = c[key] === undefined || c[key] === null ? '' : formatMinutes(c[key]);
		});
		return fields;
	}

	function validDay(text) {
		const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(text);
		if (!match) return false;
		const date = new Date(Date.UTC(Number(match[1]), Number(match[2]) - 1, Number(match[3])));
		return date.toISOString().slice(0, 10) === text;
	}

	const TIME = /^([01]\d|2[0-3]):[0-5]\d$/;

	/* Reads the fields back into controls, checked as the worker checks
	   them. Returns { controls, errors }, errors by field name (i18n keys). */
	function readFields(fields) {
		const controls = {};
		const errors = {};
		if (fields.exclude) controls.exclude = fields.exclude === 'true';
		if (fields.context) controls.context = fields.context;
		if (fields.split) controls.split = fields.split === 'always' ? 'always' : fields.split === 'true';
		if (fields.rhythm) controls.rhythm = fields.rhythm;
		DURATIONS.forEach((key) => {
			const minutes = parseDuration(fields[key]);
			if (minutes === null) return;
			const [min, max, refused] = LIMITS[key] || [1, MAX_MINUTES, 'tasks_bad_part'];
			if (!Number.isInteger(minutes)) errors[key] = 'tasks_bad_duration';
			else if (minutes < min || minutes > max) errors[key] = refused;
			else controls[key] = minutes;
		});
		if (
			controls.min_part_minutes !== undefined &&
			controls.max_part_minutes !== undefined &&
			controls.min_part_minutes > controls.max_part_minutes
		) {
			errors.min_part_minutes = 'tasks_min_above_max';
		}
		const day = String(fields.day || '').trim();
		if (day) {
			if (validDay(day)) controls.day = day;
			else errors.day = 'tasks_bad_day';
		}
		const start = String(fields.window_start || '').trim();
		const end = String(fields.window_end || '').trim();
		if (start || end) {
			if (!TIME.test(start) || !TIME.test(end) || end <= start) errors.window_start = 'tasks_bad_window';
			else controls.window = { start: start, end: end };
		}
		return { controls: controls, errors: errors };
	}

	/* The body of PUT /api/tasks/<uid>/controls: a changed control with its
	   new value, a removed one as null, an unchanged one left out. */
	function changes(before, after) {
		const out = {};
		KEYS.forEach((key) => {
			const a = before ? before[key] : undefined;
			const b = after ? after[key] : undefined;
			if (JSON.stringify(a) === JSON.stringify(b)) return;
			out[key] = b === undefined ? null : b;
		});
		return out;
	}

	/* What is set, one short tag per control, for the line under a to-do's
	   title. */
	function summary(controls) {
		const c = controls || {};
		const out = [];
		if (c.exclude === true) out.push(t('tasks_sum_excluded'));
		if (c.exclude === false) out.push(t('tasks_sum_included'));
		if (c.estimate_minutes !== undefined)
			out.push(t('tasks_sum_estimate', { time: formatMinutes(c.estimate_minutes) }));
		if (c.context) out.push(t('tasks_sum_context', { id: c.context }));
		if (c.split === true) out.push(t('tasks_sum_split'));
		if (c.split === false) out.push(t('tasks_sum_no_split'));
		if (c.split === 'always') out.push(t('tasks_sum_always_split'));
		if (c.min_part_minutes !== undefined) out.push(t('tasks_sum_min', { time: formatMinutes(c.min_part_minutes) }));
		if (c.max_part_minutes !== undefined) out.push(t('tasks_sum_max', { time: formatMinutes(c.max_part_minutes) }));
		if (c.rhythm === 'NONE') out.push(t('tasks_sum_no_rhythm'));
		else if (c.rhythm) out.push(t('tasks_sum_rhythm', { id: c.rhythm }));
		if (c.travel_minutes !== undefined) out.push(t('tasks_sum_travel', { time: formatMinutes(c.travel_minutes) }));
		if (c.day) out.push(t('tasks_sum_day', { day: dateText(c.day) }));
		if (c.window) out.push(t('tasks_sum_window', { start: c.window.start, end: c.window.end }));
		return out;
	}

	/* The estimate the worker plans with and where it comes from, for the
	   line under the field: "1 h (default)". */
	const ESTIMATE_SOURCES = {
		recupero: 'tasks_estimate_from_recupero',
		'estimated-duration': 'tasks_estimate_from_estimated_duration',
		duration: 'tasks_estimate_from_duration',
		category: 'tasks_estimate_from_category',
		default: 'tasks_estimate_from_default',
	};

	function estimateNow(effective) {
		const eff = effective || {};
		if (!Number.isInteger(eff.estimate_minutes)) return t('tasks_none');
		const from = Object.prototype.hasOwnProperty.call(ESTIMATE_SOURCES, eff.estimate_source)
			? ESTIMATE_SOURCES[eff.estimate_source]
			: null;
		return formatMinutes(eff.estimate_minutes) + (from ? ' (' + t(from) + ')' : '');
	}

	/* The order of to-dos without a coming block: due first, the soonest
	   first; then by title. A date-only due counts as its day's start. */
	function compareTasks(a, b) {
		if (a.due && !b.due) return -1;
		if (!a.due && b.due) return 1;
		if (a.due !== b.due) return a.due < b.due ? -1 : 1;
		return String(a.title).localeCompare(String(b.title));
	}

	/* The start (ms) of a to-do's running or next block at `now`; Infinity
	   when none is coming. */
	function nextStart(task, now) {
		return Math.min(
			...(task.blocks || [])
				.filter((block) => blockState(block, now) !== 'past')
				.map((block) => Date.parse(block.start)),
		);
	}

	/* Orders a tree by the next planned block, each level by itself: a node
	   stands at the earliest block of its to-do and its subtasks, those
	   without one follow. */
	function order(nodes, now) {
		nodes.forEach((node) => {
			order(node.children, now);
			node.next = Math.min(nextStart(node.task, now), ...node.children.map((child) => child.next));
		});
		return nodes.sort((a, b) => (a.next !== b.next ? (a.next < b.next ? -1 : 1) : compareTasks(a.task, b.task)));
	}

	/* The text the filter looks at (title, task list, categories), folded
	   once per load, and the filter folded the same way. */
	function searchText(task) {
		return [task.title, task.source]
			.concat(task.categories || [])
			.map((s) => String(s || '').toLowerCase())
			.join('\n');
	}

	const needle = (filter) =>
		String(filter || '')
			.trim()
			.toLowerCase();

	/* Whether a to-do matches the filter text. */
	function matches(task, filter) {
		return searchText(task).includes(needle(filter));
	}

	/* The to-dos as a tree: each subtask under its parent (RELATED-TO), in
	   the order given. A subtask whose parent is not in the list, or whose
	   parents lead back to itself, stands on its own. Nodes are
	   { task, text, children }. */
	function tree(tasks) {
		const byUid = new Map(tasks.map((task) => [task.uid, task]));
		const loops = (task) => {
			const seen = new Set();
			for (let uid = task.parent; uid && byUid.has(uid) && !seen.has(uid); uid = byUid.get(uid).parent) {
				if (uid === task.uid) return true;
				seen.add(uid);
			}
			return false;
		};
		const children = new Map();
		const roots = [];
		tasks.forEach((task) => {
			if (task.parent && byUid.has(task.parent) && !loops(task)) {
				if (!children.has(task.parent)) children.set(task.parent, []);
				children.get(task.parent).push(task);
			} else {
				roots.push(task);
			}
		});
		const node = (task) => ({ task: task, text: searchText(task), children: (children.get(task.uid) || []).map(node) });
		return roots.map(node);
	}

	/* Applies the filter to a tree: `match` on a node whose to-do matches,
	   `shown` on one that matches or has a shown subtask, so a matching
	   subtask is shown with its parent. Returns the number of matches. */
	function mark(nodes, wanted) {
		return nodes.reduce((count, node) => {
			const below = mark(node.children, wanted);
			node.match = node.text.includes(wanted);
			node.shown = node.match || node.children.some((child) => child.shown);
			return count + below + (node.match ? 1 : 0);
		}, 0);
	}

	/* The ids offered for contexts and rhythms, from the saved configuration. */
	function choices(instance) {
		const planning = (instance && instance.planning) || {};
		const ids = (list) => (Array.isArray(list) ? list.map((x) => x && x.id).filter(Boolean) : []);
		return { contexts: ids(planning.contexts), rhythms: ids(planning.rhythms) };
	}

	/* What a refused save means, as a message key, from the status. */
	function refusal(status) {
		switch (status) {
			case 0:
				return 'tasks_offline';
			case 400:
			case 422:
				return 'tasks_invalid';
			case 404:
				return 'tasks_gone';
			case 409:
			case 412:
			case 428:
				return 'tasks_conflict';
			case 429:
				return 'tasks_too_many';
			default:
				return 'tasks_failed';
		}
	}

	/* ---------- blocks ---------- */

	/* Where a block stands at `now` (ms): "past", "running" or "upcoming". */
	function blockState(block, now) {
		if (Date.parse(block.end) <= now) return 'past';
		return Date.parse(block.start) < now ? 'running' : 'upcoming';
	}

	const BLOCK_STATES = { past: 'tasks_block_past', running: 'tasks_block_running', upcoming: 'tasks_block_upcoming' };

	/* The blocks of a to-do that have begun at `now`: what a reset deletes. */
	function begunBlocks(task, now) {
		return (task.blocks || []).filter((block) => Date.parse(block.start) < now);
	}

	/* ---------- the view ---------- */

	/* `roots` is the tree of the list as built, `nodes` the same nodes by
	   UID; both null until there is a list. Each node also holds its to-do's
	   element (`item`) and what the filter hides (`box`: the element, or the
	   group with its subtasks). */
	const state = {
		tasks: [],
		roots: null,
		nodes: null,
		filter: '',
		root: null,
		choices: { contexts: [], rhythms: [] },
		drafts: new Map(),
	};

	/* Asks before the page is left, registered only while edits are unsaved:
	   a beforeunload listener can keep a page out of the back/forward cache. */
	const warn = (event) => event.preventDefault();
	function guard() {
		window[state.drafts.size ? 'addEventListener' : 'removeEventListener']('beforeunload', warn);
	}

	const dateText = (value) => {
		if (!value) return '';
		return /^\d{4}-\d{2}-\d{2}$/.test(value) ? RC.dates.date(value) : RC.time(value);
	};

	function select(id, name, value, options) {
		const node = el(
			'select',
			{ id: id, name: name },
			options.map(([v, text]) => el('option', { value: v, text: text })),
		);
		node.value = value;
		return node;
	}

	function field(id, labelText, control, hint) {
		const hintId = id + '-hint';
		if (hint) control.setAttribute('aria-describedby', hintId);
		return el('div', { class: 'rc-task-field' }, [
			el('label', { for: id, text: labelText }),
			control,
			hint ? el('small', { id: hintId, class: 'rc-muted', text: hint }) : null,
			el('small', {
				id: id + '-error',
				class: 'rc-field-error',
				'data-error-for': control.getAttribute('name') || '',
				hidden: true,
			}),
		]);
	}

	function withCurrent(ids, current) {
		return current && !ids.includes(current) && current !== 'NONE' ? ids.concat([current]) : ids;
	}

	function form(task, n) {
		const fields = state.drafts.get(task.uid) || fieldsOf(task.controls);
		const eff = task.effective || {};
		const id = (name) => 'rc-t' + n + '-' + name;
		const yesNo = (value) => t(value ? 'yes' : 'tasks_no');
		const durationInput = (name) =>
			el('input', {
				id: id(name),
				name: name,
				type: 'text',
				value: fields[name],
				inputmode: 'text',
				autocomplete: 'off',
				spellcheck: 'false',
			});
		/* The format stays readable while something is typed. */
		const durationField = (name, label, hint) =>
			field(id(name), label, durationInput(name), t('tasks_duration_placeholder') + ' · ' + hint);
		const effMinutes = (value) =>
			value === undefined || value === null ? t('tasks_none') : formatMinutes(value) + ' (' + icalDuration(value) + ')';
		const contexts = withCurrent(state.choices.contexts, fields.context);
		const rhythms = withCurrent(state.choices.rhythms, fields.rhythm);
		const travel =
			eff.travel_before_minutes || eff.travel_after_minutes
				? t('tasks_travel_now', {
						before: formatMinutes(eff.travel_before_minutes || 0),
						after: formatMinutes(eff.travel_after_minutes || 0),
					})
				: t('tasks_none');

		const box = el('fieldset', { class: 'rc-task-fields', disabled: !task.etag }, [
			el('legend', { text: t('tasks_controls') }),
			field(
				id('exclude'),
				t('tasks_exclude'),
				select(id('exclude'), 'exclude', fields.exclude, [
					['', t('tasks_not_set_now', { now: t(eff.excluded ? 'tasks_excluded' : 'tasks_planned') })],
					['true', t('tasks_exclude_true')],
					['false', t('tasks_exclude_false')],
				]),
			),
			durationField('estimate_minutes', t('tasks_estimate_control'), t('tasks_not_set_is', { now: estimateNow(eff) })),
			field(
				id('context'),
				t('tasks_context'),
				select(
					id('context'),
					'context',
					fields.context,
					[['', t('tasks_not_set_now', { now: eff.context || t('tasks_none') })]].concat(
						contexts.map((c) => [c, state.choices.contexts.includes(c) ? c : t('tasks_unknown_id', { id: c })]),
					),
				),
			),
			field(
				id('split'),
				t('tasks_split'),
				select(id('split'), 'split', fields.split, [
					[
						'',
						t('tasks_not_set_now', { now: eff.split === 'always' ? t('tasks_split_always_now') : yesNo(eff.split) }),
					],
					['true', t('tasks_split_true')],
					['always', t('tasks_split_always')],
					['false', t('tasks_split_false')],
				]),
				t('tasks_split_hint'),
			),
			durationField(
				'min_part_minutes',
				t('tasks_min_part'),
				t('tasks_not_set_is', { now: effMinutes(eff.min_part_minutes) }),
			),
			durationField('max_part_minutes', t('tasks_max_part'), t('tasks_max_part_hint')),
			field(
				id('rhythm'),
				t('tasks_rhythm'),
				select(
					id('rhythm'),
					'rhythm',
					fields.rhythm,
					[
						['', t('tasks_not_set_now', { now: eff.rhythm || t('tasks_none') })],
						['NONE', t('tasks_rhythm_none')],
					].concat(rhythms.map((r) => [r, state.choices.rhythms.includes(r) ? r : t('tasks_unknown_id', { id: r })])),
				),
			),
			durationField('travel_minutes', t('tasks_travel'), t('tasks_not_set_is', { now: travel })),
			field(
				id('day'),
				t('tasks_day'),
				el('input', { id: id('day'), name: 'day', type: 'date', value: fields.day }),
				t('tasks_day_hint'),
			),
			el('div', { class: 'rc-task-field rc-task-window', role: 'group', 'aria-labelledby': id('window') }, [
				el('span', { class: 'rc-task-label', id: id('window'), text: t('tasks_window') }),
				el('div', { class: 'rc-task-times' }, [
					el('input', {
						name: 'window_start',
						type: 'time',
						value: fields.window_start,
						'aria-label': t('tasks_window_from'),
					}),
					el('span', { 'aria-hidden': 'true', text: '–' }),
					el('input', {
						name: 'window_end',
						type: 'time',
						value: fields.window_end,
						'aria-label': t('tasks_window_to'),
					}),
				]),
				el('small', { class: 'rc-muted', text: t('tasks_window_hint') }),
				el('small', {
					id: id('window') + '-error',
					class: 'rc-field-error',
					'data-error-for': 'window_start',
					hidden: true,
				}),
			]),
		]);
		return box;
	}

	function readForm(node) {
		const fields = {};
		node.querySelectorAll('input[name], select[name]').forEach((input) => {
			fields[input.name] = input.value;
		});
		return fields;
	}

	function showErrors(node, errors) {
		node.querySelectorAll('[data-error-for]').forEach((small) => {
			const key = errors[small.getAttribute('data-error-for')];
			small.textContent = key
				? t(key, { max: formatMinutes(key === 'tasks_bad_estimate' ? MAX_ESTIMATE_MINUTES : MAX_MINUTES) })
				: '';
			small.hidden = !key;
		});
		node.querySelectorAll('input[name], select[name]').forEach((input) => {
			const name = input.name === 'window_end' ? 'window_start' : input.name;
			/* The field's hint stays its description; an error is added to it. */
			const error = node.querySelector('[data-error-for="' + name + '"]').id;
			const described = (input.getAttribute('aria-describedby') || '').split(' ').filter((x) => x && x !== error);
			if (errors[name]) described.push(error);
			if (described.length) input.setAttribute('aria-describedby', described.join(' '));
			else input.removeAttribute('aria-describedby');
			if (errors[name]) input.setAttribute('aria-invalid', 'true');
			else input.removeAttribute('aria-invalid');
		});
	}

	/* What tells a control of a to-do apart from the others, to find it
	   again once the to-do is rendered anew. */
	const controlKey = (control) =>
		control.tagName +
		' ' +
		(control.getAttribute('name') ||
			control.getAttribute('aria-label') ||
			(control.tagName === 'SUMMARY' ? '' : control.textContent));

	/* The key of the control in `item` that has the focus, or null. */
	function focusKey(item) {
		const control = document.activeElement;
		return control && item.contains(control) ? controlKey(control) : null;
	}

	/* Focuses that control again, or the to-do's heading if it is gone. */
	function restoreFocus(item, key) {
		const controls = [...item.querySelectorAll('summary, button, input, select')];
		(controls.find((control) => controlKey(control) === key) || controls[0]).focus();
	}

	async function save(node, out, button) {
		const task = node.task;
		const read = readFields(readForm(node.item));
		showErrors(node.item, read.errors);
		if (Object.keys(read.errors).length) {
			RC.message(out, t('tasks_fix_fields'), 'error');
			node.item.querySelector('[aria-invalid="true"]').focus();
			return;
		}
		const body = changes(task.controls, read.controls);
		if (!Object.keys(body).length) {
			RC.message(out, t('applied_same'), 'info');
			state.drafts.delete(task.uid);
			guard();
			return;
		}
		/* Disabling the button takes the focus from it, so note it first. */
		const focused = focusKey(node.item);
		button.disabled = true;
		RC.message(out, t('saving'));
		const { status, data } = await RC.api('PUT', '/api/tasks/' + encodeURIComponent(task.uid) + '/controls', body, {
			'If-Match': task.etag,
		});
		button.disabled = false;
		if (status === 200 && data && data.uid === task.uid) {
			state.drafts.delete(task.uid);
			guard();
			RC.message(replace(node, data, true, focused).querySelector('.rc-task-out'), t('tasks_saved'), 'ok');
			return;
		}
		if (focused) restoreFocus(node.item, focused);
		const key = refusal(status);
		const detail = data && data.error ? data.error + (data.path ? ' (' + data.path + ')' : '') : String(status);
		out.replaceChildren(
			el('p', { class: 'rc-msg rc-error', role: 'alert' }, [
				t(key, { message: detail }),
				key === 'tasks_conflict' || key === 'tasks_gone' ? RC.button(t('tasks_reload'), () => load()) : null,
			]),
		);
	}

	/* Adds what a button acts on to its name, as every to-do and block has
	   buttons with the same text. */
	function named(button, object) {
		button.setAttribute('aria-label', button.textContent + ': ' + object);
		return button;
	}

	function renderTask(node, open) {
		const { task, n } = node;
		const set = summary(task.controls);
		const parent = state.nodes.get(task.parent);
		const facts = [
			task.due ? [t('tasks_due'), RC.dates.el(task.due, dateText(task.due))] : null,
			task.start ? [t('tasks_start'), RC.dates.el(task.start, dateText(task.start))] : null,
			task.priority ? [t('tasks_priority'), String(task.priority)] : null,
			task.estimate_minutes ? [t('tasks_estimate_app'), formatMinutes(task.estimate_minutes)] : null,
			task.categories && task.categories.length ? [t('tasks_categories'), task.categories.join(', ')] : null,
			task.parent ? [t('tasks_parent'), parent ? parent.task.title : task.parent] : null,
			[t('tasks_source'), task.source],
		].filter(Boolean);
		/* The space keeps the empty region rendered (`:empty` hides it), so it
		   is there before its first message. */
		const out = el('div', { class: 'rc-task-out' });
		const saveButton = named(
			el('button', { type: 'button', text: t('tasks_save'), disabled: !task.etag }),
			task.title || task.uid,
		);
		const item = el('details', { class: 'rc-task', 'data-uid': task.uid, open: open || state.drafts.has(task.uid) }, [
			el('summary', {}, [
				el('span', { class: 'rc-task-title', text: task.title || task.uid }),
				el(
					'span',
					{ class: 'rc-task-meta' },
					[task.due ? RC.dates.el(task.due, t('tasks_due_short', { date: dateText(task.due) })) : null].concat(
						set.map((text) => el('span', { class: 'rc-task-badge rc-task-set', text: text })),
					),
				),
			]),
			el(
				'dl',
				{ class: 'rc-dl rc-task-facts' },
				facts.flatMap(([k, v]) => [el('dt', { text: k }), el('dd', {}, [v])]),
			),
			(task.warnings || []).length
				? el(
						'ul',
						{ class: 'rc-msg rc-warn rc-task-warnings' },
						task.warnings.map((w) => el('li', { text: w })),
					)
				: null,
			task.etag ? null : el('p', { class: 'rc-msg rc-warn', text: t('tasks_no_etag') }),
			blocksSection(node, out),
			form(task, n),
			el('div', { class: 'rc-actions' }, [
				saveButton,
				named(
					RC.button(t('tasks_reset'), () => {
						state.drafts.delete(task.uid);
						guard();
						replace(node, node.task, true);
					}),
					task.title || task.uid,
				),
			]),
			out,
		]);
		saveButton.addEventListener('click', () => save(node, out, saveButton));
		const edited = () => {
			const first = !state.drafts.has(task.uid);
			state.drafts.set(task.uid, readForm(item));
			guard();
			if (first) RC.message(out, t('tasks_unsaved'), 'warn');
		};
		item.addEventListener('input', edited);
		item.addEventListener('change', edited);
		return item;
	}

	/* Puts `task` anew in the place of the node's element, hidden and marked
	   as it was. Returns the new element. */
	function replace(node, task, open, focused = focusKey(node.item)) {
		const at = state.tasks.indexOf(node.task);
		if (at >= 0) state.tasks[at] = task;
		node.task = task;
		node.text = searchText(task);
		const old = node.item;
		const fresh = renderTask(node, open);
		fresh.classList.toggle('rc-task-context', old.classList.contains('rc-task-context'));
		fresh.hidden = old.hidden;
		if (node.box === old) node.box = fresh;
		node.item = fresh;
		old.replaceWith(fresh);
		if (focused) restoreFocus(fresh, focused);
		return fresh;
	}

	/* The same after blocks were deleted, with `text` below the to-do. */
	function refresh(node, task, text) {
		RC.message(replace(node, task, true).querySelector('.rc-task-out'), text, 'ok');
	}

	function refused(out, status, data) {
		const key =
			status === 409
				? 'tasks_block_conflict'
				: status === 404
					? 'tasks_block_gone'
					: status === 429
						? 'tasks_block_too_many'
						: status === 0
							? 'tasks_offline'
							: 'tasks_block_failed';
		out.replaceChildren(
			el('p', { class: 'rc-msg rc-error', role: 'alert' }, [
				t(key, { message: (data && data.error) || String(status) }),
				status === 409 || status === 404 ? RC.button(t('tasks_reload'), () => load()) : null,
			]),
		);
	}

	/* Reschedules one block: the worker deletes it from the calendar, so
	   its time is planned anew. Asks first. */
	async function reschedule(node, block, out) {
		const task = node.task;
		if (!window.confirm(t('tasks_reschedule_confirm', { time: RC.time(block.start) }))) return;
		RC.message(out, t('tasks_deleting'));
		const { status, data } = await RC.api('DELETE', '/api/blocks/' + encodeURIComponent(block.uid));
		if (status !== 204) return refused(out, status, data);
		const rest = Object.assign({}, task, { blocks: (task.blocks || []).filter((b) => b.uid !== block.uid) });
		refresh(node, rest, t('tasks_rescheduled'));
	}

	/* Resets a to-do: the worker deletes its blocks that have begun, so
	   none of it counts as done and it is planned anew in full. Asks first. */
	async function resetProgress(node, out) {
		const task = node.task;
		const begun = begunBlocks(task, Date.now());
		if (!window.confirm(t('tasks_reset_progress_confirm', { count: begun.length }))) return;
		RC.message(out, t('tasks_deleting'));
		const { status, data } = await RC.api('POST', '/api/tasks/' + encodeURIComponent(task.uid) + '/reset');
		if (status !== 200 || !data) return refused(out, status, data);
		const gone = new Set(begun.map((b) => b.uid));
		const rest = Object.assign({}, task, { blocks: (task.blocks || []).filter((b) => !gone.has(b.uid)) });
		refresh(node, rest, t('tasks_progress_reset', { count: data.deleted }));
	}

	/* The to-do's blocks, each with Reschedule, and Reset progress for
	   those that have begun. */
	function blocksSection(node, out) {
		const { task, n } = node;
		const blocks = task.blocks || [];
		if (!blocks.length) return null;
		const now = Date.now();
		const id = 'rc-t' + n + '-blocks';
		const rows = blocks.map((block) => {
			const where = blockState(block, now);
			return el('li', { class: 'rc-task-block', 'data-block': block.uid }, [
				el('time', {
					class: 'rc-task-block-time',
					datetime: block.start,
					text: RC.dates.range(block.start, block.end),
				}),
				el('span', { class: 'rc-task-badge', text: t(BLOCK_STATES[where]) }),
				block.travel ? el('span', { class: 'rc-task-badge', text: t('tasks_block_travel') }) : null,
				block.fixed ? el('span', { class: 'rc-task-badge', text: t('tasks_block_fixed') }) : null,
				named(
					RC.button(t('tasks_reschedule'), () => reschedule(node, block, out)),
					RC.time(block.start),
				),
			]);
		});
		const begun = begunBlocks(task, now);
		return el('section', { class: 'rc-task-blocks', 'aria-labelledby': id }, [
			el('span', { class: 'rc-task-label', id: id, text: t('tasks_blocks') }),
			el('ul', {}, rows),
			begun.length
				? el('div', { class: 'rc-actions' }, [
						named(
							RC.button(t('tasks_reset_progress'), () => resetProgress(node, out)),
							task.title || task.uid,
						),
						el('small', { class: 'rc-muted', text: t('tasks_reset_progress_hint') }),
					])
				: null,
		]);
	}

	/* A to-do, and below it its subtasks. */
	function renderNode(node) {
		node.item = renderTask(node, false);
		node.box = node.children.length
			? el('div', { class: 'rc-task-group' }, [
					node.item,
					el(
						'div',
						{
							class: 'rc-task-children',
							role: 'group',
							'aria-label': t('tasks_subtasks_of', { title: node.task.title || node.task.uid }),
						},
						node.children.map(renderNode),
					),
				])
			: node.item;
		return node.box;
	}

	/* While the setup is incomplete there is nothing to plan yet: the next
	   step, else null. */
	const setupHint = () => (RC.config.file ? RC.setupHint() : null);

	/* Hides what the filter leaves out; the elements stay, so an open to-do
	   stays open and keeps what is typed in it. A to-do shown only for a
	   matching subtask is marked, so the filter's hits stand out. */
	function applyFilter() {
		if (!state.roots) return;
		const shown = mark(state.roots, needle(state.filter));
		const apply = (node) => {
			node.item.classList.toggle('rc-task-context', !node.match);
			node.box.hidden = !node.shown;
			/* A group's `display: grid` outranks the hidden attribute. */
			if (node.box !== node.item) node.box.style.display = node.shown ? '' : 'none';
			node.children.forEach(apply);
		};
		state.roots.forEach(apply);
		state.root.querySelector('.rc-task-count').textContent = t('tasks_count', {
			shown: shown,
			all: state.tasks.length,
		});
		const list = state.root.querySelector('.rc-task-list');
		const none = list.querySelector(':scope > p');
		if (shown) {
			if (none) none.remove();
		} else if (!none) {
			const hint = state.tasks.length ? null : setupHint();
			list.appendChild(
				hint || el('p', { class: 'rc-muted', text: t(state.tasks.length ? 'tasks_none_match' : 'tasks_empty') }),
			);
		}
	}

	/* Builds the list, once per load. */
	function buildList() {
		state.roots = order(tree(state.tasks), Date.now());
		state.nodes = new Map();
		let n = 0;
		const index = (node) => {
			node.n = n++;
			state.nodes.set(node.task.uid, node);
			node.children.forEach(index);
		};
		state.roots.forEach(index);
		state.root.querySelector('.rc-task-list').replaceChildren(...state.roots.map(renderNode));
		applyFilter();
	}

	/* Reads the list again; only on start and when asked to. Edits not yet
	   saved are dropped after a confirmation. Edits are kept per to-do while
	   the list is filtered. */
	async function load() {
		if (state.drafts.size && !window.confirm(t('tasks_drop_unsaved'))) {
			/* The page was shown anew: show the list with its edits again. */
			if (!state.roots) buildList();
			return;
		}
		state.drafts.clear();
		guard();
		const message = state.root.querySelector('.rc-task-message');
		RC.message(message, t('tasks_loading'));
		const { status, data } = await RC.api('GET', '/api/tasks');
		if (status !== 200 || !data || !Array.isArray(data.tasks)) {
			const text =
				status === 0
					? t('tasks_offline')
					: status === 503
						? t('tasks_not_read')
						: t('worker_unreachable', { message: (data && data.error) || status });
			const hint = status === 503 ? setupHint() : null;
			if (hint) message.replaceChildren(hint);
			else RC.message(message, text, status === 503 ? 'warn' : 'error');
			return;
		}
		message.replaceChildren();
		state.tasks = data.tasks;
		buildList();
	}

	async function view(root) {
		state.root = root;
		state.roots = null;
		state.filter = '';
		const file = RC.config.file || {};
		state.choices = choices(file.instance);
		const filter = el('input', {
			type: 'search',
			id: 'rc-task-filter',
			placeholder: t('tasks_filter_placeholder'),
			autocomplete: 'off',
		});
		filter.addEventListener('input', () => {
			state.filter = filter.value;
			applyFilter();
		});
		root.replaceChildren(
			el('div', { class: 'rc-task-tools' }, [
				el('div', { class: 'rc-task-search' }, [
					el('label', { for: 'rc-task-filter', text: t('tasks_filter') }),
					filter,
				]),
				RC.button(t('tasks_reload'), () => load()),
			]),
			el('div', { class: 'rc-task-message' }),
			el('p', { class: 'rc-muted rc-task-count', 'aria-live': 'polite' }),
			el('div', { class: 'rc-task-list' }),
		);
		if (RC.offline) {
			RC.message(root.querySelector('.rc-task-message'), t('tasks_offline'), 'error');
			return;
		}
		await load();
	}

	RC.tasks = {
		formatMinutes: formatMinutes,
		icalDuration: icalDuration,
		parseDuration: parseDuration,
		fieldsOf: fieldsOf,
		readFields: readFields,
		changes: changes,
		summary: summary,
		compareTasks: compareTasks,
		order: order,
		matches: matches,
		tree: tree,
		mark: mark,
		choices: choices,
		refusal: refusal,
		blockState: blockState,
		begunBlocks: begunBlocks,
		estimateNow: estimateNow,
		view: view,
	};

	RC.onPage((main) => {
		const root = main.querySelector('[data-rc-view="tasks"]');
		return root ? view(root) : null;
	});
})();
