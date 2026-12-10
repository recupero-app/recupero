/* Runs right after markdown-pages.js, before anything is rendered. Not
   inline, because the Content Security Policy allows scripts from this site
   only. */
(function () {
	'use strict';
	if (window.MarkdownPages) {
		// The Markdown is wrapped for readable diffs; a line break is not a <br>.
		window.MarkdownPages.showdownOptions.simpleLineBreaks = false;
	}
})();
