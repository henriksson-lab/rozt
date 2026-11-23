// Production multi-hit picking and display editing. Restores all mesh display rows in finally.
const fs=require('fs'),path=require('path');
const puppeteer=require(process.env.PUPPETEER_MODULE||'/home/mahogny/.npm/_npx/668c188756b835f3/node_modules/puppeteer');
const [url,out,switchDataset='ahlgren-stitched-best_native_fit_review_2026111-10fec3c5',switchTitle='long_gradient']=process.argv.slice(2);fs.mkdirSync(out,{recursive:true});const sleep=ms=>new Promise(r=>setTimeout(r,ms));
(async()=>{const browser=await puppeteer.launch({headless:true,executablePath:'/usr/bin/google-chrome',args:['--no-sandbox','--disable-dev-shm-usage','--enable-webgl','--ignore-gpu-blocklist']});
const report={complete:false,url,dpr:Number(process.env.TEST_DPR||1),errors:[],picks:[]};let page,base,original,canvas;
async function api(route,body,method='PATCH'){return page.evaluate(async({route,body,method})=>{const r=await fetch(route,body===undefined?{}:{method,headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});if(!r.ok)throw Error(await r.text());return r.json();},{route,body,method});}
async function green(name){const bytes=await canvas.screenshot({type:'png'});fs.writeFileSync(path.join(out,name+'.png'),bytes);return page.evaluate(async b=>{const im=await createImageBitmap(await(await fetch('data:image/png;base64,'+b)).blob());const c=document.createElement('canvas');c.width=im.width;c.height=im.height;const x=c.getContext('2d');x.drawImage(im,0,0);const a=x.getImageData(0,0,c.width,c.height).data;let green=0,cyan=0,gold=0;for(let i=0;i<a.length;i+=4){const [r,g,b]=[a[i],a[i+1],a[i+2]];if(g>20&&g>r*1.5&&g>b*1.5)green++;if(g>65&&b>65&&g>r*1.25&&b>r*1.25)cyan++;if(r>100&&g>60&&g>r*.55&&r>b*1.5)gold++;}return{green,cyan,gold};},bytes.toString('base64'));}
async function waitGreen(name,predicate){for(let i=0;i<80;i++){await sleep(150);const s=await green(name);if(predicate(s))return s;}throw Error('Scientific pixels failed '+name);}
async function rightClick(x,y){await page.keyboard.press('Escape');const start=Date.now();const responsePromise=page.waitForResponse(r=>r.url().endsWith('/scene/object-pick'),{timeout:15000});await page.mouse.click(x,y,{button:'right'});const response=await responsePromise;const result=await response.json();if(response.status()!==200)throw Error(JSON.stringify(result));await page.waitForFunction(()=>{const e=document.querySelector('.scene-object-context-menu');return e&&!e.innerText.includes('Finding objects');});
report.picks.push({x,y,datasetRoute:new URL(response.url()).pathname,latencyMs:Date.now()-start,...result,request:JSON.parse(response.request().postData())});return result;}
const popup='.scene-object-context-menu';
try{page=await browser.newPage();await page.setViewport({width:1600,height:1100,deviceScaleFactor:report.dpr});let route;
page.on('response',r=>{if(r.url().endsWith('/physical-objects'))route=new URL(r.url()).pathname;if(r.status()>=400&&!r.url().endsWith('favicon.ico'))report.errors.push(r.status()+' '+r.url());});page.on('pageerror',e=>report.errors.push(String(e)));
await page.goto(url,{waitUntil:'domcontentloaded'});await page.waitForSelector('[aria-label="Surface opacity"]',{timeout:90000});await page.waitForFunction(()=>document.querySelector('select[aria-label="Pane layout"]')?.value==='3d',{timeout:30000});base=route;original=await api(base);fs.writeFileSync(path.join(out,'original_display.json'),JSON.stringify(original,null,2));
for(const a of original.annotations)await api(base+'/'+a.id,{visible:true,opacity:1,wireframe:false,colorOverrideSrgb:a.label.startsWith('5a')?[0,255,0]:[255,0,255]});
await page.goto(url,{waitUntil:'domcontentloaded'});await page.waitForSelector('[aria-label="Surface opacity"]',{timeout:90000});await page.waitForFunction(()=>document.querySelector('select[aria-label="Pane layout"]')?.value==='3d',{timeout:30000});canvas=await page.$('canvas.pane-canvas:not([hidden]),canvas.volume-canvas:not([hidden])');
const initial=await waitGreen('initial',s=>s.green>5000&&s.cyan>100&&s.gold>100);const box=await canvas.boundingBox();let point;
for(const [fx,fy] of [[.5,.5],[.45,.5],[.55,.5],[.5,.4],[.4,.4],[.6,.6],[.4,.6],[.6,.4],[.45,.65],[.55,.65],[.35,.5]]){
 const x=box.x+box.width*fx,y=box.y+box.height*fy;const pick=await rightClick(x,y);if(pick.hits.filter(h=>h.target.kind==='mesh').length>=2){point={x,y,pick};break;}}
if(!point)throw Error('No overlapping pair of meshes found in the real projected tissue');
const mesh5a=point.pick.hits.findIndex(h=>h.target.kind==='mesh'&&h.label.startsWith('5a'));if(mesh5a<0)throw Error('5a absent');await page.select(popup+' select[aria-label="3D object at pointer"]',String(mesh5a));
await page.waitForFunction(()=>document.querySelector('.scene-object-context-menu [aria-label="Surface name"]')?.value.startsWith('5a'));
if(!await page.$eval('button.annotation-row.active',e=>e.innerText.startsWith('5a')))throw Error('sidebar selection did not follow picked object');
const popupBaseline=await green('popup_before_edit');
await page.$eval(popup+' [aria-label="Surface opacity"]',e=>{e.value='0';e.dispatchEvent(new Event('input',{bubbles:true}));e.dispatchEvent(new Event('change',{bubbles:true}));});
report.zero=await waitGreen('popup_zero_opacity',s=>s.green<initial.green*.02&&s.cyan>100&&s.gold>100);
await page.waitForFunction(()=>document.querySelector('.control-panel [aria-label="Surface opacity"]')?.value==='0');
await page.$eval(popup+' [aria-label="Surface opacity"]',e=>{e.value='100';e.dispatchEvent(new Event('input',{bubbles:true}));e.dispatchEvent(new Event('change',{bubbles:true}));});
await waitGreen('popup_restored',s=>s.green>popupBaseline.green*.85);
await page.click(popup+' [aria-label="Show surface"]');await waitGreen('popup_hidden',s=>s.green<initial.green*.02);await page.click(popup+' [aria-label="Show surface"]');await waitGreen('popup_shown',s=>s.green>popupBaseline.green*.85);
await page.screenshot({path:path.join(out,'popup_full_ui.png')});await page.keyboard.press('Escape');await page.waitForSelector(popup,{hidden:true});
// An empty corner must not offer every surface in the dataset.
const miss=await rightClick(box.x+12,box.y+35);if(miss.hits.length)throw Error('Empty-space click offered unrelated geometry');await page.keyboard.press('Escape');
// Volume bounds remain selectable alongside the meshes even though this review's coordinate-frame scalar array is empty.
await page.click('[aria-label="3D view options"]');if(!await page.$eval('label[title="Show intensity image volumes while retaining segmentation and object overlays"] input',e=>e.checked))await page.click('label[title="Show intensity image volumes while retaining segmentation and object overlays"] input');await page.click('[aria-label="3D view options"]');await sleep(600);
const volumePick=await rightClick(point.x,point.y);if(!volumePick.hits.some(h=>h.target.kind==='imageChannel')||volumePick.hits.filter(h=>h.target.kind==='mesh').length<2)throw Error('Volume domain suppressed rear mesh candidates');
const vi=volumePick.hits.findIndex(h=>h.target.kind==='imageChannel');await page.select(popup+' select[aria-label="3D object at pointer"]',String(vi));await page.waitForSelector(popup+' [aria-label="Picked image opacity"]');await page.waitForFunction(v=>document.querySelector('.scene-object-context-menu select')?.value===String(v),{},vi);
report.longObjectNameFits=await page.$eval(popup,e=>{const a=e.getBoundingClientRect(),b=e.querySelector('select').getBoundingClientRect();return b.left>=a.left&&b.right<=a.right;});if(!report.longObjectNameFits)throw Error('Object chooser overflows popup');
const oldOpacity=await page.$eval(popup+' [aria-label="Picked image opacity"]',e=>e.value);await page.$eval(popup+' [aria-label="Picked image opacity"]',e=>{e.value='45';e.dispatchEvent(new Event('input',{bubbles:true}));e.dispatchEvent(new Event('change',{bubbles:true}));});await page.waitForFunction(()=>document.querySelector('.scene-object-context-menu [aria-label="Picked image opacity"]')?.value==='45');
await page.$eval(popup+' [aria-label="Picked image opacity"]',(e,v)=>{e.value=v;e.dispatchEvent(new Event('input',{bubbles:true}));e.dispatchEvent(new Event('change',{bubbles:true}));},oldOpacity);await sleep(400);await page.keyboard.press('Escape');
// Cancel a delayed picker before its response. It must not reopen its menu.
await page.setRequestInterception(true);let delayed=false;page.on('request',request=>{if(!delayed&&request.url().endsWith('/scene/object-pick')){delayed=true;setTimeout(()=>request.continue().catch(()=>{}),800);}else request.continue().catch(()=>{});});
await page.mouse.click(point.x,point.y,{button:'right'});await sleep(100);await page.keyboard.press('Escape');await sleep(1000);if(await page.$(popup))throw Error('Cancelled pick reopened context menu');report.cancelledDelayedPick=delayed;
// Keep the same WASM session while replacing dataset component owners.
await page.setRequestInterception(false);await page.keyboard.press('Escape');
const alternate=switchDataset;
await page.evaluate(dataset=>{history.pushState(null,'','/?dataset='+encodeURIComponent(dataset));window.dispatchEvent(new PopStateEvent('popstate'));},alternate);
await page.waitForFunction(title=>document.querySelector('.tab.active .tab-name')?.textContent.includes(title)&&document.querySelector('[aria-label="Surface name"]')?.value.startsWith('5a'),{timeout:30000},switchTitle);
await page.select('select[aria-label="Pane layout"]','3d');await sleep(1500);
canvas=await page.$('canvas.pane-canvas:not([hidden]),canvas.volume-canvas:not([hidden])');
const switched=await canvas.boundingBox();const switchedPick=await rightClick(switched.x+switched.width*.5,switched.y+switched.height*.5);
await waitGreen('after_dataset_switch',s=>s.cyan>1000&&s.gold>1000);if(report.picks.at(-1).datasetRoute===report.picks[0].datasetRoute)throw Error('Picker retained previous dataset route');report.sameSessionDatasetSwitch={completed:true,hitCount:switchedPick.hits.length};
report.complete=true;
}finally{if(page&&!report.complete)await page.screenshot({path:path.join(out,'failure_full_ui.png')}).catch(()=>{});if(page&&original&&base){for(const a of original.annotations){const m=a.geometry.MeshAsset||a.geometry.TriangleMesh;await api(base+'/'+a.id,{visible:a.visible,opacity:a.opacity??1,colorSrgb:a.color_srgb,resetColor:!a.color_override_srgb,...(a.color_override_srgb?{colorOverrideSrgb:a.color_override_srgb}:{}),wireframe:m.wireframe,...(a.geometry.MeshAsset?{smoothShading:m.smoothShading,twoSided:m.twoSided}:{})});}report.exactDisplayRestoration=JSON.stringify(await api(base))===JSON.stringify(original);}fs.writeFileSync(path.join(out,'browser.json'),JSON.stringify(report,null,2));await browser.close();}
if(!report.complete||report.errors.length||!report.exactDisplayRestoration)throw Error(JSON.stringify(report));console.log(JSON.stringify({complete:true,picks:report.picks.map(p=>({latencyMs:p.latencyMs,targets:p.hits.map(h=>h.target)})),errors:report.errors,exactDisplayRestoration:report.exactDisplayRestoration}));
})().catch(e=>{console.error(e);process.exitCode=1;});
