/* Recupero UI, configuration pages: the values of instance.json as the forms
   handle them: keys by their path, text of day hours, durations, sorting.
   The configui-*.js files and configui.js share what they need of each other
   through RC.forms; configui.js publishes RC.configui. */
(() => {
	'use strict';

	const RC = window.RC;
	const t = RC.t;
	RC.forms = {};
	const P = RC.forms;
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

	const clockMinutes = (s) => {
		const [h, m] = s.split(':').map(Number);
		return h * 60 + m;
	};
	const clockText = (n) => String(Math.floor(n / 60)).padStart(2, '0') + ':' + String(n % 60).padStart(2, '0');

	function textToHours(text) {
		const value = String(text || '').trim();
		if (!value) return undefined;
		const parts = value.split('/');
		if (parts.length > 2) throw new Error('hours');
		const [windowsText, maxText] = parts;
		// The worker's rules: HH:MM from 00:00 to 24:00, start before end,
		// windows in order and not overlapping.
		let previousEnd = -1;
		const windows = list(windowsText).map((w) => {
			const m = /^(\d{1,2}:[0-5]\d)\s*-\s*(\d{1,2}:[0-5]\d)$/.exec(w);
			if (!m) throw new Error('hours');
			const pad = (s) => (s.length === 4 ? '0' + s : s);
			const start = pad(m[1]);
			const end = pad(m[2]);
			if (!CLOCK.test(start) || !CLOCK.test(end)) throw new Error('hours');
			if (clockMinutes(start) >= clockMinutes(end) || clockMinutes(start) < previousEnd) throw new Error('hours');
			previousEnd = clockMinutes(end);
			return { start: start, end: end };
		});
		const day = { windows: windows };
		if (maxText?.trim()) {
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
			const day = hours?.[key];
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

	Object.assign(P, {
		clockMinutes,
		clockText,
		ID,
		FILE,
		DAYS,
		getPath,
		setPath,
		same,
		list,
		fold,
		sortAZ,
		hoursToText,
		textToHours,
		rhythmText,
		formatDuration,
		weekSummary,
	});
})();
