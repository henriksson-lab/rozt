// Real-browser check of the image list's "…" > "Go to": every 2D pane and the 3D view centre on the
// image (the centre of its bounds after placement), zooming out only where it would not fit.
//
//   node scripts/test_go_to_browser.cjs 'http://HOST:PORT/?sharedView=sv_...' OUT_DIR
//   env: LAYERS=name1,name2 (image list titles to go to, one after another; default: the last
//        three images of the list), REQUIRE_OCCUPIED=1 (fail unless the bounds came from chunk
//        occupancy), ZOOM_IN=N (wheel-zoom every pane in N steps first, so the first "Go to" must
//        zoom out), VIEWPORT=1600x1000x1, PUPPETEER_MODULE
//
// The page runs with window.__roztTestHooks, so "Go to" reports what the viewers now show in
// window.__roztGoTo (the image's bounds in reference voxels: of the chunks it holds on disk when the
// server reports them, "occupied", else of its whole grid; crosshair, per-plane camera centres
// and zoom, 3D target and zoom). Fails (exit 1) when a pane camera is not at the bounds' centre, a
// plane's zoom does not fit the image (zoom > 0.9 * reference extent / image extent on one of its
// axes), a plane zoomed out although the image already fitted, the crosshair left the reference
// image, or the 3D target is not the centre. Writes OUT_DIR/results.json and a screenshot per image.
const fs = require('fs'), path = require('path');
const puppeteer = require(process.env.PUPPETEER_MODULE || '/home/mahogny/.npm/_npx/668c188756b835f3/node_modules/puppeteer');
const [url, out] = process.argv.slice(2);
if (!url || !out) throw Error('usage: VIEW_URL OUT_DIR');
fs.mkdirSync(out, { recursive: true });
const sleep = ms => new Promise(r => setTimeout(r, ms));
const FILL = 0.9;
(async () => {
  const browser = await puppeteer.launch({ headless: true, executablePath: '/usr/bin/google-chrome',
    args: ['--no-sandbox', '--disable-dev-shm-usage', '--use-angle=vulkan', '--enable-features=Vulkan', '--ignore-gpu-blocklist'] });
  const page = await browser.newPage();
  const [vw, vh, dpr] = (process.env.VIEWPORT || '1600x1000x1').split('x').map(Number);
  await page.setViewport({ width: vw, height: vh, deviceScaleFactor: dpr || 1 });
  await page.evaluateOnNewDocument(() => { window.__roztTestHooks = true; });
  await page.goto(url, { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('.image-layer-card', { timeout: 180000 });
  await sleep(15000);
  const titles = await page.evaluate(() => [...document.querySelectorAll('.image-layer-card .card-title')].map(t => t.textContent.trim()));
  const wanted = process.env.LAYERS ? process.env.LAYERS.split(',') : titles.slice(-3);
  if (process.env.REQUIRE_OCCUPIED) console.log('requiring occupied (data-chunk) bounds');
  const results = [], failures = [];
  const near = (a, b) => Math.abs(a - b) <= 1e-6 * Math.max(1, Math.abs(a), Math.abs(b));
  const axes = { xy: [0, 1], xz: [0, 2], yz: [1, 2] };
  // ZOOM_IN=N: wheel every pane in N steps first, so "Go to" has to zoom out to fit.
  if (Number(process.env.ZOOM_IN || 0) > 0) {
    const panes = await page.evaluate(() => [...document.querySelectorAll('.pane')].map(p => p.getBoundingClientRect()).filter(r => r.width > 100 && r.height > 100).map(r => [r.left + r.width / 2, r.top + r.height / 2]));
    for (const [x, y] of panes) { await page.mouse.move(x, y); for (let i = 0; i < Number(process.env.ZOOM_IN); i++) { await page.mouse.wheel({ deltaY: -120 }); await sleep(60); } }
    await sleep(3000);
  }
  // The zoom each plane's pane shows ("0.52×" in its corner), before the first "Go to".
  let zoomBefore = await page.evaluate(() => {
    const zoom = {};
    for (const p of document.querySelectorAll('.pane')) {
      const label = p.querySelector('.pane-label'), key = label && label.textContent.trim().toLowerCase();
      const shown = /^([0-9.]+)×$/.exec((p.querySelector('.pane-zoom') || {}).textContent || '');
      if (/^(xy|xz|yz)$/.test(key) && shown && !(key in zoom)) zoom[key] = Number(shown[1]);
    }
    return Object.keys(zoom).length ? zoom : null;
  });
  console.log('zoom before', JSON.stringify(zoomBefore));
  for (const name of wanted) {
    const before = await page.evaluate(() => window.__roztGoTo || null);
    const clicked = await page.evaluate(name => {
      const card = [...document.querySelectorAll('.image-layer-card')].find(c => c.querySelector('.card-title')?.textContent.trim() === name);
      if (!card) return 'no card';
      const menu = card.querySelector('details.layer-info-menu');
      menu.open = true;
      const button = [...menu.querySelectorAll('button')].find(b => b.textContent.trim() === 'Go to');
      if (!button) return 'no Go to button';
      button.click();
      return menu.open ? 'menu stayed open' : 'ok';
    }, name);
    await sleep(8000);
    const report = await page.evaluate(() => window.__roztGoTo || null);
    const row = { name, clicked, report, zoomBefore };
    results.push(row);
    await page.screenshot({ path: path.join(out, `goto-${results.length}.png`) });
    if (clicked !== 'ok' || !report || report === before) { failures.push(`${name}: ${clicked}, report ${report ? 'unchanged' : 'missing'}`); continue; }
    const [lo, hi] = report.bounds, centre = lo.map((v, i) => 0.5 * (v + hi[i])), extent = lo.map((v, i) => hi[i] - v);
    for (const [plane, [h, v]] of Object.entries(axes)) {
      const camera = report.cameras[plane], zoom = report.zoom2d[plane];
      if (!near(camera[h], centre[h]) || !near(camera[v], centre[v])) failures.push(`${name}: ${plane} camera ${camera} not at centre ${centre}`);
      for (const a of [h, v]) if (extent[a] > 0 && zoom > FILL * report.shape[a] / extent[a] * (1 + 1e-9)) failures.push(`${name}: ${plane} zoom ${zoom} does not fit axis ${a}`);
      if (zoomBefore) {
        const fitted = [h, v].every(a => !(extent[a] > 0) || zoomBefore[plane] <= FILL * report.shape[a] / extent[a]);
        // The pane label rounds to two decimals.
        if (zoomBefore[plane] === undefined) continue;
        if (fitted && Math.abs(zoom - zoomBefore[plane]) > 0.006 * Math.max(1, zoom)) failures.push(`${name}: ${plane} zoom changed ${zoomBefore[plane]} -> ${zoom} although the image fitted`);
      }
    }
    if (process.env.REQUIRE_OCCUPIED && !report.occupied) failures.push(`${name}: bounds are the whole grid, not the data chunks`);
    for (let a = 0; a < 3; a++) {
      if (report.focus[a] < 0 || report.focus[a] > report.shape[a]) failures.push(`${name}: crosshair ${report.focus} outside the reference image`);
      if (!near(report.volumeFocus[a], centre[a])) failures.push(`${name}: 3D target ${report.volumeFocus} not at centre ${centre}`);
    }
    zoomBefore = report.zoom2d;
  }
  fs.writeFileSync(path.join(out, 'results.json'), JSON.stringify({ titles, results, failures }, null, 1));
  console.log(JSON.stringify(results.map(r => ({ name: r.name, clicked: r.clicked, occupied: r.report && r.report.occupied, bounds: r.report && r.report.bounds, zoom2d: r.report && r.report.zoom2d, volumeZoom: r.report && r.report.volumeZoom })), null, 1));
  console.log(failures.length ? 'FAIL\n' + failures.join('\n') : 'PASS');
  await browser.close();
  process.exit(failures.length ? 1 : 0);
})().catch(e => { console.error(e); process.exit(1); });
