/* Recupero UI, configuration pages: working hours as a table, with presets
   and changes to all days. */
(() => {
	'use strict';

	const RC = window.RC;
	const t = RC.t;
	const P = RC.forms;
	const { DAYS, list, hoursToText, textToHours, formatDuration, weekSummary } = P;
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
		if (!day?.windows.length) return day;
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
		if (!day?.windows.length) return day;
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
				} catch {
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
				(_day, key) => (hours[key] ? { windows: hours[key].windows.slice() } : { windows: [] }),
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
					if (!day?.windows.length) return day;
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
		if (input?.tagName !== 'INPUT') return;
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
		} catch {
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
		P.markDay(group);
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

	Object.assign(P, { HOURS_COLUMNS, HOURS_PRESETS, BUDGET_PRESETS, moveHours, moveBudget, attachHours });
})();
