// Measure actual canvas presentations while rotating retained geometry with image volumes hidden.
// Unlike the correctness oracle, this never screenshots or reads pixels in the hot loop.
const fs = require('fs');
const path = require('path');
const puppeteer = require(process.env.PUPPETEER_MODULE || '/home/mahogny/.npm/_npx/668c188756b835f3/node_modules/puppeteer');

const [url, outputDirectory] = process.argv.slice(2);
if (!url || !outputDirectory) throw new Error('usage: benchmark_mesh_only_browser.cjs URL OUTPUT_DIR');
fs.mkdirSync(outputDirectory, { recursive: true });
const sleep = milliseconds => new Promise(resolve => setTimeout(resolve, milliseconds));
const steps = Number(process.env.MESH_BENCH_STEPS || 100);
const stepMs = Number(process.env.MESH_BENCH_STEP_MS || 25);
const report = {
  schema: 'rozt.mesh-only-browser-performance.v1',
  scenario: process.env.MESH_BENCH_SCENARIO || 'mesh-only',
  url, startedAt: new Date().toISOString(), errors: [],
};

async function volumeTarget(page) {
  for (const canvas of await page.$$('canvas.pane-canvas:not([hidden])')) {
    const box = await canvas.boundingBox();
    if (box && box.width > 300 && box.height > 250) return { canvas, box };
  }
  return null;
}

(async () => {
  const browser = await puppeteer.launch({
    headless: true,
    executablePath: '/usr/bin/google-chrome',
    args: ['--no-sandbox', '--disable-dev-shm-usage', '--enable-webgl', '--ignore-gpu-blocklist'],
  });
  let page;
  try {
    page = await browser.newPage();
    await page.setViewport({ width: 1500, height: 1000, deviceScaleFactor: Number(process.env.TEST_DPR || 1) });
    await page.evaluateOnNewDocument(() => {
      window.__roztVolumeDraws = [];
      const original = CanvasRenderingContext2D.prototype.drawImage;
      CanvasRenderingContext2D.prototype.drawImage = function (...arguments_) {
        const result = original.apply(this, arguments_);
        const canvas = this.canvas;
        if (canvas?.isConnected && !canvas.hidden && canvas.clientWidth > 300 && canvas.clientHeight > 250) {
          window.__roztVolumeDraws.push(performance.now());
        }
        return result;
      };
    });
    page.on('pageerror', error => report.errors.push(String(error)));
    page.on('console', message => { if (message.type() === 'error') report.errors.push(message.text()); });
    const cdp = await page.target().createCDPSession();
    await cdp.send('Network.enable');
    let receivedFrames = 0;
    cdp.on('Network.webSocketFrameReceived', () => receivedFrames++);

    await page.goto(url, { waitUntil: 'domcontentloaded', timeout: 60_000 });
    await page.waitForSelector('select[aria-label="Pane layout"]', { timeout: 60_000 });
    await page.select('select[aria-label="Pane layout"]', '3d');
    await page.waitForFunction(() => [...document.querySelectorAll('canvas.pane-canvas:not([hidden])')]
      .some(canvas => canvas.getAttribute('data-volume-presented') === 'true'), { timeout: 60_000 });
    await page.waitForFunction(() => [...document.querySelectorAll('h3')]
      .some(node => node.textContent.trim() === 'Surfaces'), { timeout: 20_000 });
    await page.evaluate(() => {
      const header = [...document.querySelectorAll('h3')].find(node => node.textContent.trim() === 'Surfaces');
      const disclosure = header?.closest('.layer-block')?.querySelector('.card-disclosure');
      if (disclosure?.getAttribute('aria-expanded') === 'false') disclosure.click();
    });
    await page.waitForFunction(() => [...document.querySelectorAll('button.annotation-row')]
      .some(node => node.textContent.includes('10k-face')), { timeout: 20_000 });

    await page.click('details.pane-menu > summary[aria-label="3D view options"]');
    const disabledVolume = await page.evaluate(() => {
      const label = [...document.querySelectorAll('details.pane-menu label')]
        .find(node => node.textContent.includes('Show image volumes'));
      const input = label?.querySelector('input[type="checkbox"]');
      if (!input) return false;
      if (input.checked) input.click();
      return !input.checked;
    });
    if (!disabledVolume) throw new Error('could not disable image volumes');
    if (process.env.MESH_BENCH_DISABLE_LOSSY === '1') {
      const disabledAdaptive = await page.evaluate(() => {
        const label = [...document.querySelectorAll('details.pane-menu label')]
          .find(node => node.textContent.includes('Adaptive motion compression'));
        const input = label?.querySelector('input[type="checkbox"]');
        if (!input) return false;
        if (input.checked) input.click();
        return !input.checked;
      });
      if (!disabledAdaptive) throw new Error('could not disable adaptive lossy compression');
    }
    const target = await volumeTarget(page);
    if (!target) throw new Error('3D presentation canvas is absent');
    report.viewport = await target.canvas.evaluate(canvas => ({
      cssWidth: canvas.clientWidth, cssHeight: canvas.clientHeight,
      backingWidth: canvas.width, backingHeight: canvas.height,
      devicePixelRatio: window.devicePixelRatio,
    }));
    const beforeHiddenDraws = await page.evaluate(() => window.__roztVolumeDraws.length);
    await page.waitForFunction(count => window.__roztVolumeDraws.length > count, { timeout: 20_000 }, beforeHiddenDraws);
    await sleep(300);

    await page.evaluate(() => { window.__roztVolumeDraws = []; });
    const framesBefore = receivedFrames;
    const interactionStarted = await page.evaluate(() => performance.now());
    await page.mouse.move(target.box.x + target.box.width * 0.42, target.box.y + target.box.height * 0.5);
    await page.mouse.down();
    for (let step = 0; step < steps; step++) {
      const phase = step / Math.max(1, steps - 1);
      await page.mouse.move(
        target.box.x + target.box.width * (0.42 + phase * 0.16),
        target.box.y + target.box.height * (0.5 + Math.sin(phase * Math.PI * 2) * 0.06),
      );
      await sleep(stepMs);
    }
    await page.mouse.up();
    const interactionEnded = await page.evaluate(() => performance.now());
    await sleep(800);
    const draws = await page.evaluate(() => window.__roztVolumeDraws.slice());
    const framesReceived = receivedFrames - framesBefore;
    const during = draws.filter(time => time >= interactionStarted && time <= interactionEnded + 100);
    const intervals = during.slice(1).map((time, index) => time - during[index]);
    const sorted = intervals.slice().sort((a, b) => a - b);
    const percentile = fraction => sorted.length ? sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * fraction))] : null;
    const duration = during.length > 1 ? during[during.length - 1] - during[0] : 0;
    const fps = duration > 0 ? (during.length - 1) * 1000 / duration : 0;
    report.meshOnly = {
      interactionMs: interactionEnded - interactionStarted,
      presentedFrames: during.length,
      presentedFps: fps,
      firstPresentMs: during.length ? during[0] - interactionStarted : null,
      medianIntervalMs: percentile(0.5),
      p95IntervalMs: percentile(0.95),
      websocketFramesReceived: framesReceived,
      finalStatus: await page.evaluate(() => document.body.innerText.split('\n').filter(line => line.includes('visible ') || line.includes('Server volume frame')).slice(-8)),
    };
    report.meshOnly.meets20Fps = fps >= 20 && during.length >= 20;
    await target.canvas.screenshot({ path: path.join(outputDirectory, 'mesh-only-final.png'), type: 'png' });
    if (!report.meshOnly.meets20Fps) throw new Error(`mesh-only cadence ${fps.toFixed(1)} fps is below 20 fps`);
    if (report.errors.length) throw new Error(`browser errors: ${JSON.stringify(report.errors)}`);
    report.qualified = true;
  } catch (error) {
    report.failure = String(error);
    throw error;
  } finally {
    report.completedAt = new Date().toISOString();
    fs.writeFileSync(path.join(outputDirectory, 'report.json'), JSON.stringify(report, null, 2));
    await browser.close();
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
