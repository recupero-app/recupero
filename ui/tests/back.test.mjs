// Checks in real browsers that going back to a settings page and changing
// something there loses no change made on the page in between. Runs against a
// running recupero-web without a login, like layout.test.mjs:
//
//   npx playwright install chromium firefox webkit
//   RC_WEB_URL=http://127.0.0.1:8082/ npm run test:layout
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { chromium, firefox, webkit } from 'playwright';

const url = process.env.RC_WEB_URL;
if (!url) throw new Error('RC_WEB_URL is not set: the address of a running recupero-web');

// Playwright turns the back/forward cache off; a user's browser has it on.
const engines = {
	chromium: [chromium, { channel: 'chromium', ignoreDefaultArgs: ['--disable-back-forward-cache'] }],
	firefox: [firefox, { firefoxUserPrefs: { 'browser.sessionhistory.max_total_viewers': 8 } }],
	webkit: [webkit, {}],
};
const names = (process.env.RC_BROWSERS || 'chromium,firefox,webkit').split(',');

async function type(page, name, value) {
	const field = page.locator(`form [name="${name}"]`);
	await field.fill(value);
	await field.press('Tab');
}

// The forms are in the page before the configuration is loaded; what a person
// types in that time must not be overwritten.
for (const name of names) {
	test(`${name}: nothing typed while the configuration loads is lost`, async (t) => {
		const [browserType, options] = engines[name];
		const browser = await browserType.launch(options);
		t.after(() => browser.close());
		const page = await browser.newPage();
		let release;
		const held = new Promise((resolve) => {
			release = resolve;
		});
		await page.route('**/api/config', async (route) => {
			await held;
			await route.continue();
		});

		await page.goto(`${url}?page=planning`);
		const field = page.locator('form [name="horizon_days"]');
		await field.waitFor();
		assert.ok(await field.isDisabled(), 'the field waits for the configuration');
		const typed = type(page, 'horizon_days', '21');
		release();
		await typed;

		const draft = await page.evaluate(() => JSON.parse(sessionStorage.getItem('recupero-draft')).instance.planning);
		assert.equal(draft.horizon_days, 21);
	});
}

// Chromium 161 leaves a page out of the back/forward cache now and then, for
// reasons of its own ("masked"). Such a round checks nothing, so Chromium gets
// a new browser until a page was restored.
const CHROMIUM_ROUNDS = 12;

/** Changes two pages, goes back and changes the first one again. */
async function goBackAndChange([browserType, options]) {
	const browser = await browserType.launch(options);
	try {
		const page = await browser.newPage();

		// Set before the page's own scripts, so it is noted before they react.
		await page.addInitScript(() =>
			window.addEventListener('pageshow', (e) => {
				if (e.persisted) sessionStorage.setItem('rc-restored', '1');
			}),
		);

		await page.goto(`${url}?page=planning`);
		await type(page, 'horizon_days', '21');
		await page.evaluate(() => {
			window.rcLeft = true;
		});
		await page.goto(`${url}?page=travel`);
		await type(page, 'default_minutes', '20');
		await page.goBack({ waitUntil: 'commit' });
		// A restored page still has this mark until it has loaded again. If it
		// never does, the assertions below show what that loses.
		await page.waitForFunction(() => window.rcLeft !== true, null, { timeout: 5000 }).catch(() => {});
		await page.locator('form [name="buffer_minutes"]').waitFor();
		await page.waitForLoadState('networkidle');
		const restored = await page.evaluate(() => sessionStorage.getItem('rc-restored') === '1');
		await type(page, 'buffer_minutes', '5');

		const draft = await page.evaluate(() => JSON.parse(sessionStorage.getItem('recupero-draft')).instance.planning);
		return { restored, draft };
	} finally {
		await browser.close();
	}
}

for (const name of names) {
	test(`${name}: going back loses no change`, async (t) => {
		const rounds = name === 'chromium' ? CHROMIUM_ROUNDS : 1;
		let restored = false;
		for (let round = 1; round <= rounds && !restored; round++) {
			const result = await goBackAndChange(engines[name]);
			restored = result.restored;
			t.diagnostic(`round ${round}, restored from the back/forward cache: ${restored}`);
			assert.equal(result.draft.horizon_days, 21);
			assert.equal(result.draft.buffer_minutes, 5);
			assert.equal(result.draft.travel.default_minutes, 20, 'the change of the page in between');
		}
		// Without a restored page there is nothing to check here.
		if (name === 'chromium') assert.ok(restored, 'the page came from the back/forward cache');
	});
}
