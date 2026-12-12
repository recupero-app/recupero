/* Recupero: the PWA area, a placeholder for fine-tuning single tasks. It
   needs the login of the configuration and a saved CalDAV account; without
   them it sends the browser to the login or to the accounts page. */
(function () {
	'use strict';

	const entry = window.RecuperoEntry;

	async function get(path) {
		try {
			const response = await fetch(path, { credentials: 'same-origin', cache: 'no-store' });
			return { status: response.status, data: await response.json() };
		} catch (e) {
			return { status: 0, data: null };
		}
	}

	(async function () {
		entry.firstPage(sessionStorage);
		const session = await get('/api/session');
		if (session.status === 200 && session.data.auth !== 'none' && !session.data.authenticated) {
			window.location.replace('../?page=login');
			return;
		}
		const config = await get('/api/config');
		if (config.status === 401) {
			window.location.replace('../?page=login');
			return;
		}
		if (config.status === 200 && !entry.hasAccount(config.data)) {
			window.location.replace('../?page=accounts');
			return;
		}
		document.getElementById('rc-pwa').hidden = false;
	})();
})();
