// Real-browser check that a view with many image instances (whole-organ views: one instance per
// piece, 76-90 of them, beyond the former 64-instance bound) restores completely: no request of
// the restore fails, the sidebar lists one image layer per instance, and every 2D pane and the 3D
// pane draw content. A restored layout without a 3D pane (e.g. the 2x2 review) is checked as
// restored, then switched to the single 3D layout for the 3D check.
//
//   node scripts/test_many_instances_browser.cjs 'http://HOST:PORT/?sharedView=sv_...' OUT_DIR
//   env: EXPECT=N (instances; default: the shared view's count), WAIT_MS=180000 (restore and
//        render timeout), MIN_LIT=0.003 (lit fraction a pane must reach at
//        least once; a thin organ seen edge-on in XZ lights well under 1 %), IGNORE_URLS (regex of
//        request URLs whose failures are not counted; default /search-status/, which depends on
//        the server's search configuration, not on the view), PUPPETEER_MODULE
//
// Lit pixels are counted on screenshots of each pane (max RGB channel above 50; the pane label
// corner is skipped), so server-rendered 3D images and WebGL 2D canvases are treated alike.
// Fails (exit 1) when a /v1 request answers 4xx/5xx (other than 409/429/503 back-pressure), the
// page reports the instance bound, fewer layers than instances are listed, or a pane stays dark.
// Writes OUT_DIR/results.json and OUT_DIR/page.png.
const fs = require('fs'), path = require('path');
const puppeteer = require(process.env.PUPPETEER_MODULE || '/home/mahogny/.npm/_npx/668c188756b835f3/node_modules/puppeteer');
const [url, out] = process.argv.slice(2);
if (!url || !out) throw Error('usage: VIEW_URL OUT_DIR');
fs.mkdirSync(out, { recursive: true });
const waitMs = Number(process.env.WAIT_MS || 180000);
const minLit = Number(process.env.MIN_LIT || 0.003);
const ignore = new RegExp(process.env.IGNORE_URLS || '/search-status/');
const sleep = ms => new Promise(r => setTimeout(r, ms));
(async () => {
  const browser = await puppeteer.launch({ headless: true, executablePath: '/usr/bin/google-chrome',
    args: ['--no-sandbox', '--disable-dev-shm-usage', '--use-angle=vulkan', '--enable-features=Vulkan', '--ignore-gpu-blocklist'] });
  const page = await browser.newPage();
  await page.setViewport({ width: 1600, height: 1000 });
  const failures = [];
  page.on('response', r => {
    const u = r.url();
    if (/\/v1\//.test(u) && !ignore.test(u) && r.status() >= 400 && ![409, 429, 503].includes(r.status())) {
      r.text().then(t => failures.push({ status: r.status(), url: u, body: t.slice(0, 300) })).catch(() => failures.push({ status: r.status(), url: u }));
    }
  });
  const t0 = Date.now();
  await page.goto(url, { waitUntil: 'domcontentloaded' });
  const token = (url.match(/sharedView=([^&]+)/) || [])[1];
  const view = token ? await page.evaluate(async t => { try { return await (await fetch('/v1/shared-views/' + t)).json(); } catch (e) { return null; } }, token) : null;
  const snapshot = view && ((view.view && view.view.snapshot) || view.snapshot);
  const expected = Number(process.env.EXPECT || (snapshot ? snapshot.imageInstances.length : 0));
  if (!expected) throw Error('no instance count (pass EXPECT=N)');
  const layerCount = () => page.evaluate(() => document.querySelectorAll('button[aria-label="Show or hide image layer settings"]').length);
  const panes = () => page.evaluate(() => {
    const found = {};
    for (const p of document.querySelectorAll('.pane')) {
      const r = p.getBoundingClientRect(); if (r.width < 100 || r.height < 100) continue;
      const l = p.querySelector('.pane-label'); const key = l && l.textContent.trim();
      if (/^(XY|XZ|YZ|3D)$/.test(key) && !found[key]) found[key] = [r.left, r.top, r.width, r.height];
    }
    return found;
  });
  const litFraction = async (rect, name) => {
    const file = path.join(out, name + '.png');
    await page.screenshot({ path: file, clip: { x: rect[0], y: rect[1], width: rect[2], height: rect[3] } });
    return page.evaluate(async b64 => {
      const img = await createImageBitmap(await (await fetch('data:image/png;base64,' + b64)).blob());
      const c = document.createElement('canvas'); c.width = img.width; c.height = img.height;
      const g = c.getContext('2d'); g.drawImage(img, 0, 0); const d = g.getImageData(0, 0, c.width, c.height).data;
      let lit = 0, n = 0;
      for (let y = 0; y < c.height; y++) for (let x = 0; x < c.width; x++) {
        if (x < 60 && y < 30) continue; // pane label
        if (x > c.width * 0.75 && y > c.height * 0.65) continue; // orientation inset / scale bar
        n++; const i = 4 * (y * c.width + x); if (Math.max(d[i], d[i + 1], d[i + 2]) > 50) lit++;
      }
      return lit / Math.max(n, 1);
    }, fs.readFileSync(file).toString('base64'));
  };
  let layers = 0, lit = {}, found = {}, bodyError = null;
  const settle = async (keys, tag) => {
    while (Date.now() - t0 < waitMs) {
      await sleep(5000);
      layers = await layerCount();
      bodyError = await page.evaluate(() => (document.body.innerText.match(/[^\n]*(one to \d+ source instances|at most \d+ (image|enabled)[^\n]*)/) || [null])[0]);
      if (layers < expected) continue;
      found = await panes();
      const now = {};
      for (const [k, rect] of Object.entries(found)) if (!keys || keys.includes(k)) now[k] = await litFraction(rect, tag + '-' + k);
      for (const [k, v] of Object.entries(now)) lit[k] = Math.max(lit[k] || 0, v);
      if (Object.keys(now).length && Object.keys(now).every(k => lit[k] >= minLit)) return;
    }
  };
  await settle(null, 'restored');
  const restoredPanes = Object.keys(found);
  if (layers >= expected && !found['3D']) {
    await page.select('select[aria-label="Pane layout"]', '3d');
    await settle(['3D'], 'layout3d');
  }
  const allPanes = [...new Set([...restoredPanes, ...Object.keys(found)])];
  await page.screenshot({ path: path.join(out, 'page.png') });
  const result = { url, expected, layers, panes: allPanes, lit, requestFailures: failures, pageError: bodyError, seconds: (Date.now() - t0) / 1000 };
  const problems = [];
  if (failures.length) problems.push(`${failures.length} failed /v1 requests`);
  if (bodyError) problems.push('page reports: ' + bodyError);
  if (layers < expected) problems.push(`${layers} of ${expected} layers listed`);
  if (!allPanes.includes('3D')) problems.push('no 3D pane');
  if (!allPanes.some(k => k !== '3D')) problems.push('no 2D pane');
  for (const [k, v] of Object.entries(lit)) if (v < minLit) problems.push(`${k} pane dark (${(100 * v).toFixed(2)} % lit)`);
  result.problems = problems;
  fs.writeFileSync(path.join(out, 'results.json'), JSON.stringify(result, null, 1));
  console.log(JSON.stringify(result));
  await browser.close();
  if (problems.length) { console.error('FAIL: ' + problems.join('; ')); process.exit(1); }
  console.log(`PASS: ${layers} layers, panes ${Object.entries(lit).map(([k, v]) => `${k} ${(100 * v).toFixed(1)}%`).join(', ')}`);
})().catch(e => { console.error(e); process.exit(1); });
