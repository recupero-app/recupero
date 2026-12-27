/* Runs right after markdown-pages.js, before anything is rendered. Not
   inline, because the Content Security Policy allows scripts from this site
   only. */
(function () {
	'use strict';
	// The languages of the UI, the default first. Each has its
	// assets/i18n/<tag>.json and may have its own Markdown files.
	window.RecuperoLanguages = ['en'];
	if (window.MarkdownPages) {
		if (window.RecuperoLanguages.length > 1) {
			// Stored choice, then the browser's languages, then the default:
			// the same rules as for the texts of the scripts (api.js).
			window.MarkdownPages.languages = window.RecuperoLanguages;
			window.MarkdownPages.rememberLanguage = true;
			window.MarkdownPages.detectLanguage = true;
		}
		// The Markdown is wrapped for readable diffs; a line break is not a <br>.
		window.MarkdownPages.showdownOptions.simpleLineBreaks = false;
	}
})();
