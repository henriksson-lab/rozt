// Real-browser check that the 2D panes of a view show the same picture on first open as after a
// relayout: a collapse of the pane area (as during a window resize or tab restore), a window
// resize, and a return to the tab after the same view was opened in a second tab.
//
//   node scripts/first_open_check.cjs 'http://HOST:PORT/?sharedView=sv_...' OUT_DIR [MAX_DIFF_PIXELS]
//
// The shared 2D canvas (scientific pixels and GPU overlays, without DOM chrome) is captured once neither
// it nor the page's source requests (/portable, /chunks) have changed for several seconds (rotated
// instances fill progressively, with pauses between passes), and each later capture is compared with the first (pixels
// differing by more than 12 in a channel). Exits 1 when a comparison exceeds MAX_DIFF_PIXELS (default
// 0) or a /portable or /chunks request fails. Writes OUT_DIR/report.json and the captures.
const fs = require('fs'), path = require('path');
const puppeteer = require(process.env.PUPPETEER_MODULE || '/home/mahogny/.npm/_npx/668c188756b835f3/node_modules/puppeteer');
const [url, out, maxArg] = process.argv.slice(2);
if (!url || !out) throw Error('usage: VIEW_URL OUT_DIR [MAX_DIFF_PIXELS]');
const maxDiff = Number(maxArg || 0);
fs.mkdirSync(out, { recursive: true });
const sleep = ms => new Promise(r => setTimeout(r, ms));
const QUIET_MS = 6000, SETTLE_TIMEOUT_MS = 240000;
(async () => {
  const browser = await puppeteer.launch({ headless: true, executablePath: process.env.CHROME || '/usr/bin/google-chrome',
    args: ['--no-sandbox', '--disable-dev-shm-usage', '--use-angle=vulkan', '--enable-features=Vulkan', '--ignore-gpu-blocklist'] });
  const report = { url, maxDiffPixels: maxDiff, steps: [], failures: [], complete: false };
  // Source-request activity per page: requests in flight and the time of the last start or end.
  const activity = new Map();
  const track = page => {
    const state = { inflight: 0, last: Date.now() };
    activity.set(page, state);
    const source = r => /\/(portable|chunks)/.test(r.url());
    page.on('request', r => { if (source(r)) { state.inflight++; state.last = Date.now(); } });
    const done = r => { if (source(r)) { state.inflight = Math.max(0, state.inflight - 1); state.last = Date.now(); } };
    page.on('requestfinished', done);
    page.on('requestfailed', done);
  };
  const watch = (page, label) => track(page) || page.on('response', async r => {
    if (r.status() >= 400 && /\/(portable|chunks)/.test(r.url())) {
      report.failures.push({ tab: label, status: r.status(), url: r.url().replace(/^https?:\/\/[^/]+/, ''), reason: (await r.text().catch(() => '')).slice(0, 200) });
    }
  });
  const canvas = page => page.evaluate(() => document.querySelector('.plane-workspace-canvas')?.toDataURL('image/png') || '');
  // The canvas once it has stopped changing (and no pane shows a loading badge).
  const settled = async (page, name) => {
    const started = Date.now();
    let last = '', since = Date.now();
    for (;;) {
      const now = await canvas(page);
      const busy = await page.evaluate(() => [...document.querySelectorAll('.raw-plane-status')].some(e => e.getBoundingClientRect().width > 0));
      const requests = activity.get(page);
      if (now !== last || busy || requests.inflight > 0) { last = now; since = Date.now(); }
      const quiet = Math.min(Date.now() - since, Date.now() - requests.last);
      if (now && quiet >= QUIET_MS) break;
      if (Date.now() - started > SETTLE_TIMEOUT_MS) { report.steps.push({ name, warning: 'did not settle' }); break; }
      await sleep(500);
    }
    const file = path.join(out, name + '.png');
    fs.writeFileSync(file, Buffer.from(last.split(',')[1] || '', 'base64'));
    return { file, settleMs: Date.now() - started };
  };
  const diff = async (page, a, b) => page.evaluate(async (a, b) => {
    const load = async s => { const i = await createImageBitmap(await (await fetch('data:image/png;base64,' + s)).blob()); const c = document.createElement('canvas'); c.width = i.width; c.height = i.height; const x = c.getContext('2d'); x.drawImage(i, 0, 0); return x.getImageData(0, 0, i.width, i.height); };
    const [p, q] = [await load(a), await load(b)];
    if (p.width !== q.width || p.height !== q.height) return -1;
    let n = 0; for (let i = 0; i < p.data.length; i += 4) if (Math.max(Math.abs(p.data[i] - q.data[i]), Math.abs(p.data[i + 1] - q.data[i + 1]), Math.abs(p.data[i + 2] - q.data[i + 2])) > 12) n++;
    return n;
  }, fs.readFileSync(a).toString('base64'), fs.readFileSync(b).toString('base64'));
  let ok = true;
  const step = async (page, first, name) => {
    const capture = await settled(page, name);
    const differing = await diff(page, first.file, capture.file);
    const pass = differing >= 0 && differing <= maxDiff;
    ok = ok && pass;
    report.steps.push({ name, differingPixels: differing, settleMs: capture.settleMs, pass });
    console.log(`${name}: ${differing} differing pixels ${pass ? 'PASS' : 'FAIL'}`);
  };
  try {
    const tab1 = await browser.newPage();
    await tab1.setViewport({ width: 1440, height: 900 });
    watch(tab1, 'tab1');
    await tab1.goto(url, { waitUntil: 'domcontentloaded' });
    const first = await settled(tab1, 'first_open');
    report.steps.push({ name: 'first_open', settleMs: first.settleMs });
    // The pane area collapses to nothing for a moment and the window reports a resize.
    await tab1.evaluate(async () => {
      const area = document.querySelector('.viewer-area');
      area.style.display = 'none';
      window.dispatchEvent(new Event('resize'));
      await new Promise(r => setTimeout(r, 80));
      area.style.display = '';
      window.dispatchEvent(new Event('resize'));
    });
    await step(tab1, first, 'after_collapse');
    await tab1.setViewport({ width: 1300, height: 900 });
    await sleep(3000);
    await tab1.setViewport({ width: 1440, height: 900 });
    await step(tab1, first, 'after_resize');
    const tab2 = await browser.newPage();
    await tab2.setViewport({ width: 1440, height: 900 });
    watch(tab2, 'tab2');
    await tab2.goto(url, { waitUntil: 'domcontentloaded' });
    await settled(tab2, 'second_tab');
    await tab1.bringToFront();
    await tab1.evaluate(() => window.dispatchEvent(new Event('focus')));
    await step(tab1, first, 'after_tab_return');
    if (report.failures.length) {
      ok = false;
      console.log(`failed requests: ${report.failures.length} (${[...new Set(report.failures.map(f => f.reason))].join(' | ')})`);
    }
    report.complete = ok;
  } catch (error) {
    report.failure = String(error && error.stack || error);
    console.error(report.failure);
  } finally {
    fs.writeFileSync(path.join(out, 'report.json'), JSON.stringify(report, null, 1));
    await browser.close();
    process.exit(report.complete ? 0 : 1);
  }
})();
