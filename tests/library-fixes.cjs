'use strict';
// Search, sorting, scrolling and bulk-removal behaviour in the real renderer.
const assert = require('node:assert/strict'), fs = require('node:fs'), path = require('node:path'), http = require('node:http');
const { chromium } = require(process.env.ORBIT_PLAYWRIGHT_PATH || 'playwright');
const { installFixture } = require('./fixtures/renderer.cjs');
const root = path.resolve(__dirname, '..');
const server = http.createServer((request, response) => {
  const file = path.resolve(root, '.' + decodeURIComponent(new URL(request.url, 'http://localhost').pathname));
  if (!file.startsWith(root + path.sep)) { response.writeHead(403).end(); return; }
  try { response.setHeader('Content-Type', ({ '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.png': 'image/png' })[path.extname(file)] || 'application/octet-stream'); response.end(fs.readFileSync(file)); } catch { response.writeHead(404).end(); }
});
(async () => {
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const browser = await chromium.launch(process.env.ORBIT_BROWSER_EXECUTABLE ? { headless: true, executablePath: process.env.ORBIT_BROWSER_EXECUTABLE, args: ['--no-sandbox', '--disable-dev-shm-usage'] } : { headless: true, channel: process.env.ORBIT_BROWSER_CHANNEL || 'chrome' });
  const errors = [];
  const open = async (count, seed) => {
    const page = await browser.newPage({ viewport: { width: 1280, height: 720 }, locale: 'en-US' });
    page.on('pageerror', error => errors.push(error.message));
    await page.addInitScript(installFixture, { count });
    if (seed) await page.addInitScript(seed);
    await page.goto(`http://127.0.0.1:${server.address().port}/src/ui/index.html`);
    await page.locator('[data-action="navigate"][data-route="library"]').first().click();
    return page;
  };
  try {
    const page = await open(6, () => [['Pokémon Snap', 'steam', 0], ['Game 10', 'epic', 7200], ['Game 2', 'battlenet', 60], ['Baldur’s Gate', 'gog', 0], ['Forza', 'xbox', 36000], ['Anno', 'ubisoft', 0]]
      .forEach(([name, source, seconds], i) => { window.fixture.patch(window.fixture.id(i + 1), { name, source, total_play_seconds: seconds, hidden: false, tags: [], genre: '', notes: '' }); }));
    const names = () => page.locator('.poster-card').evaluateAll(cards => cards.map(card => card.title));
    const search = async (query, expected) => {
      await page.fill('#global-search', query);
      await page.waitForTimeout(250);
      assert.deepEqual((await names()).sort(), [...expected].sort(), `search ${query}`);
    };
    await page.selectOption('#sort-by', 'name');
    assert.deepEqual(await names(), ['Anno', 'Baldur’s Gate', 'Forza', 'Game 2', 'Game 10', 'Pokémon Snap'], 'numbers sort by value');
    await search('pokemon', ['Pokémon Snap']);
    await search("baldur's", ['Baldur’s Gate']);
    await search('baldurs gate', ['Baldur’s Gate']);
    await search('epic games', ['Game 10']);
    await search('source:"epic games"', ['Game 10']);
    await search('source:battle.net', ['Game 2']);
    await search('source:epic', ['Game 10']);
    await search('source:ea', []);
    await search('game pass', ['Forza']);
    await search('time:>0', ['Game 10', 'Game 2', 'Forza']);
    await search('time:>1,5h', ['Game 10', 'Forza']);
    await search('time:2', ['Game 10', 'Forza']);

    await search('', ['Anno', 'Baldur’s Gate', 'Forza', 'Game 2', 'Game 10', 'Pokémon Snap']);
    await page.locator('[data-action="toggle-select-mode"]').first().click();
    await page.locator('[data-action="bulk-select-all"]').click();
    await search('forza', ['Forza']);
    await page.locator('[data-action="bulk-remove-confirm"]').click();
    assert.match(await page.locator('.bulk-hidden-warning').textContent(), /filters: 5\./, 'removal warns about games that are not visible');

    const large = await open(300);
    await large.mouse.move(760, 430);
    for (let notch = 1; notch <= 10; notch++) {
      await large.mouse.wheel(0, 200);
      await large.waitForTimeout(180);
      assert.equal(await large.locator('#main-scroll').evaluate(node => Math.round(node.scrollTop)), notch * 200, 'the grid scrolls by exactly the wheel distance');
    }
    assert.deepEqual(errors, []);
    console.log('Library checks passed: search, numbered sorting, hidden-selection warning and scrolling.');
  } finally { await browser.close(); server.close(); }
})().catch(error => { console.error(error); server.close(); process.exitCode = 1; });
