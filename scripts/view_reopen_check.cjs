// Real-browser check that opening a view again in the same browser (same tab, then a second tab, which
// share one view scope) neither fails source-chunk requests nor changes what the 2D panes show.
//
//   node scripts/view_reopen_check.cjs 'http://HOST:PORT/?sharedView=sv_...' OUT_DIR [SETTLE_MS]
//
// Every /portable/* or /chunks request that fails is recorded with the server's reason. The 2D pane region
// of each later open is compared with the first open (pixels differing by more than 12 in a channel), once
// the panes stop showing "Updating…". Writes OUT_DIR/report.json and screenshots; exits 1 on a failed
// request. Pane differences are reported, not gated: views with many layers can show an incomplete first
// picture in some 2D panes until the next relayout, independently of these requests (see the report).
const fs = require('fs'), path = require('path');
const puppeteer = require(process.env.PUPPETEER_MODULE || '/home/mahogny/.npm/_npx/668c188756b835f3/node_modules/puppeteer');
const [url, out, settleArg] = process.argv.slice(2);
if (!url || !out) throw Error('usage: VIEW_URL OUT_DIR [SETTLE_MS]');
const settle = Number(settleArg || 25000);
fs.mkdirSync(out, { recursive: true });
const sleep = ms => new Promise(r => setTimeout(r, ms));
(async () => {
  const browser = await puppeteer.launch({ headless: true, executablePath: '/usr/bin/google-chrome',
    args: ['--no-sandbox', '--disable-dev-shm-usage', '--use-angle=vulkan', '--enable-features=Vulkan', '--ignore-gpu-blocklist'] });
  const report = { url, opens: [], complete: false };
  const failures = [];
  const watch = (page, label) => page.on('response', async r => {
    if (r.status() >= 400 && /\/(portable|chunks)/.test(r.url())) {
      failures.push({ open: label, status: r.status(), url: r.url().replace(/^https?:\/\/[^/]+/, ''), reason: (await r.text().catch(() => '')).slice(0, 200) });
    }
  });
  // Panes show "Updating…" while tiles (e.g. slab projections) are still arriving; compare settled panes.
  const settled = async page => {
    for (let i = 0; i < 180; i++) {
      const busy = await page.evaluate(() => [...document.querySelectorAll('.pane *')]
        .some(e => e.childElementCount === 0 && /Updating/.test(e.textContent || '') && e.getBoundingClientRect().width > 0));
      if (!busy) return true;
      await sleep(500);
    }
    return false;
  };
  const panes = async (page, name) => {
    await settled(page);
    await sleep(1000);
    const file = path.join(out, name + '.png');
    // The pane grid only (not the ribbon, sidebar or status line).
    const box = await page.evaluate(() => {
      const grid = [...document.querySelectorAll('.pane')].map(p => p.getBoundingClientRect()).filter(r => r.width > 100);
      const l = Math.min(...grid.map(r => r.left)), t = Math.min(...grid.map(r => r.top));
      const rr = Math.max(...grid.map(r => r.right)), b = Math.max(...grid.map(r => r.bottom));
      return { x: l, y: t, width: rr - l, height: b - t };
    });
    await page.screenshot({ path: file, clip: box });
    return file;
  };
  const diff = async (page, a, b) => page.evaluate(async (a, b) => {
    const load = async s => { const i = await createImageBitmap(await (await fetch('data:image/png;base64,' + s)).blob()); const c = document.createElement('canvas'); c.width = i.width; c.height = i.height; const x = c.getContext('2d'); x.drawImage(i, 0, 0); return x.getImageData(0, 0, i.width, i.height); };
    const [p, q] = [await load(a), await load(b)];
    if (p.width !== q.width || p.height !== q.height) return -1;
    let n = 0; for (let i = 0; i < p.data.length; i += 4) if (Math.max(Math.abs(p.data[i] - q.data[i]), Math.abs(p.data[i + 1] - q.data[i + 1]), Math.abs(p.data[i + 2] - q.data[i + 2])) > 12) n++;
    return n;
  }, fs.readFileSync(a).toString('base64'), fs.readFileSync(b).toString('base64'));
  try {
    const tab1 = await browser.newPage();
    await tab1.setViewport({ width: 1440, height: 900 });
    watch(tab1, 'tab1');
    let label = 'first';
    tab1.on('framenavigated', f => { if (f === tab1.mainFrame()) failures.push({ marker: 'navigate', open: label }); });
    await tab1.goto(url, { waitUntil: 'domcontentloaded' });
    await sleep(settle);
    const first = await panes(tab1, 'first');
    label = 'same_tab_again';
    await tab1.goto(url, { waitUntil: 'domcontentloaded' });
    await sleep(settle);
    const again = await panes(tab1, 'same_tab_again');
    const tab2 = await browser.newPage();
    await tab2.setViewport({ width: 1440, height: 900 });
    watch(tab2, 'tab2');
    await tab2.goto(url, { waitUntil: 'domcontentloaded' });
    await sleep(settle);
    const second = await panes(tab2, 'second_tab');
    // The first tab after the second tab restored the same view (brought to the front: background tabs
    // do not present frames).
    await tab1.bringToFront();
    await sleep(settle / 2);
    const firstAfter = await panes(tab1, 'first_tab_after_second');
    report.failures = failures.filter(f => !f.marker);
    report.opens = [
      { name: 'same_tab_again', differingPixels: await diff(tab1, first, again) },
      { name: 'second_tab', differingPixels: await diff(tab1, first, second) },
      { name: 'first_tab_after_second', differingPixels: await diff(tab1, first, firstAfter) },
    ];
    console.log(JSON.stringify({ failures: report.failures.length, reasons: [...new Set(report.failures.map(f => f.reason))], opens: report.opens }));
    report.complete = report.failures.length === 0;
  } catch (error) {
    report.failure = String(error && error.stack || error);
    console.error(report.failure);
  } finally {
    fs.writeFileSync(path.join(out, 'report.json'), JSON.stringify(report, null, 1));
    await browser.close();
    process.exit(report.complete ? 0 : 1);
  }
})();
