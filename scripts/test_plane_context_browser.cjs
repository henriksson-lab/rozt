// Real-data context-menu integration. Optional UI directory tests an unpublished release
// bundle against the production backend, without replacing its currently served assets.
const fs = require('fs');
const path = require('path');
const puppeteer = require(process.env.PUPPETEER_MODULE || '/home/mahogny/.npm/_npx/668c188756b835f3/node_modules/puppeteer');
const [url, out, uiDir] = process.argv.slice(2);
if (!url || !out) throw Error('URL OUTPUT_DIRECTORY [RELEASE_UI_DIRECTORY]');
fs.mkdirSync(out, {recursive: true});
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const popup = '.scene-object-context-menu[aria-label="2D image display"]';
const report = {complete: false, dpr: Number(process.env.TEST_DPR || 1), errors: [], planes: []};
(async () => {
    const browser = await puppeteer.launch({headless: true, executablePath: '/usr/bin/google-chrome', args: ['--no-sandbox', '--disable-dev-shm-usage', '--enable-webgl', '--ignore-gpu-blocklist']});
    let page, restore;
    try {
        page = await browser.newPage();
        await page.setViewport({width: 1500, height: 1000, deviceScaleFactor: report.dpr});
        page.on('pageerror', error => report.errors.push(String(error)));
        let sourceRequests = 0; const sourceTraffic=[];
        page.on('request', request => { if (request.url().includes('source-chunks')) { sourceRequests++; sourceTraffic.push({url:request.url(),body:request.postData(),at:Date.now()}); } });
        if (uiDir) {
            await page.setRequestInterception(true);
            page.on('request', request => {
                const pathname = new URL(request.url()).pathname;
                const filename = pathname === '/' ? 'index.html' : path.basename(pathname);
                const asset = path.join(uiDir, filename);
                if (!pathname.startsWith('/v1/') && fs.existsSync(asset) && fs.statSync(asset).isFile()) {
                    const types = {'.html':'text/html', '.wasm':'application/wasm', '.js':'text/javascript', '.css':'text/css'};
                    request.respond({status:200, contentType:types[path.extname(asset)] || 'application/octet-stream', body:fs.readFileSync(asset)}).catch(()=>{});
                } else request.continue().catch(()=>{});
            });
        }
        const start = Date.now();
        await page.goto(url, {waitUntil:'domcontentloaded'});
        await page.waitForSelector('select[aria-label="Pane layout"]', {timeout:90000});
        async function edit(label, value) {
            await page.$eval(`${popup} [aria-label="${label}"]`, (element, value) => {
                if (element.type === 'checkbox') element.checked = value;
                else element.value = String(value);
                element.dispatchEvent(new Event('input', {bubbles:true}));
                element.dispatchEvent(new Event('change', {bubbles:true}));
            }, value);
            await sleep(500);
        }
        async function pixels(anchor, name) {
            const box = await anchor.boundingBox();
            // Sample only the scientific viewport, away from pane chrome, crosshair,
            // and the popup (which is opened in the right half of the plane).
            const clip = {x:box.x+box.width*.22, y:box.y+box.height*.25, width:box.width*.27, height:box.height*.45};
            const bytes = await page.screenshot({type:'png', clip});
            fs.writeFileSync(path.join(out, name+'.png'), bytes);
            return page.evaluate(async encoded => {
                const image = await createImageBitmap(await (await fetch('data:image/png;base64,'+encoded)).blob());
                const canvas = document.createElement('canvas'); canvas.width=image.width; canvas.height=image.height;
                const context=canvas.getContext('2d'); context.drawImage(image,0,0);
                const data=context.getImageData(0,0,canvas.width,canvas.height).data;
                let green=0, red=0, blue=0, greenSum=0, blueSum=0;
                for(let i=0;i<data.length;i+=4) {
                    const [r,g,b]=[data[i],data[i+1],data[i+2]];
                    if(g>15 && g>r*1.5 && g>b*1.5) { green++; greenSum+=g; }
                    if(r>15 && r>g*1.5 && r>b*1.5) red++;
                    if(b>15 && b>r*1.5 && b>g*1.5) { blue++; blueSum+=b; }
                }
                return {green, red, blue, greenSum, blueSum};
            }, bytes.toString('base64'));
        }
        async function waitPixels(anchor, name, predicate) {
            for(let i=0;i<80;i++) { const stats=await pixels(anchor,name); if(predicate(stats)) return stats; await sleep(200); }
            throw Error('Scientific image check failed: '+name);
        }
        for(const plane of ['xy','xz','yz']) {
            await page.select('select[aria-label="Pane layout"]',plane);
            await sleep(1200);
            for(let i=0;i<15;i++) {
                const count=sourceRequests; await sleep(1200);
                if(count===sourceRequests) break;
            }
            const anchor=await page.$('.pane.ortho:not(.hidden-pane) .raw-plane-anchor');
            if(!anchor) throw Error('No scientific viewport for '+plane);
            let baseline=await waitPixels(anchor,plane+'_baseline',s=>s.green>30 && s.red>30);
            const item={plane, baseline}; report.planes.push(item);
            if(!report.firstUsefulImageMs) report.firstUsefulImageMs=Date.now()-start;
            const box=await anchor.boundingBox();
            await page.mouse.move(box.x+box.width*.65,box.y+box.height*.55);
            await sleep(1000);
            baseline=await pixels(anchor,plane+'_baseline'); item.baseline=baseline;
            const beforeRequests=sourceRequests, opened=Date.now();
            await page.mouse.click(box.x+box.width*.65,box.y+box.height*.55,{button:'right'});
            await page.waitForSelector(popup+' [aria-label="2D image channel at pointer"]');
            item.menuLatencyMs=Date.now()-opened;
            const options=await page.$$eval(popup+' option',nodes=>nodes.map(n=>({value:n.value,text:n.textContent})));
            item.candidates=options;
            const target=options.find(option=>option.text.includes('AF594'));
            if(!target) throw Error('Placed AF594 image channel absent from '+plane);
            await page.select(popup+' select',target.value);
            const original=await page.$eval(popup,element=>({enabled:element.querySelector('[aria-label="Show picked image channel"]').checked,opacity:element.querySelector('[aria-label="Picked image opacity"]').value,color:element.querySelector('[aria-label="Picked image color"]').value}));
            restore=async()=>{await edit('Show picked image channel',original.enabled);await edit('Picked image opacity',original.opacity);await edit('Picked image color',original.color);};
            await sleep(400);
            item.menuTraffic=sourceTraffic.slice(beforeRequests);
            item.menuSourceRequests=sourceRequests-beforeRequests;
            if(item.menuSourceRequests!==0) throw Error('Opening a context menu fetched source pixels');
            item.openPixels=await pixels(anchor,plane+'_menu');
            if(Math.abs(item.openPixels.greenSum-baseline.greenSum)>baseline.greenSum*.15) throw Error('Opening menu changed scientific content beyond the pyramid-sampling tolerance');
            await edit('Picked image opacity',0);
            item.zero=await waitPixels(anchor,plane+'_zero',s=>s.greenSum<baseline.greenSum*.08 && s.red>baseline.red*.7);
            await edit('Picked image opacity',original.opacity);
            await waitPixels(anchor,plane+'_opacity_restored',s=>s.greenSum>baseline.greenSum*.9);
            await edit('Show picked image channel',false);
            item.hidden=await waitPixels(anchor,plane+'_hidden',s=>s.greenSum<baseline.greenSum*.08 && s.red>baseline.red*.7);
            await edit('Show picked image channel',original.enabled);
            await waitPixels(anchor,plane+'_shown',s=>s.greenSum>baseline.greenSum*.9);
            await edit('Picked image color','#0000ff');
            item.recolored=await waitPixels(anchor,plane+'_blue',s=>s.greenSum<baseline.greenSum*.08 && s.blueSum>baseline.greenSum*.5);
            await restore(); restore=null;
            await waitPixels(anchor,plane+'_restored',s=>Math.abs(s.greenSum-baseline.greenSum)<baseline.greenSum*.15);
            await page.screenshot({path:path.join(out,plane+'_menu_full.png')});
            await page.keyboard.press('Escape');
            await page.waitForSelector(popup,{hidden:true});
            // A corner outside the fitted image must not offer image channels.
            await page.mouse.click(box.x+10,box.y+35,{button:'right'});
            await page.waitForSelector(popup);
            item.emptySpace=await page.$eval(popup,e=>e.innerText);
            if(!item.emptySpace.includes('No visible image channel here.')) throw Error('Empty space offered unrelated images');
            await page.mouse.click(1490,20);
            await page.waitForSelector(popup,{hidden:true});
        }
        report.gpu=await page.evaluate(()=>{const gl=document.querySelector('.plane-workspace-canvas')?.getContext('webgl2'),ext=gl?.getExtension('WEBGL_debug_renderer_info');return ext?gl.getParameter(ext.UNMASKED_RENDERER_WEBGL):'unidentified';});
        report.complete=true;
    } finally {
        if(restore) await restore().catch(error=>report.errors.push('Restore failed: '+error));
        if(page&&!report.complete) await page.screenshot({path:path.join(out,'failure.png')}).catch(()=>{});
        fs.writeFileSync(path.join(out,'browser.json'),JSON.stringify(report,null,2));
        await browser.close();
    }
    if(!report.complete||report.errors.length) throw Error(JSON.stringify(report));
    console.log(JSON.stringify(report,null,2));
})().catch(error=>{console.error(error);process.exitCode=1;});
