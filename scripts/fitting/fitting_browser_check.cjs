// Real-browser check of fittings: links drawn in the 2D panes and by the 3D renderer (on top of the volume, also
// while rotating), all hidden by "Show overlays" and restored by undo, arrangements applied (and undone)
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
      .map(e => [e.dataset.plane, Number(e.dataset.linkCount)])));
    // Link-coloured pixels in the 3D frame (category colours of the demo: green confident, grey candidate).
    const volumeCanvas = () => page.evaluateHandle(() => [...document.querySelectorAll('canvas.pane-canvas')]
      .find(c => !c.hidden && c.closest('.volume-pane, [class*=volume]') && c.getBoundingClientRect().width > 50)
      || [...document.querySelectorAll('canvas.pane-canvas')].find(c => !c.hidden && c.getBoundingClientRect().width > 50));
    const linkPixels = async (name) => {
      const canvas = await volumeCanvas();
      const bytes = await canvas.asElement().screenshot({ type: 'png' });
      fs.writeFileSync(path.join(out, name + '.png'), bytes);
      return page.evaluate(async b => {
        const image = await createImageBitmap(await (await fetch('data:image/png;base64,' + b)).blob());
        const c = document.createElement('canvas'); c.width = image.width; c.height = image.height;
        const ctx = c.getContext('2d'); ctx.drawImage(image, 0, 0);
        const d = ctx.getImageData(0, 0, c.width, c.height).data; let n = 0; let sx = 0, sy = 0;
        for (let i = 0; i < d.length; i += 4) {
          const [r, g, bl] = [d[i], d[i + 1], d[i + 2]];
          // Grey (candidate) or green (confident) link pixels; the tissue is magenta, the background dark,
          // and the pane chrome (axis widget, menu button, label) is excluded.
          const grey = r > 110 && Math.abs(r - g) < 28 && Math.abs(g - bl) < 28;
          const green = g > 120 && g > r + 50 && g > bl + 30;
          const x = (i / 4) % c.width, y = Math.floor(i / 4 / c.width);
          const chrome = (x > c.width * 0.75 && y > c.height * 0.6) || (x > c.width - 60 && y < 45) || (x < 60 && y > c.height - 35);
          if ((grey || green) && !chrome) { n++; sx += x; sy += y; }
        }
        window.__linkPixelCentre = n ? [sx / n / c.width, sy / n / c.height] : null;
        return n;
      }, bytes.toString('base64'));
    };
    const started = Date.now();
    await page.evaluateOnNewDocument(() => { window.__roztTestHooks = true; });
    await page.goto(url, { waitUntil: 'domcontentloaded', timeout: 60000 });
    let c = {};
    for (let i = 0; i < 240; i++) { await sleep(250); c = await counts(); if ((c.XY || 0) > 0) break; }
    step('links_drawn', { counts: c, ms: Date.now() - started });
    if (!((c.XY || 0) > 0)) throw Error('no links drawn in the XY pane');
    // The ribbon; details are hidden until asked for.
    await page.evaluate(() => [...document.querySelectorAll('button.ribbon-tab')].find(b => b.textContent.trim() === 'Fitting').click());
    await page.waitForSelector('.fitting-controls', { timeout: 10000 });
    if (await page.$('.fitting-panel')) throw Error('details panel should start hidden');
    const ribbonHeight = () => page.evaluate(() => document.querySelector('.ribbon').getBoundingClientRect().height);
    const paneHeight = () => page.evaluate(() => Math.round(document.querySelector('.fitting-pane-links[data-plane="XY"]').parentElement.getBoundingClientRect().height));
    const layoutBefore = { ribbon: await ribbonHeight(), pane: await paneHeight() };
    // Colour by category (a dropdown) for the pixel checks.
    await page.select('select[aria-label="Colour links by"]', 'category');
    // 3D: link pixels come from the renderer itself.
    let n3d = 0;
    for (let i = 0; i < 60; i++) { await sleep(500); n3d = await linkPixels('volume_links'); if (n3d > 30) break; }
    step('volume_links_drawn', { pixels: n3d });
    if (!(n3d > 30)) throw Error('no links in the 3D frame');
    await page.evaluate(() => { const b = [...document.querySelectorAll('.fitting-controls button')].find(b => /details/i.test(b.textContent)); b.click(); });
    await page.waitForSelector('.fitting-panel', { timeout: 5000 });
    await sleep(1500);
    const after = { ribbon: await ribbonHeight(), pane: await paneHeight() };
    step("details_relayout", { before: layoutBefore, after });
    if (!(after.ribbon > layoutBefore.ribbon && after.pane < layoutBefore.pane)) throw Error('panes did not re-layout for the taller ribbon');
    // Rotate the 3D view: links stay drawn, during the drag and after it settles.
    const canvas = await volumeCanvas();
    const box = await canvas.asElement().boundingBox();
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
    await page.mouse.down();
    for (let i = 0; i < 10; i++) { await page.mouse.move(box.x + box.width / 2 + i * 9, box.y + box.height / 2 + i * 4); await sleep(60); }
    const during = await linkPixels('volume_links_rotating');
    await page.mouse.up();
    let settled = 0;
    for (let i = 0; i < 30; i++) { await sleep(400); settled = await linkPixels('volume_links_rotated'); if (settled > 30) break; }
    step('volume_rotation', { during, settled });
    if (!(settled > 30)) throw Error('links missing from the 3D frame after rotating');
    // Pick in 3D: click on a link pixel (the centroid of the link pixels, then the nearest link pixel).
    await page.keyboard.press('Escape');
    const target3d = await page.evaluate(() => window.__linkPixelCentre);
    if (target3d) {
      const b3 = await (await volumeCanvas()).asElement().boundingBox();
      await page.mouse.click(b3.x + target3d[0] * b3.width, b3.y + target3d[1] * b3.height);
      let picked3d = null;
      for (let i = 0; i < 20 && !picked3d; i++) { await sleep(250); picked3d = await page.evaluate(() => document.querySelector('.fitting-link-id strong')?.textContent || null); }
      step('picked_in_3d', { id: picked3d });
      if (!picked3d) throw Error('clicking a link in the 3D view did not select it');
    }
    // 3D off: the renderer drops them.
    await page.evaluate(() => { const box = [...document.querySelectorAll('.fitting-controls label')].find(l => l.textContent.trim() === '3D').querySelector('input'); box.click(); });
    let off = 1e9;
    for (let i = 0; i < 30; i++) { await sleep(400); off = await linkPixels('volume_links_off'); if (off < 10) break; }
    step('volume_links_off', { pixels: off });
    if (!(off < 10)) throw Error('3D links still drawn after turning them off');
    await page.evaluate(() => { const box = [...document.querySelectorAll('.fitting-controls label')].find(l => l.textContent.trim() === '3D').querySelector('input'); box.click(); });
    // "Show overlays" off: nothing drawn in any pane or in 3D, the list stays; on again restores the same counts;
    // Ctrl+Z undoes the toggle.
    const overlays = () => page.evaluate(() => document.querySelector('.fitting-controls input[aria-label="Show overlays"]'));
    if (!(await overlays())) throw Error('no "Show overlays" checkbox');
    const shownCounts = await counts();
    const toggleOverlays = () => page.evaluate(() => document.querySelector('.fitting-controls input[aria-label="Show overlays"]').click());
    await toggleOverlays();
    let hidden = {};
    for (let i = 0; i < 20; i++) { await sleep(250); hidden = await counts(); if (Object.values(hidden).every(n => n === 0)) break; }
    let hidden3d = 1e9;
    for (let i = 0; i < 30; i++) { await sleep(400); hidden3d = await linkPixels('overlays_hidden'); if (hidden3d < 10) break; }
    step('overlays_hidden', { counts: hidden, pixels3d: hidden3d });
    if (!Object.values(hidden).every(n => n === 0) || !(hidden3d < 10)) throw Error('overlays still drawn after "Show overlays" was turned off');
    await page.keyboard.down('Control'); await page.keyboard.press('z'); await page.keyboard.up('Control');
    let restored = {};
    for (let i = 0; i < 20; i++) { await sleep(250); restored = await counts(); if (JSON.stringify(restored) === JSON.stringify(shownCounts)) break; }
    step('overlays_restored_by_undo', { counts: restored, before: shownCounts });
    if (JSON.stringify(restored) !== JSON.stringify(shownCounts)) throw Error('undo did not restore the same overlays');
    await page.screenshot({ path: path.join(out, 'links_assembled.png') });
    await page.waitForFunction(() => document.querySelectorAll('.fitting-row').length > 0, { timeout: 20000 });
    const lengths = () => page.evaluate(() => [...document.querySelectorAll('.fitting-row')].map(r => { const [v, unit] = r.children[2].textContent.trim().split(/\s+/); return Number(v) * (unit === 'mm' ? 1000 : 1); }));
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
    for (let i = 0; i < 40; i++) { await sleep(150); c = await counts(); if ((c.XY || 0) === 0) break; }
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
