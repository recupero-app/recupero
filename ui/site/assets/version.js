/* Recupero UI: the versions of the UI and of the worker, small, below the
   page menu. They come from this site's /api/version once per page, the
   worker's asked for live, with the time it last confirmed it so that a
   stale value shows; a worker that cannot be reached is "unknown", not an
   error. */
(function () {
	'use strict';

	const RC = window.RC;
	const t = RC.t;
	const ID = 'rc-version';

	const known = (value) => (typeof value === 'string' && value.trim() ? value : null);

	/* What to show for an answer of /api/version (null: no answer): one
	   line for each, when the worker last confirmed its version (null if
	   unknown), and whether the two differ. */
	function lines(data) {
		const web = known(data && data.web);
		const worker = known(data && data.worker);
		const at = worker ? known(data.worker_reported_at) : null;
		return {
			web: t('version_web', { version: web || t('version_unknown') }),
			worker: t('version_worker', { version: worker || t('version_unknown') }),
			reported: at ? { iso: at, text: t('version_reported', { time: RC.time(at) }) } : null,
			differ: Boolean(web && worker && web !== worker),
		};
	}

	function render(sidebar, data) {
		if (!sidebar || !data) return;
		const shown = lines(data);
		const box = RC.el('p', { id: ID, class: 'rc-version' }, [
			RC.el('span', { text: shown.web }),
			RC.el('span', { text: shown.worker }),
			shown.reported
				? RC.el('time', { class: 'rc-version-at', datetime: shown.reported.iso, text: shown.reported.text })
				: null,
			shown.differ ? RC.el('span', { class: 'rc-version-differ', text: t('version_differ') }) : null,
		]);
		const old = document.getElementById(ID);
		if (old) old.replaceWith(box);
		else sidebar.appendChild(box);
	}

	let answer = null;
	const show = () => render(document.getElementById('sidebar'), answer);

	RC.version = { lines: lines, render: render };

	document.addEventListener('mdp:rendered', (event) => {
		if (event.detail && event.detail.region === 'header') show();
	});
	RC.ready.then(async () => {
		// Without a login there is nothing to ask for: /api/version is
		// behind it, like the rest of the API.
		if (RC.session.auth !== 'none' && !RC.session.authenticated) return;
		const { status, data } = await RC.api('GET', '/api/version');
		answer = status === 200 && data ? data : {};
		show();
	});
})();
