// Real-browser check that 2D navigation reaches every placed layer of a scene, not only the
// reference volume: panning and zooming must not be clamped to the reference volume's bounds.
//
//   node scripts/test_plane_scene_reach_browser.cjs 'http://HOST:PORT/?sharedView=sv_...' OUT_DIR
//   env: PANE=xy|xz|yz (default xy), STEPS=12, STEP_PX=250, ZOOM_OUT_STEPS=3, PUPPETEER_MODULE
//
// Sweeps the pane's camera right, left and back in drag steps, then zooms out a few wheel steps.
// Then, for every layer: drag that layer's pixels to the pane centre, zoom in about the centre and
// check that it fills the centre, and zoom out again. Lit pixels are classified by the display
// colour of each layer (the shared view's enabled channel colours; layers need distinct colours).
// Fails (exit 1) when a layer visible in the zoomed-out slice cannot be brought to the pane centre,
// when no layer is visible, or when a pan or zoom changed the shared crosshair. Writes OUT_DIR/results.json and
// screenshots.
const fs = require('fs'), path = require('path');
const puppeteer = require(process.env.PUPPETEER_MODULE || '/home/mahogny/.npm/_npx/668c188756b835f3/node_modules/puppeteer');
const [url, out] = process.argv.slice(2);
if (!url || !out) throw Error('usage: VIEW_URL OUT_DIR');
fs.mkdirSync(out, { recursive: true });
const which = process.env.PANE || 'xy';
const steps = Number(process.env.STEPS || 12), stepPx = Number(process.env.STEP_PX || 250);
const sleep = ms => new Promise(r => setTimeout(r, ms));
(async () => {
  const browser = await puppeteer.launch({ headless: true, executablePath: '/usr/bin/google-chrome',
    args: ['--no-sandbox', '--disable-dev-shm-usage', '--use-angle=vulkan', '--enable-features=Vulkan', '--ignore-gpu-blocklist'] });
  const page = await browser.newPage();
  await page.setViewport({ width: 1600, height: 1000 });
  await page.evaluateOnNewDocument(() => { try { localStorage.setItem('rozt.debug', '1'); } catch (e) { } });
  const token = (url.match(/sharedView=([^&]+)/) || [])[1];
  await page.goto(url, { waitUntil: 'domcontentloaded' });
  const view = token ? await page.evaluate(async t => { try { return await (await fetch('/v1/shared-views/' + t, { credentials: 'include' })).json(); } catch (e) { return null; } }, token) : null;
  await sleep(12000);
  // Panes by their plane label (.pane-label: XY, XZ, YZ or 3D); the first of each.
  const named = await page.evaluate(() => {
    const out = {};
    for (const pane of document.querySelectorAll('.pane')) {
      const r = pane.getBoundingClientRect(); if (r.width < 100) continue;
      const label = pane.querySelector('.pane-label');
      const key = label && /^(XY|XZ|YZ)$/.test(label.textContent.trim()) && label.textContent.trim().toLowerCase();
      if (key && !out[key]) out[key] = [r.left, r.top, r.width, r.height];
    }
    return out;
  });
  const pane = named[which];
  if (!pane) throw Error('no ' + which + ' pane in this layout');
  const centre = [pane[0] + pane[2] / 2, pane[1] + pane[3] / 2];
  const status = () => page.evaluate(() => (document.body.innerText.match(/crosshair ([0-9]+) ([0-9]+) ([0-9]+)/) || []).slice(1).join(' '));
  // Display colour of each layer: its enabled channel's colour in the shared view.
  const colours = [];
  const snapshot = view && ((view.view && view.view.snapshot) || view.snapshot);
  if (snapshot) {
    for (const c of snapshot.scene.channels) if (c.enabled && !colours.some(k => k.layer === c.layerKey)) colours.push({ layer: c.layerKey, rgb: c.color });
  }
  const lit = () => page.evaluate((rect, colours) => {
    const canvas = [...document.querySelectorAll('canvas')].find(c => { const r = c.getBoundingClientRect(); return r.width > 600 && r.height > 600; });
    const r = canvas.getBoundingClientRect(), sx = canvas.width / r.width, sy = canvas.height / r.height;
    const w = Math.floor(rect[2] * sx), h = Math.floor(rect[3] * sy);
    const c2 = document.createElement('canvas'); c2.width = w; c2.height = h;
    const g = c2.getContext('2d'); g.drawImage(canvas, (rect[0] - r.left) * sx, (rect[1] - r.top) * sy, w, h, 0, 0, w, h);
    const d = g.getImageData(0, 0, w, h).data; let n = 0, centre = 0;
    const centreBy = colours.map(() => 0), anyBy = colours.map(() => 0), sumX = colours.map(() => 0), sumY = colours.map(() => 0);
    const norm = v => { const m = Math.max(...v, 1e-6); return v.map(x => x / m); };
    const refs = colours.map(c => norm(c.rgb));
    for (let y = 0; y < h; y++) for (let x = 0; x < w; x++) {
      const i = 4 * (y * w + x); const m = Math.max(d[i], d[i + 1], d[i + 2]);
      if (m <= 40) continue;
      n++; const inCentre = Math.abs(x - w / 2) < w / 4 && Math.abs(y - h / 2) < h / 4; if (inCentre) centre++;
      const v = norm([d[i], d[i + 1], d[i + 2]]);
      let best = -1, bestD = 0.2;
      refs.forEach((r, k) => { const dd = Math.max(Math.abs(r[0] - v[0]), Math.abs(r[1] - v[1]), Math.abs(r[2] - v[2])); if (dd < bestD) { bestD = dd; best = k; } });
      if (best >= 0) { anyBy[best]++; sumX[best] += x / sx; sumY[best] += y / sy; if (inCentre) centreBy[best]++; }
    }
    const centroids = anyBy.map((k, i) => k ? [rect[0] + sumX[i] / k, rect[1] + sumY[i] / k] : null);
    return { lit: n, centreLit: centre, centreBy, anyBy, centroids, hash: Array.from(d.filter((_, i) => i % 4093 === 0)).join(',') };
  }, pane, colours);
  const screenshot = name => page.screenshot({ path: path.join(out, name + '.png') });
  console.log('layer colours', JSON.stringify(colours), view ? '' : '(shared view not readable)');
  const results = []; const crosshair0 = await status();
  const record = async name => { await sleep(1500); const r = { step: name, crosshair: await status(), ...(await lit()) }; results.push(r); await screenshot(name); console.log(JSON.stringify({ step: r.step, crosshair: r.crosshair, lit: r.lit, centreByLayer: r.centreBy })); return r; };
  await record('start');
  const drag = async dx => { await page.mouse.move(centre[0], centre[1]); await page.mouse.down(); await page.mouse.move(centre[0] + dx, centre[1], { steps: 10 }); await page.mouse.up(); };
  let unmoved = 0, prev = results[0];
  for (let i = 1; i <= steps; i++) { await drag(-stepPx); const r = await record('right' + i); if (r.hash === prev.hash) unmoved++; prev = r; }
  for (let i = 1; i <= 2 * steps; i++) { await drag(stepPx); const r = await record('left' + i); if (r.hash === prev.hash) unmoved++; prev = r; }
  for (let i = 1; i <= steps; i++) { await drag(-stepPx); await record('return' + i); }
  for (let i = 1; i <= Number(process.env.ZOOM_OUT_STEPS || 3); i++) { await page.mouse.move(centre[0], centre[1]); await page.mouse.wheel({ deltaY: 400 }); }
  const zoomed = await record('zoomed-out');
  const zoomOutSteps = Number(process.env.ZOOM_OUT_STEPS || 3);
  // Bring each layer to the pane centre: at the zoomed-out scale drag its pixel centroid to the
  // centre, zoom in about the centre, then zoom out again for the next layer.
  const brought = [];
  for (const [k, c] of colours.entries()) {
    const now = await lit();
    const at = now.centroids[k];
    if (!at) { brought.push({ layer: c.layer, centre: 0 }); continue; }
    await page.mouse.move(at[0], at[1]); await page.mouse.down(); await page.mouse.move(centre[0], centre[1], { steps: 12 }); await page.mouse.up();
    for (let i = 1; i <= zoomOutSteps; i++) { await page.mouse.move(centre[0], centre[1]); await page.mouse.wheel({ deltaY: -400 }); }
    const r = await record('layer-' + k);
    brought.push({ layer: c.layer, centre: r.centreBy[k] });
    for (let i = 1; i <= zoomOutSteps; i++) { await page.mouse.move(centre[0], centre[1]); await page.mouse.wheel({ deltaY: 400 }); }
    await sleep(1500);
  }
  const crosshairMoved = results.filter(r => r.crosshair !== crosshair0).map(r => r.step);
  const reachedCentre = colours.map((c, k) => ({ layer: c.layer, sweepSteps: results.filter(r => r.centreBy[k] > 200).length, zoomedOutPixels: zoomed.anyBy[k], broughtToCentre: brought[k] && brought[k].centre }));
  // A layer that this pane's slice does not cut (e.g. YZ through one of several volumes placed side
  // by side along x) is reported, not required; every layer the zoomed-out slice shows must be
  // reachable at the pane centre.
  const notInSlice = reachedCentre.filter(r => r.zoomedOutPixels < 50).map(r => r.layer);
  const unreached = reachedCentre.filter(r => r.zoomedOutPixels >= 50 && !(r.broughtToCentre > 200)).map(r => r.layer);
  const summary = { reachedCentre, unreached, notInSlice, unmovedSteps: unmoved, crosshairMoved, zoomedOutLit: zoomed.lit, steps: results.length };
  console.log(JSON.stringify(summary));
  fs.writeFileSync(path.join(out, 'results.json'), JSON.stringify({ summary, results }, null, 1));
  await browser.close();
  const ok = colours.length > notInSlice.length && unreached.length === 0 && crosshairMoved.length === 0;
  console.log(ok ? 'PASS' : 'FAIL');
  process.exit(ok ? 0 : 1);
})();
