'use strict';
const test = require('node:test');
const assert = require('node:assert');
const { loadUi } = require('./helpers/ui.js');

const instance = {
	accounts: [{ id: 'home' }],
	task_sources: [{ id: 'tasks', account: 'home' }],
	calendars: [{ id: 'own', account: 'home' }],
	planning: {
		contexts: [{ id: 'work', calendars: ['own'], task_lists: ['tasks'], rhythm: 'short' }],
		categories: [{ name: 'deep', rhythm: 'short' }],
		rhythms: [{ id: 'short' }],
	},
};

test('what still refers to an entry is named before it is removed', async () => {
	const { RC } = await loadUi({ files: ['configui.js'] });
	const usedBy = (list, id) => RC.configui.usedBy(list, { id: id }, instance);
	assert.deepStrictEqual(usedBy('accounts', 'home'), ['tasks', 'own']);
	assert.deepStrictEqual(usedBy('task_sources', 'tasks'), ['work']);
	assert.deepStrictEqual(usedBy('calendars', 'own'), ['work']);
	assert.deepStrictEqual(usedBy('planning.rhythms', 'short'), ['work', 'deep']);
	assert.deepStrictEqual(usedBy('accounts', 'other'), []);
});
