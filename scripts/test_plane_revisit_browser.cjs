// Real-browser revisit check for the 2D panes: data that left the view stays cached.
//
//   node scripts/test_plane_revisit_browser.cjs 'http://HOST:PORT/?sharedView=sv_...' OUT_DIR
//   env: PANES=xz,yz,xy (order), PANPX=60 (pan step in pixels), UNLINK=1 (turn off Linked cursor),
//        PUPPETEER_MODULE (path of the puppeteer package)
//
// Per pane: zoom in 4 wheel steps, pan away 4 steps, back 4 steps, away again, home again, zoom out
// 4 steps and in again. With localStorage["rozt.debug"] set, window.__roztRendererDiagnostics()
// supplies texture, decoded-tile and block-cache counters after every phase. Fails (exit 1) when a
// pan revisit (back/again/home) requests any source or tile data or uploads any texture, or when
// any pan makes another pane load a slice (a pan must not move the shared crosshair); zoom
// revisits are reported (a level change can legitimately pick another pyramid level).
// Writes OUT_DIR/results.json and a screenshot per phase.
const fs = require('fs'), path = require('path');
const puppeteer = require(process.env.PUPPETEER_MODULE || '/home/mahogny/.npm/_npx/668c188756b835f3/node_modules/puppeteer');
const [url, out] = process.argv.slice(2);
fs.mkdirSync(out, { recursive: true });
const sleep = ms => new Promise(r => setTimeout(r, ms));
(async () => {
  const browser = await puppeteer.launch({ headless: true, executablePath: '/usr/bin/google-chrome',
    args: ['--no-sandbox', '--disable-dev-shm-usage', '--use-angle=vulkan', '--enable-features=Vulkan', '--ignore-gpu-blocklist'] });
  const page = await browser.newPage();
  await page.setViewport({ width: 1600, height: 1000 });
  await page.evaluateOnNewDocument(() => { try { localStorage.setItem('rozt.debug', '1'); } catch (e) { } });
  let inflight = 0, phase = 'open'; const log = []; const reqs = new Map();
  const tracked = u => /\/portable\/(chunks|source-chunks|source-plan)|\/source-chunks\//.test(u);
  page.on('request', r => { if (tracked(r.url())) { inflight++; reqs.set(r, { t: Date.now(), url: r.url().replace(/^https?:\/\/[^/]+/, '').replace(/\?.*/, ''), phase }); } });
  const done = (r, st) => { const e = reqs.get(r); if (!e) return; inflight--; e.status = st; e.ms = Date.now() - e.t; try { e.fromCache = r.response() ? r.response().fromCache() : null } catch { } log.push(e); };
  page.on('requestfinished', r => done(r, r.response() && r.response().status()));
  page.on('requestfailed', r => done(r, 'failed'));
  const busy = () => page.evaluate(() => [...document.querySelectorAll('*')].some(e => e.childElementCount === 0 && /Updating|Loading/.test(e.textContent || '') && e.getBoundingClientRect().width > 0));
  const diag = async () => { const t = await page.evaluate(() => window.__roztRendererDiagnostics ? window.__roztRendererDiagnostics() : null); try { return JSON.parse(t); } catch { return null; } };
  const counters = d => d ? { texHits: d.textureHits, texMisses: d.textureMisses, texUploads: d.textureUploads, texEvictions: d.evictions, gpuBytes: (d.frames && d.frames.length ? d.frames[d.frames.length - 1].gpuBytes : undefined), planeCache: d.cpuCache && d.cpuCache.raw, block: d.blockCache } : null;
  const results = [];
  const settle = async (name, from = Date.now()) => {
    const s = Date.now(); let quietSince = null;
    while (Date.now() - s < 180000) {
      const b = await busy();
      if (!b && inflight === 0) { quietSince = quietSince || Date.now(); if (Date.now() - quietSince >= 1200) break; } else quietSince = null;
      await sleep(100);
    }
    const d = counters(await diag());
    const n = log.filter(e => e.phase === name);
    const r = { phase: name, settle_ms: (quietSince || Date.now()) - from, requests: n.length, urls: n.map(e => e.url.split('/').slice(-3).join('/')).slice(0, 6), counters: d };
    results.push(r);
    console.log(JSON.stringify({ phase: r.phase, ms: r.settle_ms, requests: r.requests, texUploads: d && d.texUploads, texEvictions: d && d.texEvictions, blockMisses: d && d.block && d.block.misses, blockEvictions: d && d.block && d.block.evictions, planeEvictions: d && d.planeCache && d.planeCache.evictions }));
    await page.screenshot({ path: path.join(out, name + '.png') });
    return r;
  };
  const t0 = Date.now();
  await page.goto(url, { waitUntil: 'domcontentloaded' });
  await sleep(3000);
  await settle('open', t0);
  // Pure pans: turn "Centre zoom" off so a drag pans the pane instead of moving the shared crosshair.
  await page.evaluate((unlink) => { const l = [...document.querySelectorAll('label')].find(l => /Centre zoom/.test(l.textContent)); const c = l && l.querySelector('input'); if (c && c.checked) c.click(); if (unlink) { const m = [...document.querySelectorAll('label')].find(l => /Linked cursor/.test(l.textContent)); const k = m && m.querySelector('input'); if (k && k.checked) k.click(); } }, !!process.env.UNLINK);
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
  const revisitPhases = [];
  for (const which of (process.env.PANES || 'xz,yz,xy').split(',')) {
    const p = named[which]; const c = [p[0] + p[2] / 2, p[1] + p[3] / 2];
    // Lit pixels of this pane on the WebGL canvas (preserveDrawingBuffer): sampled 40 ms after an
    // input and again once settled, to catch a pane that goes blank while new data arrives.
    const lit = () => page.evaluate(rect => {
      const canvas = [...document.querySelectorAll('canvas')].find(c => { const r = c.getBoundingClientRect(); return r.width > 600 && r.height > 600; });
      if (!canvas) return null;
      const r = canvas.getBoundingClientRect(), sx = canvas.width / r.width, sy = canvas.height / r.height;
      const w = Math.floor(rect[2] * sx), h = Math.floor(rect[3] * sy);
      const c2 = document.createElement('canvas'); c2.width = w; c2.height = h;
      const g = c2.getContext('2d'); g.drawImage(canvas, (rect[0] - r.left) * sx, (rect[1] - r.top) * sy, w, h, 0, 0, w, h);
      const d = g.getImageData(0, 0, w, h).data; let n = 0;
      for (let i = 0; i < d.length; i += 4) if (Math.max(d[i], d[i + 1], d[i + 2]) > 30) n++;
      return n;
    }, p);
    const step = async (name, fn, revisit) => {
      phase = which + ':' + name; await fn(); await sleep(40); const early = await lit();
      const r = await settle(phase); r.litEarly = early; r.litSettled = await lit();
      if (r.litSettled > 1000 && early !== null && early < 0.5 * r.litSettled) console.log('BLANKISH', phase, early, r.litSettled);
      if (revisit) revisitPhases.push(r);
    };
    const drag = (dx, dy) => async () => { await page.mouse.move(c[0], c[1]); await page.mouse.down(); await page.mouse.move(c[0] + dx, c[1] + dy, { steps: 12 }); await page.mouse.up(); };
    const wheel = d => async () => { await page.mouse.move(c[0], c[1]); await page.mouse.wheel({ deltaY: d }); };
    for (let i = 1; i <= 4; i++) await step('zoom' + i, wheel(-400), false);
    const P = Number(process.env.PANPX || 60); const pans = [[P, 0], [P, 0], [0, Math.round(P * 0.7)], [0, Math.round(P * 0.7)]];
    for (const [i, [dx, dy]] of pans.entries()) await step('away' + (i + 1), drag(dx, dy), false);
    for (const [i, [dx, dy]] of [...pans].reverse().entries()) await step('back' + (i + 1), drag(-dx, -dy), true);
    for (const [i, [dx, dy]] of pans.entries()) await step('again' + (i + 1), drag(dx, dy), true);
    for (const [i, [dx, dy]] of [...pans].reverse().entries()) await step('home' + (i + 1), drag(-dx, -dy), true);
    for (let i = 1; i <= 4; i++) await step('out' + i, wheel(400), true);
    for (let i = 1; i <= 4; i++) await step('in' + i, wheel(-400), true);
    for (let i = 1; i <= 4; i++) await step('reset' + i, wheel(400), true);
  }
  // Plane-slice requests (GET .../source-chunks/LEVEL/CH/T/PLANE/CUT) of a plane other than the
  // panned one, during any pan phase.
  const otherPaneRequests = log.filter(e => /:(away|back|again|home)\d$/.test(e.phase)).filter(e => {
    const m = e.url.match(/source-chunks\/\d+\/\d+\/\d+\/(xy|xz|yz)\/\d+$/);
    return m && m[1] !== e.phase.split(':')[0];
  }).map(e => e.phase + ' ' + e.url.split('/').slice(-2).join('/'));
  console.log('other-pane slice requests during pans:', otherPaneRequests.length, JSON.stringify(otherPaneRequests.slice(0, 10)));
  const panRevisits = revisitPhases.filter(r => /:(back|again|home)\d$/.test(r.phase));
  const uploadsDuring = r => { const i = results.indexOf(r); const before = results[i - 1] && results[i - 1].counters, after = r.counters; return before && after ? after.texUploads - before.texUploads : 0; };
  const panRequests = panRevisits.reduce((n, r) => n + r.requests, 0);
  const panUploads = panRevisits.reduce((n, r) => n + uploadsDuring(r), 0);
  const zoomRevisits = revisitPhases.filter(r => !panRevisits.includes(r));
  const zoomRequests = zoomRevisits.reduce((n, r) => n + r.requests, 0);
  const last = results[results.length - 1].counters || {};
  const block = last.block || {};
  console.log(JSON.stringify({ panRevisitPhases: panRevisits.length, panRevisitRequests: panRequests, panRevisitTextureUploads: panUploads, zoomRevisitPhases: zoomRevisits.length, zoomRevisitRequests: zoomRequests, textureHits: last.texHits, textureMisses: last.texMisses, textureEvictions: last.texEvictions, blockHits: block.hits, blockMisses: block.misses, blockEvictions: block.evictions, blockBytes: block.bytes, blockBudget: block.budgetBytes, planeCache: last.planeCache }));
  const blankish = results.filter(r => r.litSettled > 1000 && r.litEarly !== null && r.litEarly !== undefined && r.litEarly < 0.5 * r.litSettled).map(r => r.phase);
  console.log('phases where the pane had under half its final lit pixels 40 ms after the input:', JSON.stringify(blankish));
  const ok = panRequests === 0 && panUploads === 0 && otherPaneRequests.length === 0;
  console.log(ok ? 'PASS' : 'FAIL');
  fs.writeFileSync(path.join(out, 'results.json'), JSON.stringify({ results, log }, null, 1));
  await browser.close();
  process.exit(ok ? 0 : 1);
})();
