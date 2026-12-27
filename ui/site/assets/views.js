/* Recupero UI: the views that are not forms – status, connection test,
   collections, preview, JSON, history and login. Each fills a
   <div data-rc-view="…"> of its page. */
(function () {
	'use strict';

	const RC = window.RC;
	const t = RC.t;
	const el = RC.el;
	const views = {};
	RC.views = views;

	const dl = (pairs) =>
		el(
			'dl',
			{ class: 'rc-dl' },
			pairs.filter(Boolean).flatMap(([k, v]) => [el('dt', { text: k }), el('dd', {}, [v])]),
		);

	/* ---------- status ---------- */

	/* The steps of the setup with the done ones marked, while one of the
	   required ones is missing. */
	function setupList() {
		const file = RC.config.file;
		if (!file || RC.config.broken || !window.RecuperoEntry.missingStep(file)) return [];
		return [
			el('h2', { text: t('setup_title') }),
			el(
				'ol',
				{ class: 'rc-steps' },
				window.RecuperoEntry.setupSteps(file).map((step) =>
					el('li', {}, [
						el('a', { href: '?page=' + step.page, text: t('setup_' + step.id) }),
						step.done ? ' – ' + t('setup_done') : step.required ? null : ' – ' + t('setup_optional'),
					]),
				),
			),
		];
	}

	views.status = async function (root) {
		RC.loading(root);
		const [result, plan] = await Promise.all([RC.api('GET', '/api/status'), RC.api('GET', '/api/plan')]);
		const { status, data } = result;
		if (status !== 200) {
			const message = t('worker_unreachable', { message: RC.reason(result) });
			root.replaceChildren(
				...setupList(),
				el('p', { class: 'rc-msg rc-error', role: 'alert', text: message }),
				RC.button(t('try_again'), () => views.status(root)),
			);
			return;
		}
		const out = setupList();
		const config = data.config;
		const file = RC.config.file || {};
		const view = plan.status === 200 ? plan.data : null;
		const writes = data.plan && data.plan.writes;

		// What needs attention first, then the week as the worker planned it.
		if (file.hash && config.active_hash !== file.hash)
			out.push(el('p', { class: 'rc-msg rc-warn', text: t('file_differs') }));
		if (config.missing_secrets && config.missing_secrets.length) {
			out.push(
				el('p', { class: 'rc-msg rc-error', text: t('missing_secrets', { names: config.missing_secrets.join(', ') }) }),
			);
		}
		if (config.last_error) {
			const e = config.last_error;
			out.push(
				el('p', { class: 'rc-msg rc-error', text: t('last_error') + ': ' + (e.path ? e.path + ': ' : '') + e.message }),
			);
		}
		if (writes && writes.dry_run) out.push(el('p', { class: 'rc-msg rc-warn', text: t('dry_run_on') }));
		((view && view.kept) || []).forEach((k) => out.push(el('p', { class: 'rc-msg rc-warn', text: keptText(k) })));
		if (view) out.push(el('h2', { text: t('planned_days') }), ...planView(view, file.instance || RC.config.instance));

		const titles = {};
		if (view)
			view.tasks.forEach((task) => {
				titles[task.task] = task.title;
			});
		if (data.plan) {
			const p = data.plan;
			const stat = (count, label, kind) =>
				el('div', { class: 'rc-stat' + (count ? (kind ? ' rc-stat-' + kind : '') : ' rc-stat-none') }, [
					el('b', { text: String(count) }),
					el('span', { text: label }),
				]);
			out.push(
				el('h2', { text: t('plan') }),
				el('div', { class: 'rc-stats' }, [
					stat(p.scheduled_task_count, t('scheduled')),
					stat(p.conflict_count, t('conflicts'), 'warn'),
					stat(p.deferred_task_count, t('deferred'), 'warn'),
					stat(p.overdue_task_count, t('overdue'), 'error'),
				]),
				dl([[t('planned_at'), RC.timeEl(p.planned_at)]]),
			);
			if (p.conflicts.length) {
				out.push(
					el(
						'ul',
						{},
						p.conflicts.map((c) => el('li', { text: (titles[c.uid] || c.uid) + ' – ' + t('reason_' + c.reason) })),
					),
				);
			}
			const deferred = view ? deferredTasks(view) : [];
			if (deferred.length) {
				out.push(
					el('h3', { text: t('deferred_tasks') }),
					el(
						'ul',
						{ class: 'rc-deferred' },
						deferred.map((d) => el('li', { text: d.title + ' – ' + t(d.reason, { minutes: d.minutes }) })),
					),
				);
			}
			if (writes) {
				out.push(el('h3', { text: t('writes') + ': ' + writes.calendar }));
				out.push(
					el('p', {
						text: t('writes_counts', {
							created: writes.created,
							updated: writes.updated,
							deleted: writes.deleted,
							blocks: t('count_blocks', { count: writes.block_count }),
							fixed: writes.fixed_count,
						}),
					}),
				);
				if (writes.error) out.push(el('p', { class: 'rc-msg rc-error', text: writes.error }));
			}
			out.push(el('h3', { text: t('calendars') }));
			p.calendars.forEach((c) =>
				out.push(
					el('p', {
						class: c.error ? 'rc-msg rc-error' : 'rc-muted',
						text: c.id + ': ' + (c.error || c.event_count + ' ' + t('events')),
					}),
				),
			);
		}
		if (view && view.blocks.length) {
			const now = new Date().toISOString();
			out.push(
				el('h2', { text: t('next_blocks') }),
				el(
					'ul',
					{ class: 'rc-blocks' },
					view.blocks
						.filter((b) => b.end > now)
						.slice(0, 12)
						.map((b) =>
							el('li', {}, [
								RC.dates.el(b.start, RC.time(b.start, view.timezone)),
								el('span', { text: blockTitle(b) }),
							]),
						),
				),
			);
		}

		out.push(
			el('h2', { text: t('config_state') }),
			dl([
				[t('config_state'), t('state_' + config.state)],
				[t('planned_at'), RC.timeEl(config.loaded_at)],
			]),
		);

		if (data.sync) {
			const s = data.sync;
			out.push(
				el('h2', { text: t('sync') }),
				dl([
					[t('last_sync'), RC.timeEl(s.last_sync_at)],
					[t('last_success'), RC.timeEl(s.last_success_at)],
					['', t('open_tasks', { open: s.open_task_count, all: s.task_count })],
				]),
			);
			s.sources.forEach((src) => {
				out.push(
					el('p', {
						class: src.error ? 'rc-msg rc-error' : 'rc-muted',
						text: src.id + ': ' + (src.error || t('open_tasks', { open: src.open_task_count, all: src.task_count })),
					}),
				);
			});
		}
		root.replaceChildren(...out);
	};

	/* Blocks the worker keeps because it cannot act on them. */
	function keptText(k) {
		if (k.reason === 'unreadable') return t('kept_unreadable', { count: k.count, id: k.id });
		return k.id ? t('kept_unread', { count: k.count, id: k.id }) : t('kept_unread_unknown', { count: k.count });
	}

	/* The tasks of a plan that are deferred, with the key of their reason:
	   partly planned, or not at all. The plan does not say whether one
	   that is not planned at all starts after the horizon or finds no
	   free time in it. */
	function deferredTasks(view) {
		return view.tasks
			.filter((task) => task.outcome === 'deferred')
			.map((task) => ({
				title: task.title || task.task,
				reason: task.planned_minutes > 0 ? 'deferred_partly' : 'deferred_unplanned',
				minutes: task.planned_minutes,
			}));
	}
	views.deferredTasks = deferredTasks;

	function blockTitle(b) {
		if (b.travel) return t(b.travel === 'to' ? 'travel_to' : 'travel_back') + ': ' + b.title;
		return b.title + (b.context ? ' (' + b.context + ')' : '');
	}

	/* ---------- connection test (accounts) and collections (sources) ---------- */

	/* A saved, unchanged account is tested by id with its secret file;
	   any other asks for its password once. The password field is
	   write-only: it starts empty, is cleared as soon as the test is sent,
	   and its value goes nowhere but into that one request. */
	views.caldavTest = function (account) {
		const root = document.querySelector('[data-rc-view="caldav-test"], [data-rc-view="collections"]');
		if (!root) return;
		root.scrollIntoView({ behavior: RC.scrollBehavior(), block: 'nearest' });
		const saved = RC.configui.savedTest(account, RC.config.file && RC.config.file.instance);
		if (saved) return runTest(root, saved, account.id);
		const input = el('input', { type: 'password', id: 'rc-test-password', autocomplete: 'off', required: true });
		const send = (event) => {
			event.preventDefault();
			const password = input.value;
			input.value = '';
			return password ? runTest(root, RC.configui.newTest(account, password), account.id) : undefined;
		};
		root.replaceChildren(
			el('form', { class: 'rc-test-password', onsubmit: send }, [
				el('p', { class: 'rc-muted', text: t('test_password_hint') }),
				el('label', { for: 'rc-test-password', text: t('test_password') }),
				input,
				el('button', { type: 'submit', text: t('test_connection') }),
			]),
		);
		input.focus();
	};

	/* A list as a table with a head, so that every value has its column's
	   name; narrow screens show that name before the value. A list of
	   buttons is the row's actions. */
	function listTable(heads, rows) {
		return el('table', { class: 'rc-list' }, [
			el('thead', {}, [
				el(
					'tr',
					{},
					heads.map((key) => el('th', { scope: 'col' }, [t(key)])),
				),
			]),
			el(
				'tbody',
				{},
				rows.map((values) =>
					el(
						'tr',
						{},
						values.map((value, i) =>
							el(
								i ? 'td' : 'th',
								{
									scope: i ? null : 'row',
									class: Array.isArray(value) ? 'rc-row-actions' : null,
									'data-label': Array.isArray(value) ? null : t(heads[i]),
								},
								Array.isArray(value) ? value : [value],
							),
						),
					),
				),
			),
		]);
	}

	/* `account`: the id the found calendars are remembered under, for the
	   pickers of the task lists and calendars page. */
	async function runTest(root, request, account) {
		RC.message(root, t('testing'));
		const result = await RC.api('POST', '/api/caldav-test', request);
		const { status, data } = result;
		if (status === 429) {
			RC.message(root, t('too_many_tests'), 'error');
			return;
		}
		if (status !== 200) {
			RC.message(root, t('connection_failed', { message: RC.reason(result) }), 'error');
			return;
		}
		if (data.error) {
			RC.message(root, t('connection_failed', { message: t('caldav_error_' + data.error) }), 'error');
			return;
		}
		if (account) RC.configui.collections.remember(account, data.collections);
		root.replaceChildren(
			el('p', { class: 'rc-msg rc-ok', text: t('connection_ok') }),
			el('h2', { text: t('collections') }),
			listTable(
				['head_path', 'head_name', 'head_contains'],
				data.collections.map((c) => [
					el('code', { text: c.path }),
					c.name || '',
					[c.tasks ? t('tasks') : '', c.events ? t('events') : ''].filter(Boolean).join(', '),
				]),
			),
		);
	}

	/* Testing the account currently in the form: by id if it is saved like
	   this, otherwise with its password typed once. */
	views['caldav-test'] = function (root) {
		const form = document.querySelector('main form[data-mdp-form]');
		if (!form) return;
		const button = RC.button(
			t('test_connection'),
			RC.busy(() => {
				const value = (name) => (form.querySelector('[name="' + name + '"]') || {}).value || '';
				return views.caldavTest({
					type: 'caldav',
					id: value('id').trim(),
					url: value('caldav_url').trim(),
					username: value('user_name').trim(),
					password: { secret_file: value('password_secret_file').trim() },
				});
			}),
		);
		form.querySelector('button[type="submit"]').after(button);
		root.replaceChildren();
	};

	views.collections = function (root) {
		const accounts = RC.config.instance.accounts || [];
		root.replaceChildren(
			el(
				'div',
				{ class: 'rc-actions' },
				accounts.map((a) =>
					RC.button(
						t('picker_find', { account: a.id }),
						RC.busy(() => views.caldavTest(a)),
					),
				),
			),
		);
	};

	/* ---------- preview ---------- */

	const HOUR_PX = 48;
	const MIN_HOURS = 8;
	const WINDOW_MARGIN = 60;
	const DAY_NAMES = ['mon', 'tue', 'wed', 'thu', 'fri', 'sat', 'sun'];

	/* The planning windows of the instance's contexts on the given days
	   (YYYY-MM-DD) as [start, end] minutes of the day. Without contexts the
	   worker plans Monday to Friday, 09:00 to 17:00. */
	function contextWindows(instance, keys) {
		const contexts = (instance && instance.planning && instance.planning.contexts) || [];
		const minutes = (clock) => {
			const [h, m] = String(clock).split(':').map(Number);
			return h * 60 + m;
		};
		return keys
			.flatMap((key) => {
				const day = (new Date(key + 'T12:00:00Z').getUTCDay() + 6) % 7;
				if (!contexts.length) return day < 5 ? [[9 * 60, 17 * 60]] : [];
				return contexts.flatMap((c) => {
					const hours = c.hours && c.hours[DAY_NAMES[day]];
					return ((hours && hours.windows) || []).map((w) => [minutes(w.start), minutes(w.end)]);
				});
			})
			.filter(([start, end]) => start < end);
	}

	/* The whole hours [from, to) that hold the entries and the windows with
	   WINDOW_MARGIN before and after, at least MIN_HOURS. */
	function hourRange(entries, windows) {
		let first = 24 * 60;
		let last = 0;
		const padded = (windows || []).map(([start, end]) => [
			Math.max(0, start - WINDOW_MARGIN),
			Math.min(24 * 60, end + WINDOW_MARGIN),
		]);
		entries.concat(padded).forEach(([start, end]) => {
			first = Math.min(first, start);
			last = Math.max(last, end);
		});
		if (first >= last) [first, last] = [8 * 60, 18 * 60];
		let from = Math.floor(first / 60);
		let to = Math.ceil(last / 60);
		while (to - from < MIN_HOURS) {
			if (to < 24) to++;
			if (to - from < MIN_HOURS && from > 0) from--;
		}
		return [from, to];
	}
	views.contextWindows = contextWindows;
	views.hourRange = hourRange;

	const dayKeyIn = (tz, iso) => RC.dates.key(iso, tz);

	/* The blocks and busy times of a plan as entries for the week grid and
	   the list, and a legend of the given entries. Each context keeps its
	   colour: its place in `planning.contexts` of `instance`; contexts the
	   instance does not know follow them in the order of the plan. */
	function planEntries(view, instance) {
		const contexts = ((instance && instance.planning && instance.planning.contexts) || []).map((c) => c.id);
		const colour = (id) => {
			if (!contexts.includes(id)) contexts.push(id);
			return 'rc-block rc-ctx-' + (contexts.indexOf(id) % 4);
		};
		const entries = view.blocks
			.map((b) => ({
				start: b.start,
				end: b.end,
				title: blockTitle(b),
				cls: b.travel ? 'rc-travel' : colour(b.context),
				context: b.travel ? null : b.context,
			}))
			.concat(view.busy.map((b) => ({ start: b.start, end: b.end, title: b.title || t('busy'), cls: 'rc-busy' })));
		const legend = (list) => {
			const shown = new Set(
				list.map((e) => (e.context === undefined ? 'busy' : e.context === null ? 'travel' : 'ctx:' + e.context)),
			);
			return el(
				'ul',
				{ class: 'rc-legend' },
				contexts
					.filter((id) => shown.has('ctx:' + id))
					.map((id) => el('li', { class: colour(id), text: id }))
					.concat([
						shown.has('travel') ? el('li', { class: 'rc-travel', text: t('travel') }) : null,
						shown.has('busy') ? el('li', { class: 'rc-busy', text: t('busy_other') }) : null,
					]),
			);
		};
		return { entries, legend };
	}
	views.planEntries = planEntries;

	/* The planned blocks and busy times as calendar columns, plus a legend.
	   One column for each of `keys` (YYYY-MM-DD), the ones outside `range`
	   ([first, last]) greyed out.
	   The hours drawn hold the entries and the windows of `instance`'s
	   contexts on those days with an hour before and after, at least
	   eight. */
	function weekGrid(view, options) {
		const tz = view.timezone;
		const dayKey = (iso) => dayKeyIn(tz, iso);
		const minutesOfDay = (iso) => RC.dates.minutes(iso, tz);
		const { entries, legend } = planEntries(view, options.instance);
		const days = {};
		entries.forEach((e) => {
			const key = dayKey(e.start);
			(days[key] = days[key] || []).push(e);
		});
		const today = dayKey(new Date().toISOString());
		const keys = options.keys;
		const span = (e, key) => {
			const start = minutesOfDay(e.start);
			const end = dayKey(e.end) === key ? Math.max(start + 10, minutesOfDay(e.end)) : 24 * 60;
			return [start, end];
		};

		const [from, to] = hourRange(
			keys.flatMap((key) => (days[key] || []).map((e) => span(e, key))),
			contextWindows(options.instance, keys),
		);
		const height = (to - from) * HOUR_PX + 'px';
		const top = (minutes) => (minutes / 60 - from) * HOUR_PX;

		// Positions and heights are set through the CSSOM, which the CSP allows.
		const hourBody = el('div', { class: 'rc-hours-body' });
		hourBody.style.height = height;
		for (let h = from; h < to; h++) {
			const label = el('span', { text: String(h).padStart(2, '0') });
			label.style.top = top(h * 60) + 'px';
			hourBody.appendChild(label);
		}
		const grid = el('div', { class: 'rc-week' }, [
			el('div', { class: 'rc-hours', 'aria-hidden': 'true' }, [el('div', { class: 'rc-day-head' }), hourBody]),
		]);
		const range = options.range;
		keys.forEach((key) => {
			const format = (opts) => RC.dates.calendar(key, opts);
			const head = el(
				'div',
				{ class: 'rc-day-head', title: format({ weekday: 'long', day: 'numeric', month: 'long' }) },
				[
					el('span', { text: format({ weekday: 'short' }) }),
					el('b', { text: format({ day: 'numeric' }) }),
					el('span', { class: 'rc-sr', text: ' ' + format({ month: 'long' }) }),
				],
			);
			const body = el('div', { class: 'rc-day-body' });
			body.style.height = height;
			(days[key] || []).forEach((e) => {
				const [start, end] = span(e, key);
				// The time is read out too; on screen the position shows it.
				const when = RC.dates.span(e.start, e.end, tz);
				const node = el('div', { class: 'rc-entry ' + e.cls, title: when + ': ' + e.title }, [
					el('span', { class: 'rc-sr', text: when + ': ' }),
					e.title,
				]);
				node.style.top = top(start) + 'px';
				node.style.height = Math.max(14, ((end - start) / 60) * HOUR_PX) + 'px';
				body.appendChild(node);
			});
			const outside = range && (key < range[0] || key > range[1]);
			if (key === today) head.setAttribute('aria-current', 'date');
			grid.appendChild(
				el('div', { class: 'rc-day' + (key === today ? ' rc-today' : '') + (outside ? ' rc-outside' : '') }, [
					head,
					body,
				]),
			);
		});

		return [
			enlargeable(
				el('div', { class: 'rc-week-scroll', role: 'region', tabindex: '0', 'aria-label': t('preview_week') }, [grid]),
			),
			legend(keys.flatMap((key) => days[key] || [])),
		];
	}

	/* The week grid in the wrapper and with the button markdown-pages.js
	   gives its tables: the button shows a copy of `box` in the library's
	   dialog, over the whole window. Without the library, `box` alone. */
	function enlargeable(box) {
		const pages = window.MarkdownPages;
		if (!pages || typeof pages.enlarge !== 'function') return box;
		const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
		[
			['viewBox', '0 0 24 24'],
			['width', '16'],
			['height', '16'],
			['fill', 'none'],
			['stroke', 'currentColor'],
			['stroke-width', '2'],
			['stroke-linecap', 'round'],
			['stroke-linejoin', 'round'],
			['aria-hidden', 'true'],
		].forEach(([k, v]) => svg.setAttribute(k, v));
		// The library's expand icon.
		['M15 3h6v6', 'M9 21H3v-6', 'M21 3l-7 7', 'M3 21l7-7'].forEach((d) => {
			const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
			path.setAttribute('d', d);
			svg.appendChild(path);
		});
		const button = el('button', {
			type: 'button',
			class: 'mdp-enlarge mdp-table-expand',
			'aria-label': t('preview_enlarge'),
			title: t('preview_enlarge'),
			onclick: () => pages.enlarge(box),
		});
		button.appendChild(svg);
		return el('div', { class: 'mdp-table rc-week-box' }, [box, button]);
	}

	const addDays = (key, n) => {
		const [y, m, d] = key.split('-').map(Number);
		return new Date(Date.UTC(y, m - 1, d + n)).toISOString().slice(0, 10);
	};

	/* The first day of the week, 0 for Sunday to 6: the browser language's,
	   Monday where the browser does not tell. A setting of the user's will
	   take precedence here. */
	function firstWeekday() {
		const locale = typeof Intl.Locale === 'function' ? new Intl.Locale(navigator.language || 'en') : null;
		const info = locale && (typeof locale.getWeekInfo === 'function' ? locale.getWeekInfo() : locale.weekInfo);
		return info && info.firstDay ? info.firstDay % 7 : 1;
	}

	/* The pages of days (YYYY-MM-DD) that hold the days from `first` to
	   `last`. The first starts on `first` and ends with its week, which
	   starts on weekday `weekStart` (0 for Sunday); the past days of that
	   week are left out, as the worker reads no calendar before now. If
	   fewer than FIRST_PAGE_DAYS days are left of it, the first page takes
	   the next week too. Every other page is a week. */
	const FIRST_PAGE_DAYS = 3;
	function weeksOf(first, last, weekStart) {
		const days = (start, count) => Array.from({ length: count }, (_, i) => addDays(start, i));
		const rest = 7 - ((new Date(first + 'T12:00:00Z').getUTCDay() - weekStart + 7) % 7);
		const length = rest < FIRST_PAGE_DAYS && addDays(first, rest) <= last ? rest + 7 : rest;
		const weeks = [days(first, length)];
		for (let start = addDays(first, length); start <= last; start = addDays(start, 7)) weeks.push(days(start, 7));
		return weeks;
	}
	views.weeksOf = weeksOf;

	/* The planned days, from today to the end of the horizon: one week at a
	   time (the first from today on), or as a list of the days with entries. More than a week starts
	   as the list; a switch to the other is kept while the page is open. */
	let planMode = null;
	function planView(view, instance) {
		const tz = view.timezone;
		const { entries, legend } = planEntries(view, instance);
		const first = dayKeyIn(tz, new Date().toISOString());
		const last = [dayKeyIn(tz, new Date(Date.parse(view.horizon_end) - 1).toISOString())]
			.concat(entries.map((e) => dayKeyIn(tz, e.start)))
			.reduce((a, b) => (a > b ? a : b), first);
		const weeks = weeksOf(first, last, firstWeekday());
		const total = Math.round((Date.parse(last) - Date.parse(first)) / 864e5) + 1;
		let mode = planMode || (total > 7 ? 'list' : 'week');
		let page = 0;

		const body = el('div');
		const label = el('b', { class: 'rc-plan-range' });
		const count = el('span', { class: 'rc-muted' });
		const prev = RC.button(
			'‹',
			() => {
				page--;
				render();
			},
			'secondary',
		);
		const next = RC.button(
			'›',
			() => {
				page++;
				render();
			},
			'secondary',
		);
		prev.setAttribute('aria-label', t('week_previous'));
		next.setAttribute('aria-label', t('week_next'));
		const pager = el('span', { class: 'rc-pager' }, [prev, label, next, count]);
		const show = (to) => () => {
			mode = planMode = to;
			render();
		};
		const weekButton = RC.button(t('preview_week'), show('week'), 'secondary');
		const listButton = RC.button(t('preview_list'), show('list'), 'secondary');
		const switcher = el('span', { class: 'rc-switch', role: 'group', 'aria-label': t('preview_view') }, [
			weekButton,
			listButton,
		]);
		const summary = el('span', {
			class: 'rc-muted',
			text: RC.dates.period(first, last) + ' · ' + t('preview_days', { count: total }),
		});
		// Said once, as the grid and the chips show bare times.
		const zone = RC.dates.zoneName(new Date().toISOString(), tz)
			? el('p', { class: 'rc-muted', text: t('times_in', { zone: tz }) })
			: null;

		const list = () => {
			const days = {};
			entries
				.map((e) => [dayKeyIn(tz, e.start), e])
				.filter(([key]) => key >= first && key <= last)
				.sort((a, b) => Date.parse(a[1].start) - Date.parse(b[1].start))
				.forEach(([key, e]) => {
					(days[key] = days[key] || []).push(e);
				});
			const keys = Object.keys(days).sort();
			if (!keys.length) return [el('p', { class: 'rc-muted', text: t('preview_nothing') })];
			const now = RC.dates.key(new Date().toISOString(), tz);
			return [
				el(
					'ol',
					{ class: 'rc-agenda' },
					keys.map((key) =>
						el('li', { class: key === first ? 'rc-today' : '', 'aria-current': key === now ? 'date' : null }, [
							RC.dates.el(key, RC.dates.calendar(key, { weekday: 'short', day: 'numeric', month: 'short' })),
							el(
								'ul',
								{},
								days[key].map((e) => {
									const when = RC.dates.span(e.start, e.end, tz);
									return el('li', { class: 'rc-chip ' + e.cls }, [
										el('time', { datetime: e.start, text: when }),
										' ' + e.title,
									]);
								}),
							),
						]),
					),
				),
				legend(keys.flatMap((key) => days[key])),
			];
		};

		const render = () => {
			weekButton.setAttribute('aria-pressed', String(mode === 'week'));
			listButton.setAttribute('aria-pressed', String(mode === 'list'));
			pager.hidden = mode !== 'week';
			summary.hidden = mode === 'week';
			if (mode === 'week') {
				const keys = weeks[page];
				label.textContent = RC.dates.period(keys[0], keys[keys.length - 1]);
				count.textContent = t('week_of', { n: page + 1, count: weeks.length });
				prev.disabled = page === 0;
				next.disabled = page === weeks.length - 1;
				body.replaceChildren(...weekGrid(view, { keys: keys, range: [first, last], instance: instance }));
			} else {
				body.replaceChildren(...list());
			}
		};
		render();
		return [el('div', { class: 'rc-plan-bar' }, [pager, summary, switcher]), zone, body].filter(Boolean);
	}

	// The button that deletes the temporary calendar `id`. It stays usable
	// after a failure; a calendar that is already gone counts as deleted.
	function discardCalendar(id) {
		const note = el('span', { role: 'status' });
		const button = RC.button(t('preview_discard_calendar'), async () => {
			button.disabled = true;
			const result = await RC.api('DELETE', '/api/preview/' + encodeURIComponent(id));
			const { status } = result;
			const gone = status === 204 || status === 404;
			button.disabled = gone;
			note.className = 'rc-msg ' + (gone ? 'rc-ok' : 'rc-error');
			note.textContent = gone ? t('preview_discarded') : t('preview_discard_failed', { message: RC.reason(result) });
		});
		return [button, ' ', note];
	}
	views.discardCalendar = discardCalendar;

	views.preview = function (root) {
		// The bar says why; there is nothing to preview.
		if (RC.config.broken) {
			root.replaceChildren();
			return;
		}
		const draft = RC.draftInstance();
		const checkbox = el('input', { type: 'checkbox', id: 'rc-preview-calendar' });
		const result = el('div');
		const plan = async () => {
			result.replaceChildren(el('p', { 'aria-busy': 'true', text: t('preview_running') }));
			const instance = draft || (RC.config.file && RC.config.file.instance) || RC.config.instance;
			const response = await RC.api('POST', '/api/preview', { instance: instance, calendar: checkbox.checked });
			const { status, data } = response;
			if (status === 422) {
				RC.invalid(result, data);
				return;
			}
			if (status !== 200) {
				RC.failed(result, 'not_planned', response, () => run.click());
				return;
			}
			const out = [];
			data.errors.forEach((e) => out.push(el('p', { class: 'rc-msg rc-error', text: e })));
			const cal = data.preview_calendar;
			if (cal) {
				if (cal.error && !cal.path) {
					out.push(el('p', { class: 'rc-msg rc-warn', text: t('preview_calendar_failed', { message: cal.error }) }));
				} else {
					out.push(
						el('p', { class: 'rc-msg rc-ok' }, [
							t('preview_calendar_made', { path: cal.path, expires: RC.time(cal.expires_at) }),
							' ',
							...discardCalendar(cal.id),
						]),
					);
					if (cal.error) out.push(el('p', { class: 'rc-msg rc-error', text: cal.error }));
				}
			}
			out.push(...planView(data, instance));
			out.push(
				el('h2', { text: t('preview_tasks') }),
				listTable(
					['head_task', 'head_outcome', 'head_planned'],
					data.tasks.map((task) => [
						task.title,
						t('outcome_' + task.outcome) + (task.overdue ? ', ' + t('overdue') : ''),
						t('minutes', { m: task.planned_minutes }),
					]),
				),
			);
			result.replaceChildren(...out);
		};
		const run = el('button', { type: 'button', text: t('preview_run'), onclick: RC.busy(plan) });
		root.replaceChildren(
			el('p', { class: 'rc-muted', text: t(draft ? 'preview_source_draft' : 'preview_source_file') }),
			el('label', { for: 'rc-preview-calendar' }, [checkbox, ' ' + t('preview_calendar', { minutes: 30 })]),
			run,
			result,
		);
	};

	/* ---------- JSON ---------- */

	views.json = function (root) {
		const file = RC.config.file || {};
		const draft = RC.draftInstance();
		const area = el('textarea', { class: 'rc-json', rows: 28, spellcheck: 'false', 'aria-label': 'instance.json' });
		area.value = draft ? RC.pretty(draft) : file.exists ? file.text : RC.pretty(RC.emptyInstance());
		const out = el('div');
		const check = async () => {
			let value;
			try {
				value = JSON.parse(area.value);
			} catch (e) {
				RC.message(out, t('json_not_json', { message: e.message }), 'error');
				return false;
			}
			const result = await RC.api('POST', '/api/validate', { instance: value });
			const { status, data } = result;
			if ((status !== 200 && status !== 422) || !data) {
				RC.failed(out, 'not_checked', result);
				return false;
			}
			if (data.ok) {
				RC.message(out, t('json_valid'), 'ok');
				return true;
			}
			RC.invalid(out, data);
			return false;
		};
		if (file.error)
			RC.message(out, t('invalid_at', { path: file.error.path || '/', message: file.error.message }), 'error');
		root.replaceChildren(
			area,
			el('div', { class: 'rc-actions' }, [
				RC.button(t('json_validate'), RC.busy(check)),
				el('button', {
					type: 'button',
					text: t('save'),
					onclick: RC.busy(async () => {
						// With the hash the text started from, not that of the file now.
						if (await check()) await RC.save(out, { text: area.value });
					}),
				}),
			]),
			out,
		);
	};

	/* ---------- history ---------- */

	views.history = async function (root) {
		RC.loading(root);
		const result = await RC.api('GET', '/api/backups');
		const { status, data } = result;
		if (status !== 200) {
			RC.failed(root, 'not_loaded', result, () => views.history(root));
			return;
		}
		if (!data.length) {
			RC.message(root, t('history_empty'));
			return;
		}
		const detail = el('div', { class: 'rc-detail' });
		// The data of a successful request, else null with the failure shown.
		const get = async (path) => {
			const response = await RC.api('GET', path);
			if (response.status === 200) return response.data;
			RC.failed(detail, 'not_loaded', response);
			return null;
		};
		const read = (name) => get('/api/backups/' + encodeURIComponent(name));
		const rows = data.map((backup) => [
			RC.timeEl(backup.created),
			el('code', { text: backup.name }),
			[
				RC.button(
					t('view'),
					RC.busy(async () => {
						const b = await read(backup.name);
						if (b)
							detail.replaceChildren(el('h2', { text: backup.name }), el('pre', { class: 'rc-diff', text: b.text }));
					}),
				),
				RC.button(
					t('compare'),
					RC.busy(async () => {
						const b = await read(backup.name);
						const current = b && (await get('/api/config'));
						if (current)
							detail.replaceChildren(
								el('h2', { text: backup.name + ' → instance.json' }),
								RC.diffView(b.text, current.text || ''),
							);
					}),
				),
				RC.button(
					t('restore'),
					RC.busy(async () => {
						const lost = RC.config.dirty ? ' ' + t('confirm_restore_draft', { count: RC.changes().length }) : '';
						if (!window.confirm(t('confirm_restore', { name: backup.name }) + lost)) return;
						const current = await get('/api/config');
						if (!current) return;
						const restored = await RC.api('POST', '/api/backups/' + encodeURIComponent(backup.name) + '/restore', {
							base_hash: current.hash || null,
						});
						if (restored.status === 200) {
							sessionStorage.removeItem('recupero-draft');
							// The draft was based on the file before; it is gone with it.
							RC.config.dirty = false;
							RC.config.broken = null;
							RC.renderBar();
							await views.history(root);
							root.appendChild(el('p', { class: 'rc-msg rc-ok', text: t('restored') }));
							RC.say(t('restored'));
						} else {
							RC.failed(detail, 'not_restored', restored);
						}
					}),
				),
				RC.button(
					t('delete_backup'),
					RC.busy(async () => {
						if (!window.confirm(t('confirm_delete', { name: backup.name }))) return;
						const deleted = await RC.api('DELETE', '/api/backups/' + encodeURIComponent(backup.name));
						if (deleted.status >= 200 && deleted.status < 300) await views.history(root);
						else RC.failed(detail, 'not_deleted', deleted);
					}),
				),
			],
		]);
		// Every row has the same buttons: their names say which backup.
		rows.forEach(([, , buttons], i) =>
			buttons.forEach((button) =>
				button.setAttribute('aria-label', button.textContent + ': ' + RC.time(data[i].created)),
			),
		);
		root.replaceChildren(listTable(['head_created', 'head_file', 'actions'], rows), detail);
	};

	/* ---------- login ---------- */

	views.login = function (root) {
		if (RC.session.auth === 'none') {
			RC.message(root, t('login_none'));
			return;
		}
		if (RC.session.authenticated) {
			const note = el('div');
			root.replaceChildren(
				el('p', { text: t('logged_in') }),
				el('button', {
					type: 'button',
					class: 'secondary',
					text: t('logout'),
					onclick: RC.busy(async () => {
						const result = await RC.api('POST', '/api/logout');
						if (result.status === 0 || result.status >= 500) {
							RC.failed(note, 'not_logged_out', result);
							return;
						}
						sessionStorage.clear();
						window.location.href = '?page=login';
					}),
				}),
				note,
			);
			return;
		}
		const token = el('input', { type: 'password', id: 'rc-token', autocomplete: 'current-password', required: true });
		const code = el('input', {
			type: 'text',
			id: 'rc-code',
			inputmode: 'numeric',
			autocomplete: 'one-time-code',
			pattern: '[0-9]{6}',
			maxlength: '6',
			required: true,
		});
		const out = el('div');
		const form = el('form', {}, [
			el('label', { for: 'rc-token', text: t('login_token') }),
			token,
			el('label', { for: 'rc-code', text: t('login_code') }),
			code,
			el('button', { type: 'submit', text: t('login') }),
			out,
			el('p', { class: 'rc-muted', text: t('login_help') }),
		]);
		const login = RC.busy(async () => {
			const result = await RC.api('POST', '/api/login', { token: token.value.trim(), code: code.value.trim() });
			if (result.status === 200) {
				// The status page decides where the visit starts.
				window.RecuperoEntry.restart(sessionStorage);
				window.location.href = '.';
			} else {
				// Here 401 means the token or code is wrong.
				const reason = result.status === 401 ? (result.data && result.data.error) || result.status : RC.reason(result);
				RC.message(out, t('login_failed', { message: reason }), 'error');
			}
		});
		form.addEventListener('submit', (e) => {
			e.preventDefault();
			return login(e);
		});
		root.replaceChildren(form);
	};

	RC.onPage((main) => {
		const jobs = Array.from(main.querySelectorAll('[data-rc-view]')).map((node) => {
			const name = node.getAttribute('data-rc-view');
			const view = views[name];
			// Without the configuration the bar shows why, with "Try again".
			if (RC.loadError && name !== 'login') return null;
			return view ? view(node) : null;
		});
		return Promise.all(jobs);
	});
})();
