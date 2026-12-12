/* Recupero: where a visit starts. After the login it is the PWA area
   (pwa/), unless no CalDAV account is saved yet: then the configuration.
   Only the first page of a visit in a tab is redirected, so the Status page
   of the configuration stays reachable afterwards. Shared by the
   configuration (index.html) and the PWA area (pwa/index.html). */
(function () {
	'use strict';

	const KEY = 'recupero-entered';

	/* Whether the saved configuration (an answer of /api/config) has at
	   least one CalDAV account. */
	function hasAccount(file) {
		const accounts = file && file.instance && file.instance.accounts;
		return Array.isArray(accounts) && accounts.length > 0;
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

	window.RecuperoEntry = { hasAccount: hasAccount, firstPage: firstPage, restart: restart };
})();
