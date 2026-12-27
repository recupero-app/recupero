/* Recupero UI, configuration pages: where a path of the configuration is
   edited, and what the draft changes against the saved configuration. */
(() => {
	'use strict';

	const RC = window.RC;
	const t = RC.t;
	const P = RC.forms;
	const { getPath, setPath, same, formatDuration, SPECS } = P;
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
				parts.push(item?.[section.key] ? String(item[section.key]) : '#' + (Number(index[1]) + 1));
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
								if (!Array.isArray(list)) {
									list = [];
									setPath(draft, section.list, list);
								}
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

	Object.assign(P, { label, locate, hidden, changes });
})();
