// Checks the layout of the configuration UI in Chromium and Firefox: the page
// menu is a vertical list inside the sidebar and does not run into the
// content; on narrow screens nothing is wider than the window. Runs against a
// running recupero-ui without a login (RECUPERO_UI_AUTH=none):
//
//   npx playwright install chromium firefox
//   RC_UI_URL=http://127.0.0.1:8082/ npm run test:layout
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { chromium, firefox } from 'playwright';

const url = process.env.RC_UI_URL;
if (!url) throw new Error('RC_UI_URL is not set: the address of a running recupero-ui');
const menu = JSON.parse(readFileSync(new URL('../site/menu.json', import.meta.url), 'utf8')).main;

// Boxes of the sidebar, the content and every menu item, once the menu is
// filled from menu.json.
async function measure(page, width) {
	await page.setViewportSize({ width, height: 900 });
	await page.goto(url);
	await page.locator('nav.mdp-menu-main li').nth(menu.length - 1).waitFor();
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

for (const [name, browserType] of [['chromium', chromium], ['firefox', firefox]]) {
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
				assert.ok(item.left >= m.sidebar.left - 1 && item.right <= m.sidebar.right + 1, `${width}px, item ${i} inside the sidebar`);
				assert.ok(item.bottom <= m.content.top + 1, `${width}px, item ${i} above the content`);
			});
			assert.ok(m.scrollWidth <= m.innerWidth, `${width}px: no horizontal scrolling`);
		}
	});
}
