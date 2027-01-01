/* Recupero UI, configuration pages: what a field offers to choose from:
   options, the account's collections, categories, calendars, task lists and
   rhythms. */
(() => {
	'use strict';

	const RC = window.RC;
	const t = RC.t;
	const P = RC.forms;
	const { getPath, setPath, list, fold, sortAZ, rhythmText, FIELD, RHYTHM_TEMPLATES, fromTemplate } = P;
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
			} catch {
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
		const request = account && P.savedTest(account, RC.config.file?.instance);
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
		const file = RC.config.file?.instance;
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
		if (input?.tagName !== 'INPUT') return;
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
		} catch {
			return [];
		}
	}

	function missingSecrets() {
		return RC.status?.config?.missing_secrets || [];
	}

	function attachOptions(form, f) {
		if (!f.options) return;
		const input = form.querySelector('[name="' + CSS.escape(f.name) + '"]');
		if (input?.tagName !== 'INPUT') return;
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
		const set = input?.closest?.('fieldset');
		const caption = set?.querySelector('legend');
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
		if (input?.tagName !== 'INPUT') return;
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
		return hit?.name ? hit.name : '';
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
		if (input?.tagName !== 'INPUT') return;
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
		if (input?.tagName !== 'INPUT') return;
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

	Object.assign(P, {
		ids,
		collections,
		pathNote,
		attachPicker,
		timezones,
		missingSecrets,
		attachOptions,
		attachLimits,
		nameCheckbox,
		categoryChoices,
		attachCategories,
		calendarChoices,
		taskListChoices,
		attachChoices,
		pendingRhythms,
		rhythmFor,
		attachRhythm,
		addPendingRhythm,
	});
})();
