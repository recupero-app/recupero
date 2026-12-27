// What the classic scripts share and the DOM types do not know, for the type
// check only; nothing here reaches the page.
interface Window {
	/** The scripts' shared namespace, assets/api.js. */
	RC: any;
	/** assets/entry.js */
	RecuperoEntry: any;
	/** assets/setup.js */
	RecuperoLanguages: string[];
	/** The service worker's parts that its test reads, pwa/sw.js. */
	RecuperoShell: any;
	/** markdown-pages.js */
	MarkdownPages: any;
	// pwa/sw.js, where `self` is the service worker.
	skipWaiting(): Promise<void>;
	clients: any;
	registration: any;
}

interface DocumentEventMap {
	'mdp:rendered': CustomEvent<{ region: string }>;
}

declare namespace Intl {
	// Not in every engine yet, so the script asks for both.
	interface Locale {
		getWeekInfo?(): { firstDay: number };
		weekInfo?: { firstDay: number };
	}
}
