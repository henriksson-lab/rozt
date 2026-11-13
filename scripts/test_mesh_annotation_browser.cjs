// Release real-browser acceptance for retained polygon mesh annotations over a real volume.
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const puppeteer = require(process.env.PUPPETEER_MODULE || '/home/mahogny/.npm/_npx/668c188756b835f3/node_modules/puppeteer');

const [url, outputDirectory] = process.argv.slice(2);
if (!url || !outputDirectory) throw new Error('usage: test_mesh_annotation_browser.cjs URL OUTPUT_DIR');
fs.mkdirSync(outputDirectory, { recursive: true });
const dpr = Number(process.env.TEST_DPR || 1);
const sleep = milliseconds => new Promise(resolve => setTimeout(resolve, milliseconds));
const sha = bytes => crypto.createHash('sha256').update(bytes).digest('hex');
const report = {
  schema: 'rozt.mesh-annotation-browser-acceptance.v1',
  url,
  dpr,
  startedAt: new Date().toISOString(),
  requests: [],
  errors: [],
  console: [],
  websocketFrames: { sent: 0, received: 0 },
  renderer: {},
};

async function screenshotStats(page, handle, name) {
  const bytes = await handle.screenshot({ type: 'png' });
  fs.writeFileSync(path.join(outputDirectory, `${name}.png`), bytes);
  const stats = await page.evaluate(async encoded => {
    const image = await createImageBitmap(await (await fetch(`data:image/png;base64,${encoded}`)).blob());
    const canvas = document.createElement('canvas');
    canvas.width = image.width;
    canvas.height = image.height;
    const context = canvas.getContext('2d');
    context.drawImage(image, 0, 0);
    const pixels = context.getImageData(0, 0, image.width, image.height).data;
    let scientific = 0, cyan = 0, gray = 0, dark = 0;
    for (let index = 0; index < pixels.length; index += 4) {
      const red = pixels[index], green = pixels[index + 1], blue = pixels[index + 2];
      const high = Math.max(red, green, blue), low = Math.min(red, green, blue);
      if (high < 12) dark++;
      if (high > 60) scientific++;
      if (blue > 70 && green > 70 && blue > red * 1.35 && green > red * 1.25) cyan++;
      if (high > 60 && high - low < 15) gray++;
    }
    return { width: image.width, height: image.height, scientific, cyan, gray, dark };
  }, bytes.toString('base64'));
  return { bytes, hash: sha(bytes), stats };
}

async function visibleVolumeCanvas(page) {
  // Query the actual 3D presentation target. The full-workspace 2D compositor can have the same
  // extent and precede it in DOM order after a page remount.
  for (const canvas of await page.$$('canvas.pane-canvas:not([hidden]), canvas.volume-canvas:not([hidden])')) {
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
    await page.setViewport({ width: 1500, height: 1000, deviceScaleFactor: dpr });
    page.on('response', response => {
      const requestUrl = response.url();
      if (requestUrl.startsWith('data:')) return;
      report.requests.push({ url: requestUrl, status: response.status(), method: response.request().method() });
      if (response.status() >= 400 && !requestUrl.endsWith('favicon.ico')) report.errors.push(`${response.status()} ${requestUrl}`);
    });
    page.on('pageerror', error => report.errors.push(String(error)));
    page.on('console', message => {
      report.console.push(`${message.type()}: ${message.text()}`);
      if (message.type() === 'error') report.errors.push(message.text());
    });
    const cdp = await page.target().createCDPSession();
    await cdp.send('Network.enable');
    cdp.on('Network.webSocketFrameSent', () => report.websocketFrames.sent++);
    cdp.on('Network.webSocketFrameReceived', () => report.websocketFrames.received++);

    const navigationStarted = Date.now();
    await page.goto(url, { waitUntil: 'domcontentloaded', timeout: 60_000 });
    await page.waitForSelector('select[aria-label="Pane layout"]', { timeout: 60_000 });
    const layout = await page.$('select[aria-label="Pane layout"]');
    if (!layout) throw new Error('pane-layout selector is absent');
    const options = await layout.$$eval('option', elements => elements.map(option => ({ value: option.value, text: option.textContent })));
    report.layoutOptions = options;
    const threeD = options.find(option => option.value.toLowerCase() === '3d')
      || options.find(option => option.text.trim().toLowerCase() === '3d');
    if (!threeD) throw new Error(`3D layout option is absent: ${JSON.stringify(options)}`);
    await page.select('select[aria-label="Pane layout"]', threeD.value);

    let useful;
    const usefulStarted = Date.now();
    for (let attempt = 0; attempt < 120; attempt++) {
      await sleep(250);
      const target = await visibleVolumeCanvas(page);
      if (!target) continue;
      const current = await screenshotStats(page, target.canvas, 'first-useful-candidate');
      const waiting = await page.evaluate(() => document.body.innerText.includes('waiting for the volume frame'));
      if (!waiting && current.stats.scientific > 20_000 && current.stats.cyan > 2_000
          && current.stats.scientific - current.stats.cyan > 10_000) {
        useful = { ...current, target };
        break;
      }
    }
    if (!useful) throw new Error('no scientifically useful volume-plus-mesh frame appeared');
    report.timeToFirstUsefulFromNavigationMs = Date.now() - navigationStarted;
    report.timeToFirstUsefulAfter3dSelectedMs = Date.now() - usefulStarted;
    report.firstUseful = useful.stats;
    fs.writeFileSync(path.join(outputDirectory, 'first-useful.png'), useful.bytes);

    report.renderer = await page.evaluate(() => {
      const canvas = document.createElement('canvas');
      const gl = canvas.getContext('webgl2') || canvas.getContext('webgl');
      if (!gl) return { browserWebGl: null };
      const extension = gl.getExtension('WEBGL_debug_renderer_info');
      return {
        browserWebGl: extension ? gl.getParameter(extension.UNMASKED_RENDERER_WEBGL) : gl.getParameter(gl.RENDERER),
        browserVendor: extension ? gl.getParameter(extension.UNMASKED_VENDOR_WEBGL) : gl.getParameter(gl.VENDOR),
      };
    });

    const initialHash = useful.hash;
    const cadence = [];
    let priorHash = initialHash;
    let firstChangedMs = null;
    const rotationStarted = Date.now();
    await page.mouse.move(useful.target.box.x + useful.target.box.width / 2, useful.target.box.y + useful.target.box.height / 2);
    await page.mouse.down();
    for (let step = 1; step <= 18; step++) {
      await page.mouse.move(
        useful.target.box.x + useful.target.box.width / 2 + step * 5,
        useful.target.box.y + useful.target.box.height / 2 + step,
      );
      await sleep(55);
      const sample = await useful.target.canvas.screenshot({ type: 'png' });
      const hash = sha(sample);
      if (hash !== priorHash) cadence.push(Date.now() - rotationStarted);
      if (firstChangedMs === null && hash !== initialHash) firstChangedMs = Date.now() - rotationStarted;
      priorHash = hash;
    }
    await page.mouse.up();
    await sleep(500);
    const rotated = await screenshotStats(page, useful.target.canvas, 'rotated');
    if (rotated.hash === initialHash || firstChangedMs === null) throw new Error('rotation did not present a changed frame');
    if (rotated.stats.cyan < 2_000 || rotated.stats.scientific - rotated.stats.cyan < 10_000) throw new Error('mesh or scientific volume vanished after rotation');
    report.rotation = { inputToFirstChangedFrameMs: firstChangedMs, changedSamples: cadence.length, changeTimesMs: cadence, final: rotated.stats };

    await page.evaluate(() => {
      const panel = document.querySelector('.control-panel');
      if (panel) panel.scrollTop = panel.scrollHeight;
    });
    await page.waitForFunction(() => [...document.querySelectorAll('h3')].some(node => node.textContent.trim() === 'Surfaces'), { timeout: 10_000 });
    const surfaceHeader = await page.evaluate(() => {
      const header = [...document.querySelectorAll('h3')].find(node => node.textContent.trim() === 'Surfaces');
      const card = header?.closest('.layer-block');
      const disclosure = card?.querySelector('.card-disclosure');
      if (disclosure?.getAttribute('aria-expanded') === 'false') disclosure.click();
      return Boolean(header);
    });
    if (!surfaceHeader) throw new Error('Surfaces card is absent');
    await page.waitForFunction(() => [...document.querySelectorAll('button.annotation-row')].some(node => node.textContent.includes('10k-face')), { timeout: 5_000 });
    const surfaceUi = await page.evaluate(() => {
      const header = [...document.querySelectorAll('h3')].find(node => node.textContent.trim() === 'Surfaces');
      const card = header?.closest('.layer-block');
      const row = [...(card?.querySelectorAll('button.annotation-row') || [])].find(node => node.textContent.includes('10k-face'));
      row?.click();
      return Boolean(header && row);
    });
    if (!surfaceUi) throw new Error('persisted mesh annotation is absent from Surfaces UI');
    await page.waitForFunction(() => ['Smooth surface shading', 'Render both surface sides', 'Surface wireframe'].every(label => document.querySelector(`input[aria-label="${label}"]`)), { timeout: 5_000 });
    report.controlsPresent = true;

    // Leaving and returning to the dataset tab must retain a useful mesh/volume frame.
    const brand = await page.$('.workspace-tabs .brand');
    if (brand) {
      const activeTabText = await page.$eval('.workspace-tabs .tab.active, .workspace-tabs .tab[aria-selected="true"]', node => node.textContent.trim()).catch(() => '');
      await brand.click();
      await sleep(250);
      const tabs = await page.$$('.workspace-tabs .tab:not(.brand)');
      let tab = null;
      for (const candidate of tabs) {
        const text = await candidate.evaluate(node => node.textContent.trim());
        if (activeTabText && text === activeTabText) { tab = candidate; break; }
      }
      if (!tab) throw new Error(`dataset tab ${activeTabText} was not retained`);
      await tab.click();
      let returned = null;
      for (let attempt = 0; attempt < 80 && !returned; attempt++) {
        await sleep(250);
        const returnedTarget = await visibleVolumeCanvas(page);
        if (!returnedTarget) continue;
        const ready = await returnedTarget.canvas.evaluate(canvas =>
          canvas.getAttribute('data-volume-presented') === 'true');
        const waiting = await page.evaluate(() => document.body.innerText.includes('waiting for the volume frame'));
        report.tabReturnDiagnostics = await page.evaluate(() => ({
          waiting: document.body.innerText.includes('waiting for the volume frame'),
          canvases: [...document.querySelectorAll('canvas')].map(canvas => ({
            className: canvas.className,
            connected: canvas.isConnected,
            client: [canvas.clientWidth, canvas.clientHeight],
            backing: [canvas.width, canvas.height],
            presented: canvas.getAttribute('data-volume-presented'),
            hidden: canvas.hidden,
          })),
        }));
        report.tabReturnDiagnostics.websocketFrames = { ...report.websocketFrames };
        report.tabReturnDiagnostics.requestCount = report.requests.length;
        if (!ready || waiting) continue;
        const candidate = await screenshotStats(page, returnedTarget.canvas, 'tab-return');
        if (candidate.stats.cyan >= 2_000
            && candidate.stats.scientific - candidate.stats.cyan >= 10_000) returned = candidate;
      }
      if (!returned) throw new Error('3D canvas did not recover a useful retained frame after tab return');
      if (returned.stats.cyan < 2_000 || returned.stats.scientific - returned.stats.cyan < 10_000) throw new Error('mesh or volume was not retained after tab return');
      report.tabReturn = returned.stats;

      // The mesh remains a first-class annotation when image volumes are hidden, rather than
      // being baked into volume pixels or disappearing with the image layer.
      await page.click('details.pane-menu > summary[aria-label="3D view options"]');
      const volumeToggle = await page.evaluate(() => {
        const label = [...document.querySelectorAll('details.pane-menu label')]
          .find(node => node.textContent.includes('Show image volumes'));
        const input = label?.querySelector('input[type="checkbox"]');
        if (!input || !input.checked) return false;
        input.click();
        return true;
      });
      if (!volumeToggle) throw new Error('image-volume visibility control is absent or unexpectedly off');
      let meshOnly = null;
      for (let attempt = 0; attempt < 80 && !meshOnly; attempt++) {
        await sleep(250);
        const target = await visibleVolumeCanvas(page);
        if (!target) continue;
        const candidate = await screenshotStats(page, target.canvas, 'mesh-only');
        const priorVolumePixels = returned.stats.scientific - returned.stats.cyan;
        const candidateVolumePixels = candidate.stats.scientific - candidate.stats.cyan;
        if (candidate.hash !== returned.hash && candidate.stats.cyan >= 2_000
            && candidateVolumePixels < priorVolumePixels * 0.25) meshOnly = candidate;
      }
      if (!meshOnly) throw new Error('mesh did not remain visible independently when image volumes were hidden');
      report.hiddenVolume = meshOnly.stats;
    }

    const physicalGets = report.requests.filter(request => request.method === 'GET' && request.url.includes('/physical-objects')).length;
    const failedRequests = report.requests.filter(request => request.status >= 400 && !request.url.endsWith('favicon.ico'));
    report.traffic = { physicalObjectGets: physicalGets, totalRequests: report.requests.length, failedRequests };
    if (physicalGets > 3) throw new Error(`physical-object annotation refetched ${physicalGets} times`);
    if (failedRequests.length) throw new Error(`HTTP failures: ${JSON.stringify(failedRequests)}`);
    const materialErrors = report.errors.filter(error => error !== 'workspace WebGL canvas is not mounted');
    report.transientWarnings = report.errors.filter(error => error === 'workspace WebGL canvas is not mounted');
    if (materialErrors.length) throw new Error(`browser errors: ${JSON.stringify(materialErrors)}`);
    report.qualified = true;
  } catch (error) {
    report.failure = String(error);
    if (page) await page.screenshot({ path: path.join(outputDirectory, 'failure.png'), fullPage: true }).catch(() => {});
    throw error;
  } finally {
    report.completedAt = new Date().toISOString();
    fs.writeFileSync(path.join(outputDirectory, 'report.json'), JSON.stringify(report, null, 2));
    await browser.close();
  }
})().catch(error => {
  console.error(error);
  process.exitCode = 1;
});
