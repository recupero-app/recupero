/* Recupero task area: registers the service worker (sw.js), which keeps
   the app shell for when the network is gone. It never keeps answers of
   /api: tasks are read and changed online only. */
(function () {
	'use strict';
	if ('serviceWorker' in navigator && window.isSecureContext) {
		navigator.serviceWorker.register('sw.js', { scope: './' }).catch(() => {});
	}
})();
