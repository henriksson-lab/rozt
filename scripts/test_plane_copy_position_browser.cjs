// Read-only real-dataset clipboard integration, with an independent pane projection oracle.
const fs=require('fs'),path=require('path');
const puppeteer=require(process.env.PUPPETEER_MODULE||'/home/mahogny/.npm/_npx/668c188756b835f3/node_modules/puppeteer');
const [url,out,bundle]=process.argv.slice(2);
if(!url||!out)throw Error('URL OUTPUT [RELEASE_UI_DIRECTORY]');
fs.mkdirSync(out,{recursive:true});
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
const report={complete:false,dpr:Number(process.env.TEST_DPR||1),errors:[],cases:[]};
(async()=>{
 const browser=await puppeteer.launch({headless:true,executablePath:'/usr/bin/google-chrome',args:['--no-sandbox','--disable-dev-shm-usage','--enable-webgl','--ignore-gpu-blocklist']});
 let page;
 try{
  page=await browser.newPage();await page.setViewport({width:1500,height:1000,deviceScaleFactor:report.dpr});
  await page.evaluateOnNewDocument(()=>{
   window.__copied='';window.__copyMode='modern';
   Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async text=>{if(window.__copyMode!=='modern')throw Error('denied');window.__copied=text;}}});
   const original=Document.prototype.execCommand;
   Document.prototype.execCommand=function(command,...args){if(command==='copy'){if(window.__copyMode==='denied')return false;window.__copied=document.querySelector('textarea[readonly]')?.value;return true;}return original.call(this,command,...args);};
  });
  page.on('pageerror',e=>report.errors.push(String(e)));
  if(bundle){await page.setRequestInterception(true);page.on('request',request=>{
   const u=new URL(request.url()),filename=u.pathname==='/'?'index.html':path.basename(u.pathname),asset=path.join(bundle,filename);
   if(u.origin===new URL(url).origin&&!u.pathname.startsWith('/v1/')&&fs.existsSync(asset)&&fs.statSync(asset).isFile()){
    request.respond({status:200,contentType:{'.html':'text/html','.js':'application/javascript','.wasm':'application/wasm','.css':'text/css'}[path.extname(asset)]||'application/octet-stream',body:fs.readFileSync(asset)}).catch(()=>{});
   }else request.continue().catch(()=>{});
  });}
  const descriptorPromise=page.waitForResponse(r=>/\/v1\/datasets\/[^/]+\/image$/.test(new URL(r.url()).pathname),{timeout:90000});
  await page.goto(url,{waitUntil:'domcontentloaded',timeout:90000});
  const descriptorResponse=await descriptorPromise,descriptor=await descriptorResponse.json();
  report.descriptor=descriptor;const route=decodeURIComponent(new URL(descriptorResponse.url()).pathname.split('/')[3]);
  await page.waitForSelector('select[aria-label="Pane layout"]',{timeout:90000});
  await sleep(2000);
  const popup='[aria-label="2D image display"]';
  async function copy(mode='modern'){
   await page.evaluate(mode=>{window.__copyMode=mode;window.__copied='';},mode);
   await page.evaluate(popup=>[...document.querySelectorAll(popup+' button')].find(b=>b.textContent.trim()==='Copy position').click(),popup);
   if(mode==='denied'){
    await page.waitForFunction(p=>document.querySelector(p+' [role="status"]')?.textContent.includes('Could not copy position'),{},popup);return null;
   }
   await page.waitForFunction(()=>!!window.__copied);
   await page.waitForFunction(p=>document.querySelector(p+' [role="status"]')?.textContent==='Position copied',{},popup);
   return JSON.parse(await page.evaluate(()=>window.__copied));
  }
  function near(actual,expected,label){if(actual.length!==expected.length||actual.some((v,i)=>!Number.isFinite(v)||Math.abs(v-expected[i])>1e-6*Math.max(1,Math.abs(expected[i]))))throw Error(label+' '+JSON.stringify({actual,expected}));}
  for(const plane of ['xy','xz','yz']){
   await page.select('select[aria-label="Pane layout"]',plane);await sleep(1500);
   const pane=await page.$('.pane.ortho:not(.hidden-pane)');
   // The existing pane-menu camera export independently identifies focus, zoom and timepoint.
   await pane.$eval('details.pane-menu',e=>{e.open=true;[...e.querySelectorAll('button')].find(b=>b.textContent.trim()==='Copy position').click();});
   await page.waitForFunction(()=>!!window.__copied);
   const view=JSON.parse(await page.evaluate(()=>window.__copied));
   await pane.$eval('details.pane-menu',e=>e.open=false);
   const box=await pane.boundingBox(),axes={xy:[0,1,2],xz:[0,2,1],yz:[1,2,0]}[plane];
   const [h,v,c]=axes,shape=descriptor.voxelShapeXyz,spacing=descriptor.voxelSpacingXyz;
   const fit=Math.min(box.width/(shape[h]*spacing[h]),box.height/(shape[v]*spacing[v]));
   const click=[Math.round(box.x+box.width*.61),Math.round(box.y+box.height*.43)];
   const expected=[...view.focus];expected[h]+=(click[0]-box.x-box.width*.5)/(fit*spacing[h]*view.zoom);expected[v]+=(click[1]-box.y-box.height*.5)/(fit*spacing[v]*view.zoom);
   const readout=await pane.$eval('.slice-position,.pane-status',e=>e.textContent).catch(()=>null);
   await page.mouse.click(...click,{button:'right'});await page.waitForSelector(popup);
   const copied=await copy();
   // Plane cut is the crosshair sample index (not a voxel-edge coordinate or +half voxel).
   const crosshair=await page.evaluate(()=>document.body.innerText.match(/crosshair (\d+) (\d+) (\d+) of/));
   if(!crosshair)throw Error('No crosshair oracle');expected[c]=Number(crosshair[c+1]);
   near(copied.voxelXyz,expected,plane+' voxel coordinates');
   const transform=descriptor.layers.find(l=>l.instanceId==='primary').transform;
   if(transform.placement&&!transform.placement.rotation?.every((v,i)=>v===[0,0,0,1][i]))throw Error('Oracle requires unrotated primary calibration');
   const physical=expected.map((v,i)=>v*transform.scale[i]+transform.translation[i]);
   near(copied.physicalXyz,physical,plane+' physical coordinates');
   if(copied.datasetId!==descriptor.sourceId+'::'+descriptor.datasetId||copied.datasetRoute!==route||copied.serverOrigin!==new URL(url).origin||copied.plane.toLowerCase()!==plane||copied.timepoint!==view.timepoint||JSON.stringify(copied.coordinateUnits)!==JSON.stringify(descriptor.spatialUnitsXyz))throw Error('Clipboard provenance mismatch '+JSON.stringify(copied));
   const chooser=await page.$(popup+' select');
   if(chooser){const values=await page.$$eval(popup+' option',e=>e.map(e=>e.value));if(values.length>1){await page.select(popup+' select',values.at(-1));near((await copy()).physicalXyz,copied.physicalXyz,'Channel selection moved clicked position');}}
   const fallback=await copy('legacy');near(fallback.physicalXyz,copied.physicalXyz,'HTTP fallback changed position');
   await copy('denied');near((await copy()).physicalXyz,copied.physicalXyz,'Retry changed position');
   report.cases.push({plane,click,copied,readout,legacyFallback:true,denialAndRetry:true});
   await page.screenshot({path:path.join(out,plane+'_copied.png')});await page.keyboard.press('Escape');
   await page.evaluate(()=>{window.__copied='';});
   // Copying a plane location does not require an image-channel candidate.
   await page.mouse.click(Math.round(box.x+10),Math.round(box.y+35),{button:'right'});
   await page.waitForSelector(popup);
   const outside=await copy();
   if(!outside.physicalXyz.every(Number.isFinite)||outside.plane!==copied.plane)throw Error('Empty-plane position is not copyable');
   report.cases.at(-1).emptyPlaneCopy=outside;
   await page.keyboard.press('Escape');await page.evaluate(()=>{window.__copied='';});
  }
  report.complete=true;
 }finally{
  if(page&&!report.complete)await page.screenshot({path:path.join(out,'failure.png')}).catch(()=>{});
  fs.writeFileSync(path.join(out,'browser.json'),JSON.stringify(report,null,2));await browser.close();
 }
 if(!report.complete||report.errors.length)throw Error(JSON.stringify(report));
 console.log(JSON.stringify({complete:true,cases:report.cases,errors:report.errors},null,2));
})().catch(e=>{console.error(e);process.exitCode=1;});
