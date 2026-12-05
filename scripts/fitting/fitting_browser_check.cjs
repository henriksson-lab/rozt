// Real-browser check of fittings: links drawn in the 2D panes and the 3D view, arrangements applied (and undone)
// through the Fitting ribbon with live link lengths, link picking from the list, and a user arrangement saved and
// read back over the API.
//
//   node scripts/fitting/fitting_browser_check.cjs 'http://127.0.0.1:9879/?sharedView=sv_...' OUT_DIR FITTING_ID
//
// Writes OUT_DIR/report.json and screenshots. Uses the puppeteer module named by PUPPETEER_MODULE.
const fs = require('fs'), path = require('path');
const puppeteer = require(process.env.PUPPETEER_MODULE || '/home/mahogny/.npm/_npx/668c188756b835f3/node_modules/puppeteer');
const [url, out, fitting] = process.argv.slice(2);
if (!url || !out || !fitting) throw Error('usage: URL OUTPUT FITTING_ID');
fs.mkdirSync(out, { recursive: true });
const sleep = ms => new Promise(r => setTimeout(r, ms));
const origin = new URL(url).origin;
(async () => {
  const browser = await puppeteer.launch({ headless: true, executablePath: '/usr/bin/google-chrome',
    args: ['--no-sandbox', '--disable-dev-shm-usage', '--enable-webgl', '--ignore-gpu-blocklist', '--use-angle=vulkan', '--enable-features=Vulkan'] });
  const report = { url, steps: [], errors: [], complete: false };
  const step = (name, data) => { report.steps.push({ name, at: Date.now(), ...data }); console.log(name, JSON.stringify(data)); };
  let page;
  try {
    page = await browser.newPage();
    await page.setViewport({ width: 1700, height: 1150 });
    page.on('pageerror', e => report.errors.push(String(e)));
    page.on('response', r => { if (r.status() >= 400 && !r.url().endsWith('favicon.ico')) report.errors.push({ status: r.status(), url: r.url() }); });
    const counts = () => page.evaluate(() => Object.fromEntries([...document.querySelectorAll('.fitting-pane-links')]
      .map(e => [e.dataset.plane, Number(e.dataset.linkCount)]).concat([...document.querySelectorAll('.fitting-volume-links')]
      .map(e => ['3D', Number(e.dataset.linkCount)]))));
    const started = Date.now();
    await page.evaluateOnNewDocument(() => { window.__roztTestHooks = true; });
    await page.goto(url, { waitUntil: 'domcontentloaded', timeout: 60000 });
    let c = {};
    for (let i = 0; i < 240; i++) { await sleep(250); c = await counts(); if ((c.XY || 0) > 0 && (c['3D'] || 0) > 0) break; }
    step('links_drawn', { counts: c, ms: Date.now() - started });
    if (!((c.XY || 0) > 0)) throw Error('no links drawn in the XY pane');
    if (!((c['3D'] || 0) > 0)) throw Error('no links drawn in the 3D view');
    await page.screenshot({ path: path.join(out, 'links_assembled.png') });
    // The ribbon.
    await page.evaluate(() => [...document.querySelectorAll('button.ribbon-tab')].find(b => b.textContent.trim() === 'Fitting').click());
    await page.waitForSelector('.fitting-controls', { timeout: 10000 });
    await page.waitForFunction(() => document.querySelectorAll('.fitting-row').length > 0, { timeout: 20000 });
    const lengths = () => page.evaluate(() => [...document.querySelectorAll('.fitting-row')].map(r => Number(r.children[2].textContent)));
    const median = a => { const s = [...a].sort((x, y) => x - y); return s[Math.floor(s.length / 2)]; };
    const assembled = await lengths();
    step('list_assembled', { rows: assembled.length, medianLength: median(assembled) });
    const clickButton = text => page.evaluate(text => { const b = [...document.querySelectorAll('.fitting-controls button')].find(b => b.textContent.trim() === text); if (!b) throw Error('no button ' + text); b.click(); }, text);
    await clickButton('Flipped');
    let flipped = assembled;
    for (let i = 0; i < 80; i++) { await sleep(150); flipped = await lengths(); if (median(flipped) > median(assembled) * 2) break; }
    step('list_flipped', { medianLength: median(flipped) });
    if (!(median(flipped) > median(assembled) * 2)) throw Error('links did not follow the flipped arrangement');
    await sleep(1500);
    await page.screenshot({ path: path.join(out, 'links_flipped.png') });
    // Undo restores the assembled placement and the short links.
    await page.keyboard.down('Control'); await page.keyboard.press('z'); await page.keyboard.up('Control');
    let undone = flipped;
    for (let i = 0; i < 80; i++) { await sleep(150); undone = await lengths(); if (Math.abs(median(undone) - median(assembled)) < 1e-6 * Math.max(1, median(assembled)) + 0.05) break; }
    step('undo', { medianLength: median(undone) });
    if (Math.abs(median(undone) - median(assembled)) > 0.05 + 1e-6 * median(assembled)) throw Error('undo did not restore the arrangement');
    // Pick a link from the list: the details show its id and the 2D panes draw it highlighted.
    await page.evaluate(() => document.querySelector('.fitting-row').click());
    await page.waitForFunction(() => document.querySelector('.fitting-link-id strong'), { timeout: 5000 });
    const picked = await page.evaluate(() => document.querySelector('.fitting-link-id strong').textContent);
    step('picked', { id: picked });
    // Click picking in the XY pane: click a drawn segment's midpoint (from the test hook) and read the selection.
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => !document.querySelector('.fitting-link-id strong'), { timeout: 5000 });
    const target = await page.evaluate(() => {
      const span = document.querySelector('.fitting-pane-links[data-plane="XY"]');
      const hits = (window.__roztLinkHits || {}).XY || [];
      if (!span || !hits.length) return null;
      const rect = span.parentElement.getBoundingClientRect();
      const [x, y] = hits[Math.floor(hits.length / 2)];
      return { x: rect.left + x, y: rect.top + y };
    });
    if (!target) throw Error('no XY link hit positions');
    await page.mouse.click(target.x, target.y);
    await page.waitForFunction(() => document.querySelector('.fitting-link-id strong'), { timeout: 5000 });
    step('picked_in_pane', { id: await page.evaluate(() => document.querySelector('.fitting-link-id strong').textContent), at: target });
    await clickButton('Side by side');
    await sleep(1000);
    await page.screenshot({ path: path.join(out, 'links_side_by_side.png') });
    // Save the current placements as a user arrangement and read it back.
    const userArrangements = () => page.evaluate(async (f) => (await fetch('/v1/fittings/' + f + '/arrangements?author=user')).json(), fitting);
    const before = new Set((await userArrangements()).arrangements.map(a => a.id));
    await page.type('.fitting-save-name', 'browser check pose');
    await clickButton('Save');
    let saved = null;
    for (let i = 0; i < 40 && !saved; i++) {
      await sleep(250);
      saved = (await userArrangements()).arrangements.find(a => !before.has(a.id) && a.label === 'browser check pose') || null;
    }
    step('saved', { id: saved && saved.id, placements: saved && saved.placements.length });
    if (!saved) throw Error('saved arrangement not readable');
    // Hide the link set: no links drawn.
    await page.evaluate(() => { const box = document.querySelector('.fitting-set input[type=checkbox]'); box.click(); });
    for (let i = 0; i < 40; i++) { await sleep(150); c = await counts(); if ((c.XY || 0) === 0 && (c['3D'] || 0) === 0) break; }
    step('hidden', { counts: c });
    if ((c.XY || 0) !== 0) throw Error('hiding the set left links in XY');
    report.complete = true;
  } catch (error) {
    report.failure = String(error && error.stack || error);
    console.error(report.failure);
    if (page) await page.screenshot({ path: path.join(out, 'failure.png') }).catch(() => {});
  } finally {
    report.gpu = await page?.evaluate(() => { const c = document.createElement('canvas').getContext('webgl2'); const d = c && c.getExtension('WEBGL_debug_renderer_info'); return d ? c.getParameter(d.UNMASKED_RENDERER_WEBGL) : null; }).catch(() => null);
    fs.writeFileSync(path.join(out, 'report.json'), JSON.stringify(report, null, 1));
    await browser.close();
    process.exit(report.complete ? 0 : 1);
  }
})();
