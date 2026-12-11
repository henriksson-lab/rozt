// Real-browser check that a static 2D view keeps its working set: once every pane has settled,
// sitting still must not evict, refetch or re-upload anything.
//
//   node scripts/test_plane_static_browser.cjs 'http://HOST:PORT/?sharedView=sv_...' OUT_DIR
//   env: STEPS=xz:zoom:3,xz:pan:250:0 (after the restored view, one step after another: zoom a
//        pane in by N wheel steps at its centre, or drag-pan it by DX,DY pixels; each step settles
//        and is then held still), PURE_PAN=1 (turn "Centre zoom" off first, so a drag pans the
//        pane instead of moving the shared crosshair), HOLD_MS=60000 (how long to sit still after
//        each step settles), SETTLE_MS=240000 (settle timeout),
//        QUIET_MS=8000 (no requests and no "Loading/Updating" for this long = settled),
//        VIEWPORT=1600x1000x1 (width x height x device pixel ratio),
//        CACHE (?cache= profile for the page, e.g. workstation, or DECODED,BLOCK,GPU MiB as
//        ?cacheMiB=; default: the browser's Auto),
//        PUPPETEER_MODULE (path of the puppeteer package)
//
// The page runs with localStorage["rozt.debug"] so window.__roztRendererDiagnostics() reports
// texture uploads/evictions and block-cache hits/misses/evictions. A view whose working set does
// not fit a cache thrashes: the panes keep requesting source data and uploading textures while
// nothing moves. Fails (exit 1) when, during the hold, any source/tile request is made, any texture
// is uploaded or evicted, or any source block is evicted; when the panes never settle; or when an
// oblique (tilted-layer) pass dropped visible tiles (transport.resliceDroppedTiles), as the former
// per-layer share did after a pan of a side view of a 68-layer view.
// Writes OUT_DIR/results.json and a screenshot per step (loaded and held).
const fs = require('fs'), path = require('path');
const puppeteer = require(process.env.PUPPETEER_MODULE || '/home/mahogny/.npm/_npx/668c188756b835f3/node_modules/puppeteer');
let [url, out] = process.argv.slice(2);
if (!url || !out) throw Error('usage: VIEW_URL OUT_DIR');
if (process.env.CACHE) url += (url.includes('?') ? '&' : '?') + (process.env.CACHE.includes(',') ? 'cacheMiB=' : 'cache=') + process.env.CACHE;
fs.mkdirSync(out, { recursive: true });
const holdMs = Number(process.env.HOLD_MS || 60000);
const settleMs = Number(process.env.SETTLE_MS || 240000);
const quietMs = Number(process.env.QUIET_MS || 8000);
const sleep = ms => new Promise(r => setTimeout(r, ms));
(async () => {
  const browser = await puppeteer.launch({ headless: true, executablePath: '/usr/bin/google-chrome',
    args: ['--no-sandbox', '--disable-dev-shm-usage', '--use-angle=vulkan', '--enable-features=Vulkan', '--ignore-gpu-blocklist'] });
  const page = await browser.newPage();
  let crashed = null;
  page.on('error', e => { crashed = String(e); console.log('PAGE CRASH', crashed); });
  page.on('framenavigated', f => { if (f === page.mainFrame() && phase !== 'open') console.log('NAVIGATED', phase, f.url()); });
  const [vw, vh, dpr] = (process.env.VIEWPORT || '1600x1000x1').split('x').map(Number);
  await page.setViewport({ width: vw, height: vh, deviceScaleFactor: dpr || 1 });
  await page.evaluateOnNewDocument(() => { try { localStorage.setItem('rozt.debug', '1'); } catch (e) { } });
  let inflight = 0, phase = 'open', lastRequestAt = Date.now(); const log = [];
  const tracked = u => /\/portable\/|\/source-chunks\/|\/source-plan/.test(u);
  const starts = new Map();
  page.on('request', r => { if (tracked(r.url())) { inflight++; lastRequestAt = Date.now(); starts.set(r, { t: Date.now(), phase, url: r.url().replace(/^https?:\/\/[^/]+/, '').replace(/\?.*/, '') }); } });
  const done = r => { const e = starts.get(r); if (!e) return; starts.delete(r); inflight--; lastRequestAt = Date.now(); e.ms = Date.now() - e.t; log.push(e); };
  page.on('requestfinished', done); page.on('requestfailed', done);
  const busy = () => page.evaluate(() => [...document.querySelectorAll('*')].some(e => e.childElementCount === 0 && /Updating|Loading/.test(e.textContent || '') && e.getBoundingClientRect().width > 0));
  const diag = async () => { const t = await page.evaluate(() => window.__roztRendererDiagnostics ? window.__roztRendererDiagnostics() : null); try { return JSON.parse(t); } catch { return null; } };
  const counters = d => d ? { resliceDropped: d.transport && d.transport.resliceDroppedTiles, reslicePass: d.transport && d.transport.reslicePass, texUploads: d.textureUploads, texEvictions: d.evictions, texMisses: d.textureMisses,
    gpuBytes: d.frames && d.frames.length ? d.frames[d.frames.length - 1].gpuBytes : undefined, gpuBudget: d.gpuBudgetBytes,
    plane: d.cpuCache && d.cpuCache.raw, block: d.blockCache } : null;
  const t0 = Date.now();
  await page.goto(url, { waitUntil: 'domcontentloaded' });
  await sleep(5000);
  // Settled: data has been requested since `since`, nothing is in flight or "Loading/Updating",
  // and no request started or finished for QUIET_MS.
  const settle = async since => {
    let quietSince = null;
    while (Date.now() - since < settleMs) {
      const b = await busy();
      const started = log.some(e => e.t >= since) || [...starts.values()].length > 0;
      const quietLongEnough = started || Date.now() - since >= 2 * quietMs;
      if (quietLongEnough && !b && inflight === 0 && Date.now() - lastRequestAt >= quietMs) { quietSince = quietSince || Date.now(); if (Date.now() - quietSince >= 1000) return Date.now(); }
      else quietSince = null;
      await sleep(250);
    }
    return null;
  };
  const panes = await page.evaluate(() => {
    const found = {};
    for (const p of document.querySelectorAll('.pane')) {
      const r = p.getBoundingClientRect(); if (r.width < 100 || r.height < 100) continue;
      const l = p.querySelector('.pane-label'); const key = l && l.textContent.trim().toLowerCase();
      if (/^(xy|xz|yz)$/.test(key) && !found[key]) found[key] = [r.left, r.top, r.width, r.height];
    }
    return found;
  });
  if (process.env.PURE_PAN) await page.evaluate(() => { const l = [...document.querySelectorAll('label')].find(l => /Centre zoom/.test(l.textContent)); const c = l && l.querySelector('input'); if (c && c.checked) c.click(); });
  const steps = [['open']].concat((process.env.STEPS || '').split(',').filter(Boolean).map(z => z.split(':')));
  const holds = [];
  for (const [name, kind, a, b] of steps) {
    phase = [name, kind, a, b].filter(x => x !== undefined).join(':') + ':load';
    const since = Date.now();
    if (kind) {
      const p = panes[name]; if (!p) throw Error('no pane ' + name);
      const c = [p[0] + p[2] / 2, p[1] + p[3] / 2];
      await page.mouse.move(c[0], c[1]);
      if (kind === 'zoom') for (let i = 0; i < Number(a); i++) { await page.mouse.wheel({ deltaY: -400 }); await sleep(300); }
      else if (kind === 'pan') { await page.mouse.down(); await page.mouse.move(c[0] + Number(a), c[1] + Number(b || 0), { steps: 16 }); await page.mouse.up(); }
      else throw Error('unknown step ' + kind);
    }
    const settledAt = await settle(since === t0 ? t0 : since);
    const before = counters(await diag());
    console.log(JSON.stringify({ step: phase, settled: !!settledAt, settle_ms: (settledAt || Date.now()) - since, requests: log.filter(e => e.phase === phase).length, counters: before }));
    await page.screenshot({ path: path.join(out, phase.replace(/:/g, '_') + '.png') });
    phase = phase.replace(/:load$/, ':hold');
    const samples = [];
    const holdStart = Date.now();
    while (Date.now() - holdStart < holdMs) {
      await sleep(5000);
      const c = counters(await diag());
      const s = { t: Date.now() - holdStart, requests: log.filter(e => e.phase === phase).length + [...starts.values()].filter(e => e.phase === phase).length,
        texUploads: c && before ? c.texUploads - before.texUploads : null, texEvictions: c && before ? c.texEvictions - before.texEvictions : null,
        blockMisses: c && c.block && before.block ? c.block.misses - before.block.misses : null,
        blockEvictions: c && c.block && before.block ? c.block.evictions - before.block.evictions : null,
        blockBytes: c && c.block && c.block.bytes, planeBytes: c && c.plane && c.plane.bytes, planePinned: c && c.plane && c.plane.pinned, gpuBytes: c && c.gpuBytes };
      samples.push(s); console.log(JSON.stringify(s));
    }
    await page.screenshot({ path: path.join(out, phase.replace(/:/g, '_') + '.png') });
    const last = samples[samples.length - 1] || {};
    const end = counters(await diag()) || {};
    const h = { step: phase, settled: !!settledAt, reslicePass: end.reslicePass, resliceDroppedTiles: end.resliceDropped, requests: last.requests, textureUploads: last.texUploads, textureEvictions: last.texEvictions, blockMisses: last.blockMisses, blockEvictions: last.blockEvictions,
      urls: log.filter(e => e.phase === phase).slice(0, 6).map(e => e.url.split('/').slice(-6).join('/')), samples };
    h.ok = h.settled && !h.resliceDroppedTiles && h.requests === 0 && !h.textureUploads && !h.textureEvictions && !h.blockEvictions;
    holds.push(h);
    console.log(JSON.stringify({ ...h, samples: undefined }));
  }
  const ok = holds.every(h => h.ok);
  console.log(ok ? 'PASS' : 'FAIL');
  fs.writeFileSync(path.join(out, 'results.json'), JSON.stringify({ url, holds, log }, null, 1));
  await browser.close();
  process.exit(ok ? 0 : 1);
})();
