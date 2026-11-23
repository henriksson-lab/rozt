// Read-only production 3D hit/payload test plus noncopyable-response menu cases.
const fs=require('fs'),path=require('path');
const puppeteer=require('/home/mahogny/.npm/_npx/668c188756b835f3/node_modules/puppeteer');
const [url,out,bundleArg]=process.argv.slice(2);
if(!url||!out)throw Error('usage: URL OUTPUT [ISOLATED_UI_BUNDLE]');
fs.mkdirSync(out,{recursive:true});
const bundle=bundleArg&&path.resolve(bundleArg);
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
(async()=>{
 const browser=await puppeteer.launch({headless:true,executablePath:'/usr/bin/google-chrome',args:['--no-sandbox','--disable-dev-shm-usage']});
 const report={complete:false,url,bundle,errors:[],cases:[]};let page;
 const token=new URL(url).searchParams.get('sharedView');
 if(token){const r=await fetch(new URL('/v1/shared-views/'+encodeURIComponent(token),url));if(!r.ok)throw Error(await r.text());report.expectedDatasetId=(await r.json()).datasetId;}
 try {
  page=await browser.newPage();await page.setViewport({width:1440,height:1000});
  await page.evaluateOnNewDocument(()=>Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async text=>{window.__testCopiedPosition=text;}}}));
  let injected=null;
  await page.setRequestInterception(true);
  page.on('request',request=>{
   const u=new URL(request.url());
   if(u.pathname.endsWith('/scene/object-pick')&&injected!==null){const body=JSON.stringify(injected);injected=null;request.respond({status:200,contentType:'application/json',body}).catch(()=>{});return;}
   if(bundle&&u.origin===new URL(url).origin&&!u.pathname.startsWith('/v1/')){
    const file=path.resolve(bundle,u.pathname==='/'?'index.html':u.pathname.slice(1));
    if(file.startsWith(bundle+path.sep)&&fs.existsSync(file)&&fs.statSync(file).isFile()){
     const type={'.html':'text/html','.js':'application/javascript','.wasm':'application/wasm','.css':'text/css','.svg':'image/svg+xml'}[path.extname(file)]||'application/octet-stream';
     request.respond({status:200,contentType:type,body:fs.readFileSync(file)}).catch(()=>{});return;
    }
   }
   request.continue().catch(()=>{});
  });
  page.on('pageerror',e=>report.errors.push(String(e)));
  page.on('response',r=>{if(r.status()>=400&&!r.url().endsWith('favicon.ico'))report.errors.push(`${r.status()} ${r.url()}`);});
  await page.goto(url,{waitUntil:'domcontentloaded',timeout:90000});
  await page.waitForFunction(()=>document.querySelector('select[aria-label="Pane layout"]')?.value==='3d',{timeout:90000});
  await page.waitForFunction(()=>document.body.innerText.includes('Server volume final'),{timeout:90000});await sleep(500);
  const canvas=await page.$('canvas.pane-canvas:not([hidden]),canvas.volume-canvas:not([hidden])');if(!canvas)throw Error('Missing scientific canvas');
  const pixels=await canvas.screenshot({type:'png'});fs.writeFileSync(path.join(out,'scientific_view.png'),pixels);
  report.scientificColoredPixels=await page.evaluate(async b=>{const im=await createImageBitmap(await(await fetch('data:image/png;base64,'+b)).blob());const c=document.createElement('canvas');c.width=im.width;c.height=im.height;const ctx=c.getContext('2d');ctx.drawImage(im,0,0);const p=ctx.getImageData(0,0,c.width,c.height).data;let n=0;for(let i=0;i<p.length;i+=4){if(Math.max(p[i],p[i+1],p[i+2])>50&&Math.max(p[i],p[i+1],p[i+2])-Math.min(p[i],p[i+1],p[i+2])>30)n++;}return n;},pixels.toString('base64'));
  if(report.scientificColoredPixels<1000)throw Error('Real scientific geometry absent');
  const box=await canvas.boundingBox();
  const rightClick=async(payload)=>{await page.keyboard.press('Escape');if(payload!==undefined)injected=payload;const response=page.waitForResponse(r=>r.url().endsWith('/scene/object-pick'),{timeout:30000});await page.mouse.click(box.x+box.width*.5,box.y+box.height*.5,{button:'right'});const r=await response;const result=await r.json();if(r.status()!==200)throw Error(JSON.stringify(result));await page.waitForFunction(()=>{const e=document.querySelector('.scene-object-context-menu');return e&&!e.textContent.includes('Finding objects');},{timeout:30000});return result;};
  const copyVisible=()=>page.evaluate(()=>Array.from(document.querySelectorAll('.scene-object-context-menu button')).some(b=>b.textContent.trim()==='Copy position'));
  const real=await rightClick();report.realHits=real.hits;
  const index=real.hits.findIndex(h=>h.target.kind==='mesh'&&h.surfacePosition);
  if(index<0)throw Error('Real center hit lacks a mesh surface position');
  await page.select('.scene-object-context-menu select',String(index));
  await page.waitForFunction(()=>Array.from(document.querySelectorAll('.scene-object-context-menu button')).some(b=>b.textContent.trim()==='Copy position'));
  await page.evaluate(()=>Array.from(document.querySelectorAll('.scene-object-context-menu button')).find(b=>b.textContent.trim()==='Copy position').click());
  await page.waitForFunction(()=>!!window.__testCopiedPosition);
  const copied=JSON.parse(await page.evaluate(()=>window.__testCopiedPosition));report.copied=copied;
  const hit=real.hits[index];
  if(copied.objectId!==hit.target.id||JSON.stringify(copied.physicalXyz)!==JSON.stringify(hit.surfacePosition.physicalXyz)||JSON.stringify(copied.coordinateUnits)!==JSON.stringify(hit.surfacePosition.coordinateUnits)||copied.datasetId!==report.expectedDatasetId||!copied.datasetRoute||!copied.serverOrigin)throw Error('Copied intersection/source identity differs from real hit');
  report.cases.push('real_mesh_intersection_copies_exact_position_and_source');
  await page.screenshot({path:path.join(out,'valid_mesh_menu.png')});
  await rightClick({hits:[hit,{target:{kind:'imageChannel',layerId:0,channel:0},label:'Volume bounds test',distance:hit.distance}]});
  if(!await copyVisible())throw Error('Valid mesh disappeared from multi-hit copy capability');
  await page.select('.scene-object-context-menu select','1');await sleep(100);
  if(await copyVisible())throw Error('Copy position visible for image-volume bounds');
  report.cases.push('image_volume_bounds_hide_copy');await page.screenshot({path:path.join(out,'volume_bounds_menu.png')});
  await page.select('.scene-object-context-menu select','0');await sleep(100);if(!await copyVisible())throw Error('Selecting valid mesh did not restore copy');
  report.cases.push('multi_hit_selection_restores_mesh_copy');
  const noPosition={...hit};delete noPosition.surfacePosition;
  await rightClick({hits:[noPosition]});if(await copyVisible())throw Error('Copy visible without a mesh intersection');
  report.cases.push('mesh_without_intersection_hides_copy');await page.screenshot({path:path.join(out,'no_position_menu.png')});
  await rightClick({hits:[]});if(await copyVisible())throw Error('Copy visible for empty hit');
  report.cases.push('empty_hit_hides_copy');
  report.complete=true;
 } finally {
  if(page&&!report.complete)await page.screenshot({path:path.join(out,'failure.png')}).catch(()=>{});
  fs.writeFileSync(path.join(out,'browser.json'),JSON.stringify(report,null,2));await browser.close();
 }
 if(!report.complete||report.errors.length)throw Error(JSON.stringify(report));
 console.log(JSON.stringify({complete:report.complete,cases:report.cases,scientificColoredPixels:report.scientificColoredPixels,errors:report.errors}));
})().catch(e=>{console.error(e);process.exitCode=1;});
