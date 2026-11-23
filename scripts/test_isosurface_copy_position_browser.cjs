// Real-data 3D isosurface Copy position test. Switches the enabled channel(s) of the shared
// view to Isosurface in the live UI (no persisted state is written), right-clicks rendered
// surface pixels and checks the copied coordinate against the server's isosurface hit.
// usage: URL OUTPUT [ISOLATED_UI_BUNDLE]
const fs=require('fs'),path=require('path');
const puppeteer=require('/home/mahogny/.npm/_npx/668c188756b835f3/node_modules/puppeteer');
const [url,out,bundleArg]=process.argv.slice(2);
if(!url||!out)throw Error('usage: URL OUTPUT [ISOLATED_UI_BUNDLE]');
fs.mkdirSync(out,{recursive:true});
const bundle=bundleArg&&path.resolve(bundleArg);
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
(async()=>{
 const browser=await puppeteer.launch({headless:true,executablePath:'/usr/bin/google-chrome',args:['--no-sandbox','--disable-dev-shm-usage','--enable-unsafe-webgpu','--enable-features=Vulkan']});
 const report={complete:false,url,bundle,errors:[],cases:[],clicks:[]};let page;
 try {
  page=await browser.newPage();await page.setViewport({width:1440,height:1000});
  await page.evaluateOnNewDocument(()=>Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async text=>{window.__testCopiedPosition=text;}}}));
  if(bundle){
   await page.setRequestInterception(true);
   page.on('request',request=>{
    const u=new URL(request.url());
    if(u.origin===new URL(url).origin&&!u.pathname.startsWith('/v1/')){
     const file=path.resolve(bundle,u.pathname==='/'?'index.html':u.pathname.slice(1));
     if(file.startsWith(bundle+path.sep)&&fs.existsSync(file)&&fs.statSync(file).isFile()){
      const type={'.html':'text/html','.js':'application/javascript','.wasm':'application/wasm','.css':'text/css','.svg':'image/svg+xml'}[path.extname(file)]||'application/octet-stream';
      request.respond({status:200,contentType:type,body:fs.readFileSync(file)}).catch(()=>{});return;
     }
    }
    request.continue().catch(()=>{});
   });
  }
  page.on('pageerror',e=>report.errors.push(String(e)));
  page.on('response',r=>{if(r.status()>=400&&!r.url().endsWith('favicon.ico'))report.errors.push(`${r.status()} ${r.url()}`);});
  const t0=Date.now();
  await page.goto(url,{waitUntil:'domcontentloaded',timeout:90000});
  await page.waitForFunction(()=>document.body.innerText.includes('Server volume final'),{timeout:120000});
  report.firstFinalMs=Date.now()-t0;
  // Switch every channel whose 3D mode is "volume" to isosurface (enabled channels only matter).
  const switched=await page.evaluate(()=>{let n=0;for(const s of document.querySelectorAll('label.channel-volume-toggle select')){if(s.value==='volume'){s.value='isosurface';s.dispatchEvent(new Event('change',{bubbles:true}));n++;}}return n;});
  report.switchedChannels=switched;
  if(!switched)throw Error('No channel 3D mode select found');
  await sleep(1500);
  await page.waitForFunction(()=>document.body.innerText.includes('Server volume final'),{timeout:120000});await sleep(1500);
  const canvas=await page.$('canvas.pane-canvas:not([hidden]),canvas.volume-canvas:not([hidden])');if(!canvas)throw Error('Missing scientific canvas');
  const pixels=await canvas.screenshot({type:'png'});fs.writeFileSync(path.join(out,'isosurface_view.png'),pixels);
  const box=await canvas.boundingBox();
  // Choose bright scientific pixels of the isosurface rendering as click targets.
  const targets=await page.evaluate(async b=>{const im=await createImageBitmap(await(await fetch('data:image/png;base64,'+b)).blob());const c=document.createElement('canvas');c.width=im.width;c.height=im.height;const ctx=c.getContext('2d');ctx.drawImage(im,0,0);const p=ctx.getImageData(0,0,c.width,c.height).data;const bright=[];let n=0;
   for(let y=Math.floor(c.height*.2);y<c.height*.8;y+=7)for(let x=Math.floor(c.width*.2);x<c.width*.8;x+=7){const i=(y*c.width+x)*4;const m=Math.max(p[i],p[i+1],p[i+2]);if(m>90){bright.push([x/c.width,y/c.height,m]);}}
   for(let i=0;i<p.length;i+=4){if(Math.max(p[i],p[i+1],p[i+2])>60)n++;}
   bright.sort((a,b)=>b[2]-a[2]);const pick=[];for(const t of bright){if(pick.every(q=>Math.hypot(q[0]-t[0],q[1]-t[1])>.08))pick.push(t);if(pick.length>=3)break;}return {pick,bright:n,total:c.width*c.height};},pixels.toString('base64'));
  report.surfacePixels=targets.bright;report.totalPixels=targets.total;
  if(targets.bright<500||!targets.pick.length)throw Error('No rendered isosurface pixels: '+JSON.stringify(targets));
  const clickAt=async([fx,fy])=>{await page.keyboard.press('Escape');await page.evaluate(()=>{window.__testCopiedPosition=undefined;});
   const response=page.waitForResponse(r=>r.url().endsWith('/scene/object-pick'),{timeout:60000});const ts=Date.now();
   await page.mouse.click(box.x+box.width*fx,box.y+box.height*fy,{button:'right'});const r=await response;const result=await r.json();if(r.status()!==200)throw Error(JSON.stringify(result));
   await page.waitForFunction(()=>{const e=document.querySelector('.scene-object-context-menu');return e&&!e.textContent.includes('Finding objects');},{timeout:30000});return {result,ms:Date.now()-ts};};
  for(const t of [...targets.pick,[0.03,0.03,0]]){
   const {result,ms}=await clickAt(t);const entry={fraction:t.slice(0,2),pickMs:ms,hits:result.hits};report.clicks.push(entry);
   const index=result.hits.findIndex(h=>h.target.kind==='imageChannel'&&h.surfacePosition);
   entry.copyVisible=await page.evaluate(()=>Array.from(document.querySelectorAll('.scene-object-context-menu button')).some(b=>b.textContent.trim()==='Copy position'));
   if(index<0){continue;}
   await page.select('.scene-object-context-menu select',String(index));
   await page.waitForFunction(()=>Array.from(document.querySelectorAll('.scene-object-context-menu button')).some(b=>b.textContent.trim()==='Copy position'));
   await page.screenshot({path:path.join(out,`menu_${report.clicks.length}.png`)});
   await page.evaluate(()=>Array.from(document.querySelectorAll('.scene-object-context-menu button')).find(b=>b.textContent.trim()==='Copy position').click());
   await page.waitForFunction(()=>!!window.__testCopiedPosition,{timeout:10000});
   const copied=JSON.parse(await page.evaluate(()=>window.__testCopiedPosition));entry.copied=copied;
   const hit=result.hits[index];
   if(JSON.stringify(copied.physicalXyz)!==JSON.stringify(hit.surfacePosition.physicalXyz)||JSON.stringify(copied.voxelXyz)!==JSON.stringify(hit.surfacePosition.voxelXyz)||copied.imageChannel!==hit.target.channel)throw Error('Copied position differs from isosurface hit');
  }
  const copiedClicks=report.clicks.filter(c=>c.copied);
  if(!copiedClicks.length)throw Error('No surface click produced an isosurface position');
  report.cases.push(`isosurface_copy_${copiedClicks.length}_of_${targets.pick.length}_surface_clicks`);
  const corner=report.clicks[report.clicks.length-1];
  if(corner.copied)throw Error('Background corner click produced a surface position');
  report.cases.push('background_click_has_no_isosurface_position');
  report.complete=true;
 } finally {
  if(page&&!report.complete)await page.screenshot({path:path.join(out,'failure.png')}).catch(()=>{});
  fs.writeFileSync(path.join(out,'browser.json'),JSON.stringify(report,null,2));await browser.close();
 }
 if(!report.complete||report.errors.length)throw Error(JSON.stringify(report.errors));
 console.log(JSON.stringify({complete:report.complete,cases:report.cases,clicks:report.clicks.map(c=>({fraction:c.fraction,pickMs:c.pickMs,copyVisible:c.copyVisible,copied:c.copied&&{physicalXyz:c.copied.physicalXyz,voxelXyz:c.copied.voxelXyz,units:c.copied.coordinateUnits}}))}));
})().catch(e=>{console.error(e);process.exitCode=1;});
