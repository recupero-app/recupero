// A settings page with the forms of a page spec of configui.js, as
// markdown-pages.js renders them, bound like in the browser.
'use strict';
const { Element } = require('./dom.js');
const { loadUi, fileOf, memoryStorage, settle } = require('./ui.js');

function formOf(document, section) {
	const form = new Element('form');
	form.setAttribute('data-mdp-form', '');
	section.fields.forEach((f) => {
		const input = document.createElement('input');
		input.setAttribute('name', f.name);
		input.setAttribute('type', f.type === 'bool' ? 'checkbox' : 'text');
		input.setAttribute('id', 'field-' + f.name);
		form.appendChild(input);
	});
	const submit = document.createElement('button');
	submit.setAttribute('type', 'submit');
	form.appendChild(submit);
	return form;
}

/* Renders the page `page` for a saved `instance`; `routes` and `storage` as
   in loadUi. */
async function openForms(page, instance, options) {
	const opts = Object.assign({ routes: {}, storage: memoryStorage() }, options);
	const ui = await loadUi({
		page: page,
		storage: opts.storage,
		files: ['configui.js'],
		routes: Object.assign({ 'GET /api/config': fileOf(instance) }, opts.routes),
	});
	const { document, RC } = ui;
	const main = document.createElement('main');
	main.setAttribute('id', 'main');
	main.appendChild(document.createElement('h1'));
	const forms = RC.configui.specs[page].map((section, i) => {
		const form = formOf(document, section);
		const holder = document.createElement('div');
		holder.setAttribute('data-rc-list', String(i));
		main.append(holder, form);
		return { section: section, form: form, holder: holder };
	});
	document.appendChild(main);
	document.fire('mdp:rendered', { detail: { region: 'main' } });
	await settle();

	const input = (i, name) => forms[i].form.querySelector('[name="' + name + '"]');
	return Object.assign(ui, {
		main: main,
		input: input,
		/* Types a value and leaves the field, as a browser reports it. */
		type(i, name, value) {
			const el = input(i, name);
			el.value = value;
			forms[i].form.fire('change', { target: el });
		},
		submit: (i) => forms[i].form.fire('mdp:form-submit'),
		rows: (i) => forms[i].holder.querySelectorAll('tr'),
		/* Clicks the button `text` in row `row` of the list of form `i`. */
		act(i, row, text) {
			forms[i].holder
				.querySelectorAll('tr')
				[row].querySelectorAll('button')
				.find((b) => b.textContent === text)
				.click();
		},
	});
}

module.exports = { openForms };
