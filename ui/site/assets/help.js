/* Recupero UI: the "?" button next to the heading of every page. It shows
   and hides a few hints about the page, from assets/i18n (help_<page>).
   The hints are part of this site; the only thing outside it is the link to
   the documentation at the end, and nothing is loaded from there unless it
   is followed. */
(function () {
	'use strict';

	const RC = window.RC;
	const t = RC.t;
	const DOCS = 'https://recupero-app.github.io/docs/';

	/* Per page of the configuration (the `page` parameter, '' for the
	   status page): its hints, whether it has forms with Apply, and the part
	   of the documentation that explains it. */
	const PAGES = {
		'': { hints: 'help_status', docs: '?page=configuration#conflicts' },
		accounts: { hints: 'help_accounts', apply: true, docs: '?page=ui#connection-test' },
		sources: { hints: 'help_sources', apply: true, docs: '?page=configuration#calendars' },
		contexts: { hints: 'help_contexts', apply: true, docs: '?page=configuration#contexts' },
		planning: {
			hints: 'help_planning',
			apply: true,
			docs: '?page=configuration#how-the-planning-settings-work-together',
		},
		travel: { hints: 'help_travel', apply: true, docs: '?page=configuration#travel-time' },
		categories: { hints: 'help_categories', apply: true, docs: '?page=configuration#category-rules' },
		sync: { hints: 'help_sync', apply: true, docs: '?page=configuration#sync' },
		notifications: { hints: 'help_notifications', apply: true, docs: '?page=configuration#notifications' },
		preview: { hints: 'help_preview', docs: '?page=ui#preview' },
		json: { hints: 'help_json', docs: '?page=ui#saving-and-backups' },
		history: { hints: 'help_history', docs: '?page=ui#saving-and-backups' },
		login: { hints: 'help_login', docs: '?page=ui#login' },
	};

	/* The pages of the task area (pwa/), the same way. */
	const TASK_PAGES = {
		'': { hints: 'help_tasks', docs: '?page=ui#tasks' },
	};

	/* The hints of a page as a list of texts, with the note on Apply last
	   on pages with forms; null for a page without hints. */
	function content(page, area) {
		const spec = (area === 'tasks' ? TASK_PAGES : PAGES)[page];
		if (!spec) return null;
		const own = RC.texts[spec.hints];
		const hints = (Array.isArray(own) ? own : []).concat(spec.apply ? [t('help_apply')] : []);
		if (!hints.length) return null;
		return { hints: hints, docs: DOCS + spec.docs };
	}

	/* A hint is plain text; **…** marks the name of a field or button. */
	function hintNodes(text) {
		return String(text)
			.split(/\*\*(.+?)\*\*/)
			.map((part, i) => (i % 2 ? RC.el('b', { text: part }) : part))
			.filter((part) => part !== '');
	}

	function render(main, page, area) {
		const help = content(page, area);
		const heading = main.querySelector('h1');
		if (!help || !heading || main.querySelector('.rc-help-toggle')) return;
		const id = 'rc-help';
		const box = RC.el(
			'div',
			{ id: id, class: 'rc-help', role: 'region', 'aria-label': t('help_title'), hidden: true },
			[
				RC.el(
					'ul',
					{},
					help.hints.map((hint) => RC.el('li', {}, hintNodes(hint))),
				),
				RC.el('p', { class: 'rc-help-docs' }, [
					RC.el('a', { href: help.docs, target: '_blank', rel: 'noopener noreferrer', text: t('help_docs') }),
				]),
			],
		);
		const toggle = RC.el('button', {
			type: 'button',
			class: 'rc-help-toggle',
			text: '?',
			title: t('help_toggle'),
			'aria-label': t('help_toggle'),
			'aria-expanded': 'false',
			'aria-controls': id,
		});
		const show = (open) => {
			box.hidden = !open;
			toggle.setAttribute('aria-expanded', String(open));
		};
		toggle.addEventListener('click', () => show(box.hidden));
		box.addEventListener('keydown', (event) => {
			if (event.key === 'Escape') {
				show(false);
				toggle.focus();
			}
		});
		const title = RC.el('div', { class: 'rc-title' });
		heading.before(title);
		title.append(heading, toggle);
		title.after(box);
	}

	RC.help = { pages: PAGES, taskPages: TASK_PAGES, content: content, hintNodes: hintNodes, render: render };

	RC.onPage((main) => render(main, new URLSearchParams(window.location.search).get('page') || '', RC.area));
})();
