// Real-browser check that the 3D view reaches every placed layer of a scene: the orbit target
// (Shift-drag pan) and the zoom are not clamped to the reference volume.
//
//   node scripts/test_volume_scene_reach_browser.cjs 'http://HOST:PORT/?sharedView=sv_...' OUT_DIR
//   env: ZOOM_OUT_EVENTS=140 (wheel events; each scales the eye distance by ~1.019), SETTLE_MS=7000,
//        PUPPETEER_MODULE
//
// Zooms the 3D pane out so the scene fits, then for every layer (identified by its display colour,
// the shared view's enabled channel colours; layers need distinct colours) Shift-drags the layer's
// pixel centroid to the pane centre and checks that the layer now covers the pane centre. Fails
// (exit 1) when some layer is not visible once zoomed out or cannot be brought to the centre. Writes OUT_DIR/results.json and screenshots.
const fs = require('fs'), path = require('path');
const puppeteer = require(process.env.PUPPETEER_MODULE || '/home/mahogny/.npm/_npx/668c188756b835f3/node_modules/puppeteer');
const [url, out] = process.argv.slice(2);
if (!url || !out) throw Error('usage: VIEW_URL OUT_DIR');
fs.mkdirSync(out, { recursive: true });
const settleMs = Number(process.env.SETTLE_MS || 7000);
const sleep = ms => new Promise(r => setTimeout(r, ms));
(async () => {
  const browser = await puppeteer.launch({ headless: true, executablePath: '/usr/bin/google-chrome',
    args: ['--no-sandbox', '--disable-dev-shm-usage', '--use-angle=vulkan', '--enable-features=Vulkan', '--ignore-gpu-blocklist'] });
  const page = await browser.newPage();
  await page.setViewport({ width: 1600, height: 1000 });
  const token = (url.match(/sharedView=([^&]+)/) || [])[1];
  await page.goto(url, { waitUntil: 'domcontentloaded' });
  const view = token ? await page.evaluate(async t => { try { return await (await fetch('/v1/shared-views/' + t)).json(); } catch (e) { return null; } }, token) : null;
  const snapshot = view && ((view.view && view.view.snapshot) || view.snapshot);
  const colours = [];
  if (snapshot) for (const c of snapshot.scene.channels) if (c.enabled && !colours.some(k => k.layer === c.layerKey)) colours.push({ layer: c.layerKey, rgb: c.color });
  await sleep(15000);
  const pane = await page.evaluate(() => {
    for (const p of document.querySelectorAll('.pane')) { const l = p.querySelector('.pane-label'); if (l && l.textContent.trim() === '3D') { const r = p.getBoundingClientRect(); return [r.left, r.top, r.width, r.height]; } }
    return null;
  });
  if (!pane) throw Error('no 3D pane in this layout');
  const centre = [pane[0] + pane[2] / 2, pane[1] + pane[3] / 2];
  // Classify the pane's pixels from a screenshot (the 3D frame may be an image or a canvas).
  const classify = async name => {
    const file = path.join(out, name + '.png');
    await page.screenshot({ path: file, clip: { x: pane[0], y: pane[1], width: pane[2], height: pane[3] } });
    return page.evaluate(async (b64, colours) => {
      const img = await createImageBitmap(await (await fetch('data:image/png;base64,' + b64)).blob());
      const c = document.createElement('canvas'); c.width = img.width; c.height = img.height;
      const g = c.getContext('2d'); g.drawImage(img, 0, 0); const d = g.getImageData(0, 0, c.width, c.height).data;
      const w = c.width, h = c.height, norm = v => { const m = Math.max(...v, 1e-6); return v.map(x => x / m); };
      const refs = colours.map(k => norm(k.rgb));
      const any = colours.map(() => 0), centre = colours.map(() => 0), sx = colours.map(() => 0), sy = colours.map(() => 0);
      for (let y = 0; y < h; y++) for (let x = 0; x < w; x++) {
        // Skip the orientation inset in the bottom-right corner.
        if (x > w * 0.75 && y > h * 0.65) continue;
        const i = 4 * (y * w + x); if (Math.max(d[i], d[i + 1], d[i + 2]) <= 50) continue;
        const v = norm([d[i], d[i + 1], d[i + 2]]); let best = -1, bestD = 0.25;
        refs.forEach((r, k) => { const dd = Math.max(...[0, 1, 2].map(a => Math.abs(r[a] - v[a]))); if (dd < bestD) { bestD = dd; best = k; } });
        if (best < 0) continue;
        any[best]++; sx[best] += x; sy[best] += y;
        if (Math.abs(x - w / 2) < w / 8 && Math.abs(y - h / 2) < h / 8) centre[best]++;
      }
      return { any, centre, centroids: any.map((n, k) => n ? [sx[k] / n, sy[k] / n] : null) };
    }, fs.readFileSync(file).toString('base64'), colours);
  };
  const results = [];
  results.push({ step: 'start', ...(await classify('start')) });
  await page.mouse.move(centre[0], centre[1]);
  for (let i = 0; i < Number(process.env.ZOOM_OUT_EVENTS || 140); i++) { await page.mouse.wheel({ deltaY: 100 }); await sleep(15); }
  await sleep(settleMs);
  const zoomed = await classify('zoomed-out'); results.push({ step: 'zoomed-out', ...zoomed });
  const brought = [];
  for (const [k, c] of colours.entries()) {
    const now = await classify('before-' + k);
    const at = now.centroids[k];
    if (!at) { brought.push({ layer: c.layer, centre: 0, visible: 0 }); continue; }
    await page.keyboard.down('Shift');
    await page.mouse.move(pane[0] + at[0], pane[1] + at[1]); await page.mouse.down();
    await page.mouse.move(centre[0], centre[1], { steps: 15 }); await page.mouse.up();
    await page.keyboard.up('Shift');
    await sleep(settleMs);
    const r = await classify('layer-' + k); results.push({ step: 'layer-' + k, ...r });
    brought.push({ layer: c.layer, visible: zoomed.any[k], centre: r.centre[k] });
    console.log(JSON.stringify(brought[brought.length - 1]));
  }
  // The 3D view renders whole volumes, so once zoomed out every layer must be visible and each
  // must be reachable at the pane centre.
  const unreached = brought.filter(b => b.visible < 50 || b.centre < 100).map(b => b.layer);
  const summary = { colours: colours.map(c => c.layer), zoomedOutPixels: zoomed.any, brought, unreached };
  console.log(JSON.stringify(summary));
  fs.writeFileSync(path.join(out, 'results.json'), JSON.stringify({ summary, results }, null, 1));
  await browser.close();
  const ok = colours.length > 0 && unreached.length === 0;
  console.log(ok ? 'PASS' : 'FAIL');
  process.exit(ok ? 0 : 1);
})();
