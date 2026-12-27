/* Recupero UI: binds the :::form blocks of the config pages to keys of
   instance.json. markdown-pages.js renders the forms (field names are the
   labels in lower case, spaces as "_"); a page spec of configui-specs.js
   maps the forms of a page, in order, to an object or a list in the
   configuration. Input is checked here as it is typed; the backend checks it again, with the
   worker's own rules, before anything is saved. */
(() => {
	'use strict';

	const RC = window.RC;
	const t = RC.t;
	const { HOURS_COLUMNS, HOURS_PRESETS, BUDGET_PRESETS, moveHours, moveBudget, attachHours } = RC.forms;
	const {
		ids,
		collections,
		pathNote,
		attachPicker,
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
	} = RC.forms;
	const { label, locate, changes } = RC.forms;
	const { FIELD, collectionPath, fromTemplate, SPECS } = RC.forms;
	const { getPath, setPath, same, sortAZ, textToHours, weekSummary } = RC.forms;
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
		return node?.textContent.replace(/\s*\*\s*$/, '').trim() || label(f.name);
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
				.filter((f) =>
					f.needs?.some((name) => form.querySelector('[name="' + CSS.escape(name) + '"][aria-invalid="true"]')),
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
		if (event.detail?.region !== 'main' || !SPECS[RC.page]) return;
		document
			.getElementById('main')
			.querySelectorAll('form[data-mdp-form]')
			.forEach((form) =>
				form.querySelectorAll('input, select, textarea, button').forEach((/** @type {HTMLInputElement} */ el) => {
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
		const same = (saved?.accounts || []).find((a) => a.id === account.id);
		if (!same) return null;
		const secret = (a) => a.password?.secret_file || '';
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

	// Looked up by the files loaded before this one.
	Object.assign(RC.forms, { savedTest, markDay });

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
