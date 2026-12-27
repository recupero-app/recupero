/* Recupero: where a visit starts. After the login it is the PWA area
   (pwa/), unless the setup is not complete yet: then the Status page of the
   configuration, which lists the steps.
   Only the first page of a visit in a tab is redirected, so the Status page
   of the configuration stays reachable afterwards. Shared by the
   configuration (index.html) and the PWA area (pwa/index.html). */
(function () {
	'use strict';

	const KEY = 'recupero-entered';

	const some = (list, test) => Array.isArray(list) && list.some(test || (() => true));

	/* The steps of the setup in order, each with the settings page that does
	   it and whether the saved configuration (an answer of /api/config) has
	   it. Without the required ones the worker plans nothing. */
	function setupSteps(file) {
		const instance = (file && file.instance) || {};
		const step = (id, page, required, done) => ({ id: id, page: page, required: required, done: done });
		return [
			step('account', 'accounts', true, some(instance.accounts)),
			step('task_list', 'sources', true, some(instance.task_sources)),
			step(
				'target',
				'sources',
				true,
				some(instance.calendars, (c) => c.role === 'target'),
			),
			step('contexts', 'contexts', false, some(instance.planning && instance.planning.contexts)),
		];
	}

	/* The first required step that is missing, or null. */
	function missingStep(file) {
		return setupSteps(file).find((s) => s.required && !s.done) || null;
	}

	/* Whether this is the first page of the visit; marks the visit as
	   started. */
	function firstPage(storage) {
		const first = !storage.getItem(KEY);
		storage.setItem(KEY, '1');
		return first;
	}

	/* Starts a new visit, so that the next page decides again (after a
	   login). */
	function restart(storage) {
		storage.removeItem(KEY);
	}

	window.RecuperoEntry = { setupSteps: setupSteps, missingStep: missingStep, firstPage: firstPage, restart: restart };
})();
