// Real-browser check of arrangements on a real fitting: `?fitting=ID&arrangement=ARR` applies the arrangement once
// the shared view is in place (placement edits are sent, the ribbon marks it active, the panes change), and the
// arrangement list opens, groups and filters at laptop and wide widths.
//
//   node scripts/fitting/fitting_arrangement_check.cjs 'http://HOST:PORT/?sharedView=sv_...' FITTING OUT_DIR ARR_ID [ARR_ID...]
//
// Writes OUT_DIR/report.json and screenshots. Uses the puppeteer module named by PUPPETEER_MODULE.
const fs = require('fs'), path = require('path');
const puppeteer = require(process.env.PUPPETEER_MODULE || '/home/mahogny/.npm/_npx/668c188756b835f3/node_modules/puppeteer');
const [base, fitting, out, ...arrangements] = process.argv.slice(2);
if (!base || !fitting || !out || !arrangements.length) throw Error('usage: VIEW_URL FITTING OUT_DIR ARR_ID...');
fs.mkdirSync(out, { recursive: true });
const sleep = ms => new Promise(r => setTimeout(r, ms));
(async () => {
  const browser = await puppeteer.launch({ headless: true, executablePath: '/usr/bin/google-chrome',
    args: ['--no-sandbox', '--disable-dev-shm-usage', '--use-angle=vulkan', '--enable-features=Vulkan', '--ignore-gpu-blocklist'] });
  const report = { base, fitting, steps: [], errors: [], complete: false };
  const step = (name, data) => { report.steps.push({ name, ...data }); console.log(name, JSON.stringify(data)); };
  try {
    const doc = await (await fetch(new URL('/v1/fittings/' + encodeURIComponent(fitting), base))).json();
    const label = id => { const a = doc.arrangements.find(a => a.id === id); return a && (a.label || a.id); };
    const open = async (url, width = 1440) => {
      const page = await browser.newPage();
      await page.setViewport({ width, height: width > 2000 ? 1440 : 900 });
      const placements = [];
      page.on('request', r => { if (/\/layers\/\d+\/placement$/.test(r.url()) && r.method() === 'PUT') placements.push(Date.now()); });
      page.on('pageerror', e => report.errors.push(String(e)));
      const started = Date.now();
      await page.goto(url, { waitUntil: 'domcontentloaded', timeout: 60000 });
      return { page, placements, started };
    };
    const fittingTab = page => page.evaluate(() => [...document.querySelectorAll('button.ribbon-tab')].find(b => b.textContent.trim() === 'Fitting').click());
    // The view without an arrangement, for comparison.
    const plain = await open(base);
    await sleep(12000);
    await plain.page.screenshot({ path: path.join(out, 'view_plain.png') });
    const plainPng = fs.readFileSync(path.join(out, 'view_plain.png'));
    await plain.page.close();
    for (const id of arrangements) {
      const url = base + '&fitting=' + encodeURIComponent(fitting) + '&arrangement=' + encodeURIComponent(id);
      const run = await open(url);
      let applied = null;
      for (let i = 0; i < 120 && !applied; i++) { await sleep(250); if (run.placements.length) applied = run.placements[0] - run.started; }
      await sleep(6000);
      await fittingTab(run.page);
      await sleep(800);
      const active = await run.page.evaluate(() => {
        const main = document.querySelector('.fitting-main-arrangement.active');
        const other = document.querySelector('.fitting-picker-toggle.active');
        // A main button carries the full label in its tooltip; the list button shows it as its text.
        if (main) return (main.title.match(/"(.*)"/) || [null, main.textContent])[1];
        return other ? other.textContent.replace(' ▾', '').trim() : null;
      });
      const file = path.join(out, 'view_' + id.replace(/[^A-Za-z0-9_.-]/g, '_') + '.png');
      await run.page.screenshot({ path: file });
      const changed = !fs.readFileSync(file).equals(plainPng);
      step('url_arrangement', { id, label: label(id), placementEditsAfterMs: applied, placementEdits: run.placements.length, active, changed });
      if (applied === null) throw Error('arrangement ' + id + ' was not applied');
      if (active !== label(id)) throw Error('ribbon does not show ' + id + ' as active (shows ' + active + ')');
      await run.page.close();
    }
    // The arrangement list at laptop and wide widths.
    for (const width of [1440, 2560]) {
      const run = await open(base, width);
      await sleep(9000);
      await fittingTab(run.page);
      await sleep(800);
      await run.page.screenshot({ path: path.join(out, `ribbon_${width}.png`) });
      await run.page.evaluate(() => document.querySelector('.fitting-picker-toggle').click());
      await run.page.waitForSelector('.fitting-picker', { timeout: 5000 });
      const groups = await run.page.evaluate(() => [...document.querySelectorAll('.fitting-picker-group')].map(g => [g.querySelector('h4').textContent, g.querySelectorAll('.fitting-picker-entry').length]));
      await run.page.screenshot({ path: path.join(out, `picker_${width}.png`) });
      await run.page.type('.fitting-picker-head input', 'junction:12');
      await sleep(400);
      const filtered = await run.page.evaluate(() => document.querySelectorAll('.fitting-picker-entry').length);
      await run.page.screenshot({ path: path.join(out, `picker_${width}_search.png`) });
      // Pick the first listed alternative; the list closes and the toggle shows it.
      await run.page.evaluate(() => document.querySelector('.fitting-picker-entry').click());
      await sleep(2500);
      const shown = await run.page.evaluate(() => ({ open: !!document.querySelector('.fitting-picker'), toggle: document.querySelector('.fitting-picker-toggle').textContent }));
      step('picker', { width, groups: groups.length, entries: groups.reduce((n, g) => n + g[1], 0), firstGroups: groups.slice(0, 4), filtered, after: shown });
      if (shown.open || !/▾/.test(shown.toggle)) throw Error('picking from the list did not apply and close');
      await run.page.screenshot({ path: path.join(out, `picked_${width}.png`) });
      await run.page.close();
    }
    report.complete = true;
  } catch (error) {
    report.failure = String(error && error.stack || error);
    console.error(report.failure);
  } finally {
    fs.writeFileSync(path.join(out, 'report.json'), JSON.stringify(report, null, 1));
    await browser.close();
    process.exit(report.complete ? 0 : 1);
  }
})();
