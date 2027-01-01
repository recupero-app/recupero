// Checks the layout of the configuration UI in Chromium, Firefox and WebKit: the page
// menu is a vertical list inside the sidebar and does not run into the
// content; on narrow screens nothing is wider than the window; the help button
// of every page opens and closes its hints. Runs against a running
// recupero-web without a login (RECUPERO_WEB_AUTH=none):
//
//   npx playwright install chromium firefox webkit
//   RC_WEB_URL=http://127.0.0.1:8082/ npm run test:layout
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { chromium, firefox, webkit } from 'playwright';

const url = process.env.RC_WEB_URL;
if (!url) throw new Error('RC_WEB_URL is not set: the address of a running recupero-web');
const ENGINES = [
	['chromium', chromium],
	['firefox', firefox],
	['webkit', webkit],
];
const menu = JSON.parse(readFileSync(new URL('../site/menu.json', import.meta.url), 'utf8')).main;

// Boxes of the sidebar, the content and every menu item, once the menu is
// filled from menu.json.
async function measure(page, width) {
	await page.setViewportSize({ width, height: 900 });
	await page.goto(url);
	await page
		.locator('nav.mdp-menu-main li')
		.nth(menu.length - 1)
		.waitFor();
	return page.evaluate(() => {
		const box = (el) => {
			const r = el.getBoundingClientRect();
			return { left: r.left, right: r.right, top: r.top, bottom: r.bottom };
		};
		return {
			sidebar: box(document.getElementById('sidebar')),
			content: box(document.querySelector('.rc-content')),
			items: [...document.querySelectorAll('nav.mdp-menu-main > ul > li')].map(box),
			scrollWidth: document.documentElement.scrollWidth,
			innerWidth: window.innerWidth,
		};
	});
}

for (const [name, browserType] of ENGINES) {
	test(`${name}: page menu`, async (t) => {
		const browser = await browserType.launch();
		t.after(() => browser.close());
		const page = await browser.newPage();

		for (const width of [2000, 1280, 800]) {
			const m = await measure(page, width);
			assert.equal(m.items.length, menu.length, `${width}px: menu items`);
			m.items.forEach((item, i) => {
				const at = `${width}px, item ${i} (${menu[i].title})`;
				assert.ok(item.left >= m.sidebar.left - 1 && item.right <= m.sidebar.right + 1, `${at} inside the sidebar`);
				assert.ok(item.right <= m.content.left + 1, `${at} left of the content`);
				if (i > 0) {
					const prev = m.items[i - 1];
					assert.ok(item.top >= prev.bottom - 1, `${at} below the one before`);
					assert.ok(Math.abs(item.left - prev.left) <= 1, `${at} aligned with the one before`);
				}
			});
			assert.ok(m.scrollWidth <= m.innerWidth, `${width}px: no horizontal scrolling`);
		}

		// Narrow: the sidebar sits above the content, the menu wraps.
		for (const width of [600, 375]) {
			const m = await measure(page, width);
			assert.equal(m.items.length, menu.length, `${width}px: menu items`);
			m.items.forEach((item, i) => {
				assert.ok(
					item.left >= m.sidebar.left - 1 && item.right <= m.sidebar.right + 1,
					`${width}px, item ${i} inside the sidebar`,
				);
				assert.ok(item.bottom <= m.content.top + 1, `${width}px, item ${i} above the content`);
			});
			assert.ok(m.scrollWidth <= m.innerWidth, `${width}px: no horizontal scrolling`);
		}
	});
}

// The help of every page: a "?" button next to the heading that opens and
// closes its hints, by mouse and keyboard, and nothing is loaded from
// anywhere but the UI itself.
for (const [name, browserType] of ENGINES) {
	test(`${name}: help on every page`, async (t) => {
		const browser = await browserType.launch();
		t.after(() => browser.close());
		const page = await browser.newPage();
		const origin = new URL(url).origin;
		const foreign = [];
		page.on('request', (request) => {
			if (new URL(request.url()).origin !== origin) foreign.push(request.url());
		});

		for (const item of menu) {
			const at = item.title;
			await page.goto(item.page ? `${url}?page=${item.page}` : url);
			const toggle = page.locator('h1 + button.rc-help-toggle');
			await toggle.waitFor();
			const box = page.locator('#' + (await toggle.getAttribute('aria-controls')));
			assert.equal(await toggle.getAttribute('aria-expanded'), 'false', `${at}: closed at first`);
			assert.ok(await box.isHidden(), `${at}: hints hidden at first`);
			assert.ok((await toggle.getAttribute('aria-label')).length > 0, `${at}: button has a name`);

			await toggle.click();
			assert.equal(await toggle.getAttribute('aria-expanded'), 'true', `${at}: open after a click`);
			assert.ok(await box.isVisible(), `${at}: hints shown`);
			assert.ok((await box.locator('li').count()) >= 2, `${at}: hints listed`);
			const link = box.locator('a');
			assert.match(
				await link.getAttribute('href'),
				/^https:\/\/recupero-app\.github\.io\/docs\//,
				`${at}: link into the docs`,
			);
			assert.equal(await link.getAttribute('target'), '_blank', `${at}: docs open apart`);

			await link.focus();
			await page.keyboard.press('Escape');
			assert.ok(await box.isHidden(), `${at}: Escape closes`);
			assert.ok(await toggle.evaluate((el) => el === document.activeElement), `${at}: focus back on the button`);

			await page.keyboard.press('Enter');
			assert.ok(await box.isVisible(), `${at}: Enter opens`);
			await page.keyboard.press('Space');
			assert.ok(await box.isHidden(), `${at}: Space closes`);
		}
		assert.deepEqual(foreign, [], 'requests to other sites');
	});
}

// The versions of the UI and the worker: inside the sidebar, below the last
// menu item, left of the content on wide screens and above it on narrow
// ones. The UI of these tests runs without a worker, so the worker's
// version is unknown.
for (const [name, browserType] of ENGINES) {
	test(`${name}: versions below the menu`, async (t) => {
		const browser = await browserType.launch();
		t.after(() => browser.close());
		const page = await browser.newPage();

		for (const width of [2000, 1280, 800, 600, 375]) {
			await page.setViewportSize({ width, height: 900 });
			await page.goto(url);
			const version = page.locator('#sidebar #rc-version');
			await version.waitFor();
			const m = await page.evaluate(() => {
				const box = (el) => el.getBoundingClientRect().toJSON();
				const items = document.querySelectorAll('nav.mdp-menu-main > ul > li');
				return {
					sidebar: box(document.getElementById('sidebar')),
					content: box(document.querySelector('.rc-content')),
					last: box(items[items.length - 1]),
					version: box(document.getElementById('rc-version')),
					// biome-ignore lint/performance/useDomNodeTextContent: the text as it is shown, with its line breaks.
					text: document.getElementById('rc-version').innerText,
					scrollWidth: document.documentElement.scrollWidth,
					innerWidth: window.innerWidth,
				};
			});
			const at = `${width}px`;
			assert.match(m.text, /Web: \S/, `${at}: web version`);
			assert.match(m.text, /Worker: unknown/, `${at}: worker unknown`);
			assert.ok(m.version.top >= m.last.bottom - 1, `${at}: below the menu`);
			assert.ok(
				m.version.left >= m.sidebar.left - 1 && m.version.right <= m.sidebar.right + 1,
				`${at}: inside the sidebar`,
			);
			if (width > 768) assert.ok(m.version.right <= m.content.left + 1, `${at}: left of the content`);
			else assert.ok(m.version.bottom <= m.content.top + 1, `${at}: above the content`);
			assert.ok(m.scrollWidth <= m.innerWidth, `${at}: no horizontal scrolling`);
		}
	});
}

// Contexts: the working hours are a table with a head; a second time window
// of a day gets a row of its own, so all from and to pickers line up; on a
// narrow screen nothing is wider than the window.
for (const [name, browserType] of ENGINES) {
	test(`${name}: working hours line up`, async (t) => {
		const browser = await browserType.launch();
		t.after(() => browser.close());
		const page = await browser.newPage();

		for (const width of [1280, 375]) {
			await page.setViewportSize({ width, height: 900 });
			await page.goto(`${url}?page=contexts`);
			const table = page.locator('table.rc-hours-table');
			await table.waitFor();
			const days = table.locator('tbody.rc-day');
			assert.equal(await days.count(), 7, `${width}px: a row group per weekday`);
			assert.equal(await table.locator('thead th[scope=col]').count(), 6, `${width}px: a head per column`);

			await days.nth(0).locator('.rc-day-add').click();
			await days.nth(0).locator('.rc-day-add').click();
			await days.nth(1).locator('.rc-day-add').click();
			const boxes = await page.evaluate(() =>
				[...document.querySelectorAll('tbody.rc-day input[type=time]')].map((el) => {
					const r = el.getBoundingClientRect();
					return { left: r.left, top: r.top, label: el.getAttribute('aria-label') };
				}),
			);
			assert.equal(boxes.length, 6, `${width}px: two windows on Monday, one on Tuesday`);
			const froms = boxes.filter((_b, i) => i % 2 === 0);
			const tos = boxes.filter((_b, i) => i % 2 === 1);
			froms.forEach((b) => assert.ok(Math.abs(b.left - froms[0].left) <= 1, `${width}px: ${b.label} lines up`));
			tos.forEach((b) => assert.ok(Math.abs(b.left - tos[0].left) <= 1, `${width}px: ${b.label} lines up`));
			assert.ok(froms[1].top > froms[0].top + 10, `${width}px: the second window is on a row of its own`);
			boxes.forEach((b) => assert.ok(b.label.length > 0, `${width}px: picker has a name`));
			const m = await page.evaluate(() => ({
				scrollWidth: document.documentElement.scrollWidth,
				innerWidth: window.innerWidth,
			}));
			assert.ok(m.scrollWidth <= m.innerWidth, `${width}px: no horizontal scrolling`);
		}
	});
}

// Contexts: a preset fills all days by keyboard, and "+1 h" at the end
// makes every day an hour longer.
for (const [name, browserType] of ENGINES) {
	test(`${name}: working-hours presets`, async (t) => {
		const browser = await browserType.launch();
		t.after(() => browser.close());
		const page = await browser.newPage();
		await page.goto(`${url}?page=contexts`);
		const preset = page.getByLabel('Preset', { exact: true });
		await preset.waitFor();

		await preset.selectOption({ index: 0 });
		await preset.focus();
		await page.keyboard.press('Tab');
		await page.keyboard.press('Enter');
		await page.getByRole('button', { name: 'End all days 1 hour later' }).click();

		const values = await page
			.locator('tbody.rc-day input[type=hidden]')
			.evaluateAll((els) => els.map((el) => el.value));
		assert.deepEqual(
			values,
			['09:00-18:00', '09:00-18:00', '09:00-18:00', '09:00-18:00', '09:00-18:00', '', ''],
			'Mon–Fri 09:00–17:00, then an hour longer',
		);
		assert.match(await page.locator('.rc-hours-said').textContent(), /\S/, 'the change is announced');
	});
}

// Contexts: the first context is the default by itself; marking another one
// says where the default is and moves it only when asked to, by keyboard.
// Works with or without contexts in the configuration; nothing is saved.
for (const [name, browserType] of ENGINES) {
	test(`${name}: number limits and time zones`, async (t) => {
		const browser = await browserType.launch();
		t.after(() => browser.close());
		const page = await browser.newPage();
		await page.goto(`${url}?page=planning`);
		const horizon = page.locator('input[name=horizon_days]');
		await horizon.and(page.locator('[max]')).waitFor();
		assert.deepEqual(await horizon.evaluate((i) => [i.type, i.min, i.max, i.step, i.inputMode]), [
			'number',
			'1',
			'90',
			'1',
			'numeric',
		]);
		// The list form below carries its own limits.
		assert.equal(await page.locator('input[name=work_minutes]').getAttribute('max'), '480');

		await page.goto(`${url}?page=sync`);
		const zone = page.locator('input[name=time_zone]');
		await zone.and(page.locator('[list]')).waitFor();
		assert.ok(
			await zone.evaluate((i) => [...i.list.options].some((o) => o.value === 'Europe/Berlin')),
			'time zones to pick from',
		);
	});

	test(`${name}: checkbox names, hour errors and status messages`, async (t) => {
		const browser = await browserType.launch();
		t.after(() => browser.close());
		const page = await browser.newPage();
		await page.goto(`${url}?page=travel`);
		await page.getByRole('checkbox', { name: 'Plan travel time', exact: true }).waitFor();
		assert.equal(await page.locator('main form fieldset').count(), 0, 'no caption apart from its checkbox');
		assert.equal(await page.locator('#rc-live[role=status]').count(), 1, 'the live region is there before a message');

		await page.goto(`${url}?page=contexts`);
		await page.locator('table.rc-hours-table').waitFor();
		await page.locator('input[name=id]').fill('work');
		await page.locator('tbody.rc-day').first().locator('.rc-day-add').click();
		await page.locator('tbody.rc-day').first().locator('input[type=time]').nth(1).fill('08:00');
		await page.getByRole('button', { name: 'Apply context' }).click();
		const invalid = page.locator('tbody.rc-day input[type=time][aria-invalid=true]');
		await invalid.first().waitFor();
		const note = await invalid.first().getAttribute('aria-describedby');
		assert.ok((await page.locator(`#${note}`).textContent()).trim(), 'the field is described by the error');
	});

	test(`${name}: list tables have a head and headings keep their order`, async (t) => {
		const browser = await browserType.launch();
		t.after(() => browser.close());
		const page = await browser.newPage({ serviceWorkers: 'block' });
		await page.route('**/api/backups', (route) =>
			route.fulfill({ json: [{ name: 'instance.json.1.backup', created: '2026-12-01T10:00:00Z' }] }),
		);
		await page.route('**/api/backups/*', (route) => route.fulfill({ json: { text: '{}' } }));
		await page.goto(`${url}?page=history`);
		const table = page.locator('main table.rc-list');
		await table.waitFor();
		assert.deepEqual(await table.locator('thead th[scope=col]').allTextContents(), ['Saved', 'File', 'Actions']);
		assert.equal(await table.locator('tbody th[scope=row]').count(), 1);
		assert.match(
			await table.getByRole('button', { name: 'Show' }).getAttribute('aria-label'),
			/^Show backup: .+\d$/,
			'the name says which backup',
		);
		await table.getByRole('button', { name: 'Show' }).click();
		await page.locator('main pre.rc-diff').waitFor();
		assert.deepEqual(await page.locator('main :is(h1, h2, h3)').evaluateAll((all) => all.map((h) => h.tagName)), [
			'H1',
			'H2',
		]);
	});

	test(`${name}: the default context`, async (t) => {
		const browser = await browserType.launch();
		t.after(() => browser.close());
		const page = await browser.newPage();
		await page.goto(`${url}?page=contexts`);
		await page.locator('table.rc-hours-table').waitFor();
		const box = page.locator('input[name=default_context]');
		const apply = page.getByRole('button', { name: 'Apply context' });
		const rows = () =>
			page
				.locator('table.rc-list tbody tr')
				.evaluateAll((trs) => trs.map((r) => [r.cells[0].textContent, r.cells[1].textContent]));

		// Remove what is there; then the new first context is the default.
		page.on('dialog', (dialog) => dialog.accept());
		for (const id of (await rows()).map(([id]) => id))
			await page.getByRole('button', { name: `Remove: ${id}` }).click();
		assert.ok(await box.isChecked(), 'the first context is the default by itself');
		await page.locator('input[name=id]').fill('first');
		await apply.click();

		await page.locator('input[name=id]').fill('second');
		assert.ok(!(await box.isChecked()), 'the second is not');
		await box.check();
		assert.match(await page.locator('.rc-move-note').textContent(), /Default is active in first/);
		await page.getByRole('button', { name: 'Make this context the default' }).focus();
		await page.keyboard.press('Enter');
		assert.ok(await box.evaluate((el) => el === document.activeElement), 'focus back on the checkbox');
		await apply.click();

		assert.deepEqual(
			await rows(),
			[
				['first', ''],
				['second', 'yes'],
			],
			'the default moved',
		);
	});
}

// Contexts, advanced options: calendars and task lists offer what is set up,
// or say where to set it up; an empty rhythm offers the templates.
for (const [name, browserType] of ENGINES) {
	test(`${name}: advanced context options`, async (t) => {
		const browser = await browserType.launch();
		t.after(() => browser.close());
		const page = await browser.newPage();
		await page.goto(`${url}?page=contexts`);
		await page.locator('table.rc-hours-table').waitFor();
		await page.locator('details.rc-advanced > summary').click();

		for (const field of ['calendars', 'task_lists']) {
			const box = page.locator(`[data-rc-choices="${field}"]`);
			const offered = await box.locator('input[type=checkbox]').count();
			const hint = await box.locator('small').count();
			assert.ok(offered > 0 !== hint > 0, `${field}: a list to tick or a hint`);
		}

		const rhythm = page.locator('input[name=rhythm]');
		await page.locator('[data-rc-rhythm]').getByRole('button', { name: '50/10' }).click();
		assert.match(await rhythm.inputValue(), /^50-10/);
		assert.ok(await rhythm.evaluate((el) => el === document.activeElement), 'focus on the rhythm field');
		assert.match(await page.locator('[data-rc-rhythm]').textContent(), /when you apply this context|Rhythms set up/);
		assert.equal(
			await page.getByRole('link', { name: 'Create a rhythm of your own on the Planning page' }).count(),
			0,
			'no offer once a rhythm is named',
		);
	});
}

// The task area: the UI under test has nothing saved, so a visit that starts
// in the task area goes to the Status page; the sidebar links back.
for (const [name, browserType] of ENGINES) {
	test(`${name}: task area before the setup`, async (t) => {
		const browser = await browserType.launch();
		t.after(() => browser.close());
		const page = await browser.newPage();

		await page.goto(new URL('pwa/', url).href);
		await page.waitForURL((at) => at.pathname === '/');
		await page.locator('ol.rc-steps li').nth(3).waitFor();
		const link = page.locator('#sidebar a.rc-switch');
		await link.waitFor();

		assert.equal(new URL(await link.evaluate((a) => a.href)).pathname, '/pwa/');
	});
}

// The task area with a complete setup and two to-dos. The answers of /api/config
// and /api/tasks are made up here, as the UI under test has no worker; a
// save is caught before it would reach one. Service workers are off, so
// that every request is seen.
const CONFIG = {
	schema_version: 3,
	exists: true,
	hash: 'h1',
	text: '{}',
	error: null,
	instance: {
		schema_version: 3,
		timezone: 'UTC',
		accounts: [{ id: 'home' }],
		task_sources: [{ id: 'todos' }],
		calendars: [{ id: 'main', role: 'target' }],
		planning: { contexts: [{ id: 'work' }, { id: 'home' }], rhythms: [{ id: 'pomodoro' }] },
	},
};
const EFFECTIVE = {
	excluded: false,
	estimate_minutes: 120,
	estimate_source: 'estimated-duration',
	context: 'work',
	split: true,
	min_part_minutes: 30,
	travel_before_minutes: 0,
	travel_after_minutes: 0,
};
const TASKS = [
	{
		uid: 'write@1',
		source: 'todos',
		title: 'Write the quarterly report with a rather long title that has to wrap on a phone',
		etag: '"v1"',
		due: '2026-12-20',
		priority: 1,
		estimate_minutes: 120,
		categories: ['Work'],
		controls: { context: 'work', min_part_minutes: 30 },
		effective: EFFECTIVE,
		warnings: [],
	},
	{
		uid: 'plants@1',
		source: 'todos',
		title: 'Water the plants',
		etag: '"p1"',
		categories: [],
		controls: {},
		effective: EFFECTIVE,
		warnings: ['X-RECUPERO-RHYTHM: unknown rhythm "tea"'],
	},
];

async function taskPage(browserType, answerPut, tasks = TASKS) {
	const browser = await browserType.launch();
	const context = await browser.newContext({ serviceWorkers: 'block' });
	const page = await context.newPage();
	const puts = [];
	await page.route('**/api/config', (route) => route.fulfill({ json: CONFIG }));
	await page.route('**/api/tasks', (route) => route.fulfill({ json: { tasks } }));
	await page.route('**/api/tasks/*/controls', (route) => {
		const request = route.request();
		puts.push({
			method: request.method(),
			url: request.url(),
			ifMatch: request.headers()['if-match'],
			body: request.postDataJSON(),
		});
		return answerPut(route, request);
	});
	await page.goto(new URL('pwa/', url).href);
	await page.locator('details.rc-task').nth(1).waitFor();
	return { browser, page, puts };
}

for (const [name, browserType] of ENGINES) {
	test(`${name}: task list and controls`, async (t) => {
		const saved = Object.assign({}, TASKS[0], {
			etag: '"v2"',
			controls: { context: 'work', min_part_minutes: 45, split: 'always', estimate_minutes: 90 },
		});
		const { browser, page, puts } = await taskPage(browserType, (route) => route.fulfill({ json: saved }));
		t.after(() => browser.close());

		// The list: without blocks the soonest due first, a help button, the switch to Settings.
		const titles = await page.locator('details.rc-task .rc-task-title').allTextContents();
		assert.deepEqual(titles, [TASKS[0].title, TASKS[1].title]);
		assert.ok(await page.locator('h1 + button.rc-help-toggle').isVisible(), 'help next to the heading');
		assert.equal(new URL(await page.locator('#sidebar a.rc-switch').evaluate((a) => a.href)).pathname, '/');
		// One tag per control that is set, none for a to-do without any.
		const tags = (item) => item.locator('summary .rc-task-set').allTextContents();
		assert.deepEqual(await tags(page.locator('details.rc-task').nth(0)), ['context: work', 'shortest part: 30 min']);
		assert.deepEqual(await tags(page.locator('details.rc-task').nth(1)), []);

		// Open, every field has a name, nothing is wider than the window.
		const first = page.locator('details.rc-task').nth(0);
		await first.locator('summary').click();
		for (const width of [1280, 800, 375]) {
			await page.setViewportSize({ width, height: 900 });
			const m = await page.evaluate(() => ({
				scrollWidth: document.documentElement.scrollWidth,
				innerWidth: window.innerWidth,
				unnamed: [...document.querySelectorAll('details.rc-task[open] input, details.rc-task[open] select')].filter(
					(el) => !el.labels?.length && !el.getAttribute('aria-label'),
				).length,
				outside: [...document.querySelectorAll('details.rc-task[open] input, details.rc-task[open] select')].filter(
					(el) =>
						el.getBoundingClientRect().right >
						document.querySelector('details.rc-task[open]').getBoundingClientRect().right + 1,
				).length,
				tagsOutside: [...document.querySelectorAll('details.rc-task .rc-task-set')].filter(
					(el) => el.getBoundingClientRect().right > el.closest('details').getBoundingClientRect().right + 1,
				).length,
			}));
			assert.ok(m.scrollWidth <= m.innerWidth, `${width}px: no horizontal scrolling`);
			assert.equal(m.unnamed, 0, `${width}px: every field has a name`);
			assert.equal(m.outside, 0, `${width}px: fields inside the to-do`);
			assert.equal(m.tagsOutside, 0, `${width}px: tags wrap inside the to-do`);
		}
		assert.equal(await first.getByLabel('Shortest part').inputValue(), '30 min');
		const described = await first
			.getByLabel('Shortest part')
			.evaluate((i) => document.getElementById(i.getAttribute('aria-describedby')).textContent);
		assert.match(described, /^e\.g\. 30 min, 1 h 30 min or PT1H30M · /, 'the format is visible');
		assert.match(await first.locator('.rc-task-fields').textContent(), /Not set \(now: work\)/);
		assert.equal(await first.getByLabel('Estimate', { exact: true }).inputValue(), '');
		assert.match(
			await first.locator('.rc-task-fields').textContent(),
			/Applies now: 2 h \(from the estimate in the to-do app\)/,
		);

		// Editing writes nothing; a wrong value is refused here.
		await first.getByLabel('Splitting').selectOption('always');
		await first.getByLabel('Shortest part').fill('soon');
		await page.waitForTimeout(300);
		assert.equal(puts.length, 0, 'nothing written while editing');
		assert.match(await first.locator('.rc-task-out').textContent(), /Not saved yet/);
		await first.getByRole('button', { name: 'Save' }).click();
		assert.equal(await first.getByLabel('Shortest part').getAttribute('aria-invalid'), 'true');
		assert.equal(puts.length, 0, 'an invalid value is not sent');

		// Save: only what changed, with the ETag the list gave.
		await first.getByLabel('Shortest part').fill('PT45M');
		await first.getByLabel('Estimate', { exact: true }).fill('1 h 30 min');
		await first.getByRole('button', { name: 'Save' }).click();
		const again = page.locator('details.rc-task').nth(0);
		await again.locator('.rc-task-out .rc-ok').waitFor();
		assert.equal(puts.length, 1);
		assert.equal(puts[0].method, 'PUT');
		assert.equal(new URL(puts[0].url).pathname, '/api/tasks/write%401/controls');
		assert.equal(puts[0].ifMatch, '"v1"');
		assert.deepEqual(puts[0].body, { estimate_minutes: 90, split: 'always', min_part_minutes: 45 });
		assert.equal(await again.getByLabel('Estimate', { exact: true }).inputValue(), '1 h 30 min');
		assert.equal(await again.getByLabel('Shortest part').inputValue(), '45 min');
		assert.deepEqual(await tags(again), [
			'estimate: 1 h 30 min',
			'context: work',
			'always split',
			'shortest part: 45 min',
		]);

		// The filter keeps what is not saved yet.
		const second = page.locator('details.rc-task[data-uid="plants@1"]');
		await second.locator('summary').click();
		await second.getByLabel('Travel time each way').fill('20 min');
		await page.getByLabel('Filter').fill('plants');
		assert.equal(await page.locator('details.rc-task:visible').count(), 1);
		await page.getByLabel('Filter').fill('report');
		assert.equal(await second.isVisible(), false);
		await page.getByLabel('Filter').fill('');
		assert.ok(await second.evaluate((el) => el.open), 'still open after filtering');
		assert.equal(
			await page.locator('details.rc-task[data-uid="plants@1"]').getByLabel('Travel time each way').inputValue(),
			'20 min',
		);
		assert.match(
			await page.locator('details.rc-task[data-uid="plants@1"] .rc-task-warnings').textContent(),
			/unknown rhythm/,
		);
		assert.equal(puts.length, 1, 'still only the one save');
	});
}

// Subtasks (RELATED-TO) stand below their to-do; the filter shows a
// matching subtask with its parent.
const FAMILY = [
	{
		uid: 'buy@1',
		parent: 'shed@1',
		source: 'todos',
		title: 'Buy paint',
		etag: '"b1"',
		due: '2026-12-18',
		categories: [],
		controls: {},
		effective: EFFECTIVE,
		warnings: [],
	},
	{
		uid: 'shed@1',
		source: 'todos',
		title: 'Paint the shed',
		etag: '"s1"',
		due: '2026-12-30',
		categories: ['Home'],
		controls: {},
		effective: EFFECTIVE,
		warnings: [],
	},
	{
		uid: 'sand@1',
		parent: 'shed@1',
		source: 'todos',
		title: 'Sand the walls',
		etag: '"w1"',
		categories: [],
		controls: {},
		effective: EFFECTIVE,
		warnings: [],
	},
	{
		uid: 'paper@1',
		parent: 'sand@1',
		source: 'todos',
		title: 'Get sandpaper',
		etag: '"g1"',
		categories: [],
		controls: {},
		effective: EFFECTIVE,
		warnings: [],
	},
	TASKS[1],
];

for (const [name, browserType] of ENGINES) {
	test(`${name}: subtasks under their to-do`, async (t) => {
		const { browser, page } = await taskPage(browserType, (route) => route.abort(), FAMILY);
		t.after(() => browser.close());
		// Each to-do's uid, with its subtasks' in brackets; "~" marks one
		// shown only for a subtask.
		const tree = () =>
			page.locator('.rc-task-list').evaluate((list) => {
				const walk = (box) =>
					[...box.children]
						.filter((child) => child.checkVisibility())
						.map((child) => {
							const item = child.matches('details.rc-task') ? child : child.querySelector(':scope > details.rc-task');
							const kids = child.querySelector(':scope > .rc-task-children');
							const below = kids ? walk(kids) : '';
							return (
								(item.classList.contains('rc-task-context') ? '~' : '') +
								item.dataset.uid +
								(below ? '[' + below + ']' : '')
							);
						})
						.join(' ');
				return walk(list);
			});

		assert.equal(await tree(), 'shed@1[buy@1 sand@1[paper@1]] plants@1');
		assert.equal(
			await page.getByRole('group', { name: 'Subtasks of Paint the shed' }).locator('details.rc-task:visible').count(),
			3,
		);
		const indent = await page
			.locator('details.rc-task[data-uid="paper@1"]')
			.evaluate(
				(el) =>
					el.getBoundingClientRect().left -
					document.querySelector('details.rc-task[data-uid="shed@1"]').getBoundingClientRect().left,
			);
		assert.ok(indent > 20, `a subtask's subtask is indented (${indent}px)`);

		await page.getByLabel('Filter').fill('sandpaper');
		assert.equal(await tree(), '~shed@1[~sand@1[paper@1]]');
		assert.match(await page.locator('.rc-task-count').textContent(), /^1 of 5/);
		await page.getByLabel('Filter').fill('home');
		assert.equal(await tree(), 'shed@1');

		await page.getByLabel('Filter').fill('');
		await page.setViewportSize({ width: 375, height: 900 });
		await page.locator('details.rc-task[data-uid="paper@1"] summary').click();
		const m = await page.evaluate(() => ({
			scrollWidth: document.documentElement.scrollWidth,
			innerWidth: window.innerWidth,
		}));
		assert.ok(m.scrollWidth <= m.innerWidth, '375px: no horizontal scrolling with an open subtask');
	});
}

// What a screen reader and a keyboard get from the task area: every button
// has a name of its own, headings start at the page's, an invalid field is
// described by its error and focused, and a save keeps the focus.
const WITH_BLOCKS = [
	Object.assign({}, TASKS[0], {
		blocks: [
			{ uid: 'k1', start: '2099-01-05T09:00:00Z', end: '2099-01-05T10:00:00Z' },
			{ uid: 'k2', start: '2099-01-06T09:00:00Z', end: '2099-01-06T10:00:00Z' },
		],
	}),
	TASKS[1],
];

for (const [name, browserType] of ENGINES) {
	test(`${name}: task area names, errors and focus`, async (t) => {
		const saved = Object.assign({}, WITH_BLOCKS[0], { etag: '"v2"', controls: { min_part_minutes: 45 } });
		const { browser, page } = await taskPage(browserType, (route) => route.fulfill({ json: saved }), WITH_BLOCKS);
		t.after(() => browser.close());
		assert.equal(await page.title(), 'To-dos | Recupero');
		const levels = await page.evaluate(() =>
			[...document.querySelectorAll('main h1, main h2, main h3')].map((h) => Number(h.tagName[1])),
		);
		assert.ok(
			levels[0] === 1 && levels.every((level, i) => !i || level <= levels[i - 1] + 1),
			`heading order: ${levels}`,
		);

		for (const summary of await page.locator('details.rc-task > summary').all()) await summary.click();
		const names = await page
			.locator('details.rc-task button')
			.evaluateAll((all) => all.map((b) => b.getAttribute('aria-label') || b.textContent));
		assert.equal(new Set(names).size, names.length, `button names: ${names.join(' | ')}`);

		const first = page.locator('details.rc-task[data-uid="write@1"]');
		const shortest = first.getByLabel('Shortest part');
		const hint = await shortest.getAttribute('aria-describedby');
		await shortest.fill('soon');
		await first.getByRole('button', { name: /^Save:/ }).press('Enter');
		assert.ok(await shortest.evaluate((el) => el === document.activeElement), 'the invalid field has the focus');
		const described = await shortest.evaluate((el) =>
			el
				.getAttribute('aria-describedby')
				.split(' ')
				.map((id) => document.getElementById(id).textContent),
		);
		assert.equal(described.length, hint.split(' ').length + 1);
		assert.notEqual(described.at(-1), '');

		await shortest.fill('45 min');
		await first.getByRole('button', { name: /^Save:/ }).press('Enter');
		await first.locator('.rc-task-out .rc-msg').getByText('Saved').waitFor();
		assert.match(await page.evaluate(() => document.activeElement.getAttribute('aria-label')), /^Save:/);
		await first.getByRole('button', { name: /^Undo changes:/ }).press('Enter');
		assert.match(await page.evaluate(() => document.activeElement.getAttribute('aria-label')), /^Undo changes:/);
	});
}

// Installing: the manifest's icons and the apple-touch-icon are served as
// PNGs of the sizes they claim.
for (const [name, browserType] of ENGINES) {
	test(`${name}: icons for installing`, async (t) => {
		const { browser, page } = await taskPage(browserType, (route) => route.abort());
		t.after(() => browser.close());

		const icons = await page.evaluate(async () => {
			const link = document.querySelector('link[rel=manifest]');
			const manifest = await (await fetch(link.href)).json();
			const srcs = manifest.icons.map((icon) => [new URL(icon.src, link.href).href, icon.sizes, icon.type]);
			srcs.push([document.querySelector('link[rel=apple-touch-icon]').href, '180x180', 'image/png']);
			return Promise.all(
				srcs
					.filter(([, , type]) => type === 'image/png')
					.map(async ([src, sizes]) => {
						const response = await fetch(src);
						const bitmap = await createImageBitmap(await response.blob());
						return [
							response.status,
							response.headers.get('content-type'),
							bitmap.width + 'x' + bitmap.height === sizes,
						];
					}),
			);
		});

		assert.equal(icons.length, 5);
		icons.forEach((icon) => assert.deepEqual(icon, [200, 'image/png', true]));
	});
}

// A to-do changed elsewhere: the save is refused, and the page offers to
// read the list again instead of overwriting.
for (const [name, browserType] of ENGINES) {
	test(`${name}: a stale to-do is not overwritten`, async (t) => {
		const { browser, page, puts } = await taskPage(browserType, (route) =>
			route.fulfill({ status: 409, json: { error: 'the to-do was changed meanwhile; read it again' } }),
		);
		t.after(() => browser.close());
		const first = page.locator('details.rc-task').nth(0);
		await first.locator('summary').click();

		await first.getByLabel('Planning').selectOption('true');
		await first.getByRole('button', { name: 'Save' }).click();
		const alert = first.getByRole('alert');
		await alert.waitFor();

		assert.match(await alert.textContent(), /changed elsewhere meanwhile/);
		assert.ok(await alert.getByRole('button', { name: 'Reload' }).isVisible());
		assert.equal(puts.length, 1);
		assert.deepEqual(puts[0].body, { exclude: true });
	});
}

// Rescheduling: each block of a to-do with Reschedule, and Reset progress
// for those that have begun. Both ask first and delete through the worker.
for (const [name, browserType] of ENGINES) {
	test(`${name}: reschedule a block and reset a to-do`, async (t) => {
		const hour = 3600 * 1000;
		const at = (h) => new Date(Date.now() + h * hour).toISOString();
		const blocks = [
			{ uid: 'recupero-past', start: at(-26), end: at(-25), fixed: false },
			{ uid: 'recupero-next', start: at(25), end: at(26), fixed: false },
		];
		const tasks = [Object.assign({}, TASKS[0], { blocks }), TASKS[1]];
		const { browser, page } = await taskPage(browserType, (route) => route.abort(), tasks);
		t.after(() => browser.close());
		const sent = [];
		await page.route('**/api/blocks/*', (route) => {
			sent.push([route.request().method(), new URL(route.request().url()).pathname]);
			return route.fulfill({ status: 204, body: '' });
		});
		await page.route('**/api/tasks/*/reset', (route) => {
			sent.push([route.request().method(), new URL(route.request().url()).pathname]);
			return route.fulfill({ json: { deleted: 1 } });
		});
		const first = page.locator('details.rc-task').nth(0);
		await first.locator('summary').click();
		const rows = first.locator('.rc-task-block');
		assert.equal(await rows.count(), 2);
		assert.match(await rows.nth(0).textContent(), /done/);
		assert.match(await rows.nth(1).textContent(), /planned/);
		assert.equal(
			await page.locator('details.rc-task').nth(1).locator('.rc-task-blocks').count(),
			0,
			'no blocks, no section',
		);
		for (const width of [800, 375]) {
			await page.setViewportSize({ width, height: 900 });
			const m = await page.evaluate(() => ({
				scrollWidth: document.documentElement.scrollWidth,
				innerWidth: window.innerWidth,
			}));
			assert.ok(m.scrollWidth <= m.innerWidth, `${width}px: no horizontal scrolling`);
		}

		// Declined: nothing is sent.
		page.once('dialog', (dialog) => dialog.dismiss());
		await rows.nth(1).getByRole('button', { name: 'Reschedule' }).click();
		await page.waitForTimeout(200);
		assert.equal(sent.length, 0);

		// Reschedule the upcoming block.
		page.once('dialog', (dialog) => dialog.accept());
		await rows.nth(1).getByRole('button', { name: 'Reschedule' }).click();
		let again = page.locator('details.rc-task').nth(0);
		await again.locator('.rc-task-out .rc-ok').waitFor();
		assert.deepEqual(sent, [['DELETE', '/api/blocks/recupero-next']]);
		assert.equal(await again.locator('.rc-task-block').count(), 1);

		// Reset progress deletes what has begun.
		page.once('dialog', (dialog) => dialog.accept());
		await again.getByRole('button', { name: 'Reset progress' }).click();
		again = page.locator('details.rc-task').nth(0);
		await again.locator('.rc-task-out .rc-ok').waitFor();
		assert.deepEqual(sent[1], ['POST', '/api/tasks/write%401/reset']);
		assert.match(await again.locator('.rc-task-out').textContent(), /1 block deleted/);
		assert.equal(await again.locator('.rc-task-blocks').count(), 0);
	});
}

// Offline: the service worker keeps the shell, so the task area opens and
// says that it is offline; it reads nothing from a kept copy.
for (const [name, browserType] of ENGINES) {
	test(`${name}: the task area opens offline`, async (t) => {
		const browser = await browserType.launch();
		t.after(() => browser.close());
		const context = await browser.newContext();
		const page = await context.newPage();
		await context.route('**/api/config', (route) => route.fulfill({ json: CONFIG }));
		await context.route('**/api/tasks', (route) => route.fulfill({ json: { tasks: TASKS } }));
		await page.goto(new URL('pwa/', url).href);
		await page.locator('details.rc-task').nth(1).waitFor();
		await page.evaluate(async () => {
			await navigator.serviceWorker.ready;
			// Installed: the shell is kept.
			const keys = await caches.keys();
			if (!keys.some((k) => k.startsWith('recupero-shell-'))) throw new Error('no shell cache');
		});
		const kept = await page.evaluate(async () =>
			Promise.all(
				['/pwa/', '/pwa/tasks.js', '/markdown-pages.js', '/assets/app.css', '/assets/icons/icon-192.png'].map(
					async (path) => Boolean(await caches.match(new URL(path, location.href).href)),
				),
			),
		);
		assert.deepEqual(kept, [true, true, true, true, true], 'page, scripts, styles and icons kept');
		// Firefox's offline emulation fails a navigation before the service
		// worker sees it, so reading the page offline is checked in Chromium.
		if (name === 'firefox') return;

		await context.setOffline(true);
		await page.reload();
		const message = page.locator('.rc-task-message .rc-msg');
		await message.waitFor();

		assert.match(await message.textContent(), /Offline/);
		assert.equal(await page.locator('details.rc-task').count(), 0, 'no to-dos from a kept copy');
		assert.ok(await page.locator('#sidebar nav a').first().isVisible(), 'the shell is there');
	});
}

// Notifications: the form has every field of its spec, writes nothing until
// switched on, then asks for server and topic and writes what was typed.
for (const [name, browserType] of ENGINES) {
	test(`${name}: notifications`, async (t) => {
		const browser = await browserType.launch();
		t.after(() => browser.close());
		const page = await browser.newPage();
		await page.goto(`${url}?page=notifications`);
		await page.locator('input[name=server_url]').waitFor();
		const fields = [
			'send_notifications',
			'server_url',
			'topic',
			'token_secret_file',
			'priority',
			'to-do_titles_in_messages',
			'no_time',
			'late',
			'put_off',
			'other_conflicts',
			'errors',
			'block_starts_soon',
			'minutes_before_a_block',
		];
		for (const field of fields) assert.equal(await page.locator(`[name=${field}]`).count(), 1, `field ${field}`);
		assert.equal(await page.locator('select[name=priority]').count(), 1, 'priority is a list');
		const ntfy = () => page.evaluate(() => window.RC.config.instance.notifications?.ntfy);

		assert.equal(await ntfy(), undefined, 'nothing written by looking');
		await page.locator('input[name=send_notifications]').check();
		await page.locator('[data-rc-error="server_url"]').waitFor();
		assert.equal(await ntfy(), undefined, 'not written without server and topic');

		await page.locator('input[name=server_url]').fill('http://ntfy:80');
		await page.locator('input[name=topic]').fill('recupero');
		await page.locator('input[name=topic]').press('Tab');
		assert.deepEqual(await ntfy(), { enabled: true, url: 'http://ntfy:80', topic: 'recupero' });
		assert.equal(await page.locator('[data-rc-error]').count(), 0, 'no errors left');
	});
}

// Preview: the week starts today, not on the first day of the week, and
// scrolls sideways in its box, the time column sticking to its left edge;
// the button of markdown-pages.js enlarges it. The worker is stood in for by
// a made-up plan; the clock is set to Saturday, 19 December 2026, and the
// week starts on Monday (en-GB), so the first page holds today to the
// Sunday after next.
for (const [name, browserType] of ENGINES) {
	test(`${name}: preview week from today, scrolling and enlarged`, async (t) => {
		const browser = await browserType.launch();
		t.after(() => browser.close());
		const page = await browser.newPage({ locale: 'en-GB', timezoneId: 'UTC', viewport: { width: 1280, height: 900 } });
		await page.clock.setFixedTime(new Date('2026-12-19T09:00:00Z'));
		const block = (day, from, to, title) => ({
			task: title,
			title,
			context: 'work',
			start: `${day}T${from}:00Z`,
			end: `${day}T${to}:00Z`,
		});
		await page.route('**/api/preview', (route) =>
			route.fulfill({
				json: {
					planned_at: '2026-12-19T09:00:00Z',
					horizon_end: '2027-01-02T00:00:00Z',
					timezone: 'UTC',
					blocks: [
						block('2026-12-19', '10:00', '11:30', 'Write the quarterly report'),
						block('2026-12-22', '09:00', '10:00', 'Review'),
					],
					busy: [],
					tasks: [],
					conflicts: [],
					errors: [],
				},
			}),
		);

		await page.goto(`${url}?page=preview`);
		await page.getByRole('button', { name: 'Plan with this configuration' }).click();
		await page.getByRole('button', { name: 'Week', exact: true }).click();
		const box = page.locator('.rc-week-scroll');
		await box.waitFor();

		const heads = await box.locator('.rc-day .rc-day-head').evaluateAll((els) => els.map((el) => el.title));
		assert.equal(heads.length, 9, 'today, Sunday and the next week');
		assert.match(heads[0], /Saturday 19 December/, 'starts today');
		assert.match(heads[8], /Sunday 27 December/, 'ends with the next week');
		assert.ok(
			await box
				.locator('.rc-day')
				.first()
				.evaluate((el) => el.classList.contains('rc-today')),
			'today first',
		);

		const m = await box.evaluate((el) => ({
			scrollWidth: el.scrollWidth,
			clientWidth: el.clientWidth,
			day: el.querySelector('.rc-day').getBoundingClientRect().width,
			page: document.documentElement.scrollWidth - window.innerWidth,
		}));
		assert.ok(m.day >= 159, `a day is ${m.day}px wide, not squeezed`);
		assert.ok(m.scrollWidth > m.clientWidth, 'the week scrolls sideways');
		assert.ok(m.page <= 0, 'the page itself does not');

		const stuck = await box.evaluate((el) => {
			el.scrollLeft = 400;
			return el.querySelector('.rc-hours').getBoundingClientRect().left - el.getBoundingClientRect().left;
		});
		assert.ok(stuck >= 0 && stuck <= 2, `time column sticks to the left edge (${stuck}px)`);

		const enlarge = page.getByRole('button', { name: 'Enlarge calendar' });
		await enlarge.focus();
		await page.keyboard.press('Enter');
		const dialog = page.locator('dialog.mdp-enlarge-dialog');
		assert.ok(await dialog.evaluate((el) => el.open), 'dialog open');
		assert.equal(await dialog.locator('.rc-week .rc-day').count(), 9, 'a copy of the week in it');
		const wide = await dialog.locator('.mdp-enlarge-box').evaluate((el) => el.getBoundingClientRect().width);
		assert.ok(wide >= 1280 - 40, `the copy fills the window (${wide}px)`);
		await page.keyboard.press('Escape');
		assert.ok(!(await dialog.evaluate((el) => el.open)), 'Escape closes it');
		assert.ok(await enlarge.evaluate((el) => el === document.activeElement), 'focus back on the button');

		await page.setViewportSize({ width: 375, height: 800 });
		assert.ok(
			await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth),
			'375px: only the week scrolls sideways',
		);

		await page.getByRole('button', { name: 'Next week' }).click();
		assert.match(
			await box.locator('.rc-day .rc-day-head').first().getAttribute('title'),
			/Monday 28 December/,
			'the next page starts on the first day of the week',
		);
	});
}

// Status: deferred tasks are listed below the counts with their reason. The
// UI under test has no worker, so its status and plan are given here.
const statusData = {
	config: { state: 'active', active_hash: null, missing_secrets: [], loaded_at: '2026-12-15T07:00:00Z' },
	plan: {
		planned_at: '2026-12-15T07:00:00Z',
		horizon_end: '2026-12-22T07:00:00Z',
		scheduled_task_count: 1,
		conflict_count: 0,
		deferred_task_count: 2,
		overdue_task_count: 0,
		conflicts: [],
		calendars: [],
	},
};
const planData = {
	planned_at: '2026-12-15T07:00:00Z',
	horizon_end: '2026-12-22T07:00:00Z',
	timezone: 'UTC',
	blocks: [
		{ task: 'a', title: 'Write report', context: 'work', start: '2026-12-15T09:00:00Z', end: '2026-12-15T10:00:00Z' },
	],
	busy: [],
	tasks: [
		{ task: 'a', title: 'Write report', outcome: 'scheduled', overdue: false, planned_minutes: 60 },
		{
			task: 'b',
			title: 'Sort the photos of the whole year with a rather long title that has to wrap',
			outcome: 'deferred',
			overdue: false,
			planned_minutes: 0,
		},
		{ task: 'c', title: 'Move flat', outcome: 'deferred', overdue: false, planned_minutes: 90 },
	],
	conflicts: [],
	errors: [],
};
for (const [name, browserType] of ENGINES) {
	test(`${name}: deferred tasks on the status page`, async (t) => {
		const browser = await browserType.launch();
		t.after(() => browser.close());
		const page = await browser.newPage();
		await page.route('**/api/status', (route) => route.fulfill({ json: statusData }));
		await page.route('**/api/plan', (route) => route.fulfill({ json: planData }));

		for (const width of [1280, 375]) {
			await page.setViewportSize({ width, height: 900 });
			await page.goto(url);
			const list = page.locator('ul.rc-deferred');
			await list.waitFor();
			const at = `${width}px`;

			assert.equal(await page.locator('h3', { hasText: 'Deferred to-dos' }).count(), 1, `${at}: a heading`);
			const items = await list.locator('li').allTextContents();
			assert.deepEqual(
				items,
				[
					'Sort the photos of the whole year with a rather long title that has to wrap – not planned: no free time in the horizon, or it starts after it',
					'Move flat – partly planned (90 min): the rest does not fit into the horizon',
				],
				`${at}: deferred tasks with their reason`,
			);
			const m = await page.evaluate(() => ({
				list: document.querySelector('ul.rc-deferred').getBoundingClientRect().toJSON(),
				content: document.querySelector('.rc-content').getBoundingClientRect().toJSON(),
				scrollWidth: document.documentElement.scrollWidth,
				innerWidth: window.innerWidth,
			}));
			assert.ok(m.list.left >= m.content.left - 1 && m.list.right <= m.content.right + 1, `${at}: inside the content`);
			assert.ok(m.scrollWidth <= m.innerWidth, `${at}: no horizontal scrolling`);
		}
	});
}

// A beforeunload listener can keep a page out of the back/forward cache, so
// the task area has one only while there is something to lose.
for (const [name, browserType] of ENGINES) {
	test(`${name}: leaving is questioned only with unsaved edits`, async (t) => {
		const { browser, page } = await taskPage(browserType, (route) => route.abort());
		t.after(() => browser.close());
		// Whether a listener would stop the page from being left.
		const guarded = () => page.evaluate(() => !window.dispatchEvent(new Event('beforeunload', { cancelable: true })));

		assert.equal(await guarded(), false);
		const first = page.locator('details.rc-task').nth(0);
		await first.locator('summary').click();
		await first.getByLabel('Shortest part').fill('45 min');
		await first.getByLabel('Shortest part').blur();
		assert.equal(await guarded(), true);
		await first.getByRole('button', { name: 'Undo changes' }).click();
		assert.equal(await guarded(), false);
	});
}

// Opened again later in a visit, the task area of an incomplete setup names
// the next step where the list would be.
for (const [name, browserType] of ENGINES) {
	test(`${name}: an empty task area names the next setup step`, async (t) => {
		const browser = await browserType.launch();
		t.after(() => browser.close());
		const context = await browser.newContext({ serviceWorkers: 'block' });
		await context.addInitScript(() => sessionStorage.setItem('recupero-entered', '1'));
		const page = await context.newPage();
		const instance = Object.assign({}, CONFIG.instance, { task_sources: [] });
		await page.route('**/api/config', (route) => route.fulfill({ json: Object.assign({}, CONFIG, { instance }) }));
		await page.route('**/api/tasks', (route) => route.fulfill({ json: { tasks: [] } }));
		await page.goto(new URL('pwa/', url).href);

		const link = page.locator('.rc-task-list a');
		await link.waitFor();
		assert.equal(new URL(await link.evaluate((a) => a.href)).search, '?page=sources');
	});
}

// History on a phone: long backup names and four buttons per row wrap, also
// with a difference open. The backups are made up here.
for (const [name, browserType] of ENGINES) {
	test(`${name}: history fits a phone`, async (t) => {
		const browser = await browserType.launch();
		t.after(() => browser.close());
		const page = await browser.newPage({ viewport: { width: 375, height: 800 } });
		const backups = ['07', '08'].map((hour) => ({
			name: `instance.json.2026-12-15T${hour}-00-00.000Z.backup`,
			created: `2026-12-15T${hour}:00:00Z`,
		}));
		await page.route('**/api/config', (route) => route.fulfill({ json: CONFIG }));
		await page.route('**/api/backups', (route) => route.fulfill({ json: backups }));
		await page.route('**/api/backups/*', (route) =>
			route.fulfill({ json: { text: '{ "a": "' + 'x'.repeat(200) + '" }' } }),
		);

		await page.goto(`${url}?page=history`);
		await page.locator('table.rc-list tr').nth(1).waitFor();
		const fits = () =>
			page.evaluate(
				() =>
					document.documentElement.scrollWidth <= window.innerWidth &&
					[...document.querySelectorAll('.rc-row-actions button')].every(
						(b) => b.getBoundingClientRect().right <= window.innerWidth,
					),
			);
		assert.ok(await fits(), 'the list fits');
		await page.locator('.rc-row-actions button').first().click();
		await page.locator('pre.rc-diff').waitFor();
		assert.ok(await fits(), 'an open backup fits');
	});
}

// The unsaved-changes bar stays on top, but never over the field that is
// scrolled to; with the difference of a conflict in it, it scrolls away.
for (const [name, browserType] of ENGINES) {
	test(`${name}: the unsaved bar covers no focused field`, async (t) => {
		const browser = await browserType.launch();
		t.after(() => browser.close());
		const page = await browser.newPage();
		await page.addInitScript(
			(instance) => sessionStorage.setItem('recupero-draft', JSON.stringify({ base: 'h1', instance })),
			CONFIG.instance,
		);
		await page.route('**/api/config', (route) =>
			route.request().method() === 'PUT'
				? route.fulfill({ status: 409, json: { current: { hash: 'h2', text: '{}\n' } } })
				: route.fulfill({ json: CONFIG }),
		);

		for (const width of [1280, 375]) {
			await page.setViewportSize({ width, height: 700 });
			await page.goto(`${url}?page=contexts`);
			await page.locator('table.rc-hours-table').waitFor();
			const field = page.locator('form[data-mdp-form] input[name=id]');
			await page.evaluate(() => window.scrollTo(0, document.documentElement.scrollHeight));
			await field.evaluate((el) => el.scrollIntoView({ block: 'start' }));
			await field.focus();
			const m = await page.evaluate(() => ({
				bar: document.getElementById('rc-bar').getBoundingClientRect().toJSON(),
				field: document.activeElement.getBoundingClientRect().toJSON(),
				scrollWidth: document.documentElement.scrollWidth,
				innerWidth: window.innerWidth,
			}));
			assert.ok(m.bar.height > 0, `${width}px: the bar shows`);
			assert.ok(m.field.top >= m.bar.bottom, `${width}px: field at ${m.field.top}px, bar ends at ${m.bar.bottom}px`);
			assert.ok(m.scrollWidth <= m.innerWidth, `${width}px: no horizontal scrolling`);
		}

		await page.locator('#rc-save').click();
		await page.locator('#rc-bar pre.rc-diff').waitFor();
		assert.equal(await page.locator('#rc-bar').evaluate((el) => getComputedStyle(el).position), 'static');
	});
}

// Touch: controls are at least 44 px high, and the task area still fits.
// Firefox cannot emulate a touch phone.
for (const [name, browserType] of ENGINES.filter(([engine]) => engine !== 'firefox')) {
	test(`${name}: touch targets on a phone`, async (t) => {
		const browser = await browserType.launch();
		t.after(() => browser.close());
		const context = await browser.newContext({
			serviceWorkers: 'block',
			hasTouch: true,
			isMobile: true,
			viewport: { width: 375, height: 800 },
		});
		const page = await context.newPage();
		await page.route('**/api/config', (route) => route.fulfill({ json: CONFIG }));
		await page.route('**/api/tasks', (route) => route.fulfill({ json: { tasks: TASKS } }));
		await page.goto(new URL('pwa/', url).href);
		await page.locator('details.rc-task').nth(1).waitFor();
		await page.locator('details.rc-task > summary').first().click();

		const m = await page.evaluate(() => ({
			small: [
				...document.querySelectorAll(
					'button, select, summary, input:not([type=checkbox], [type=radio]), #sidebar nav a',
				),
			]
				.filter((el) => el.getClientRects().length && el.getBoundingClientRect().height < 43.5)
				.map((el) => el.outerHTML.slice(0, 80)),
			scrollWidth: document.documentElement.scrollWidth,
			innerWidth: window.innerWidth,
		}));
		assert.deepEqual(m.small, []);
		assert.ok(m.scrollWidth <= m.innerWidth, 'no horizontal scrolling');
	});
}

// The working hours on a phone: the order of the fields on screen is the
// order of the focus, also with two windows on a day.
for (const [name, browserType] of ENGINES) {
	test(`${name}: working hours focus order`, async (t) => {
		const browser = await browserType.launch();
		t.after(() => browser.close());
		const page = await browser.newPage({ viewport: { width: 375, height: 900 } });
		await page.goto(`${url}?page=contexts`);
		const day = page.locator('table.rc-hours-table tbody.rc-day').first();
		await day.locator('.rc-day-add').click();
		await day.locator('.rc-day-add').click();
		const tops = await day
			.locator('input:not([type=hidden])')
			.evaluateAll((els) => els.map((el) => el.getBoundingClientRect().top));
		assert.equal(tops.length, 6, 'two windows and the daily maximum');
		tops.forEach((top, i) =>
			assert.ok(i === 0 || top >= tops[i - 1] - 4, `field ${i} at ${top}px, the one before at ${tops[i - 1]}px`),
		);
	});
}
