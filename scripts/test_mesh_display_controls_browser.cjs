// Exact-production regression: authored annotation bindings must not restore stale mesh styles.
// All persisted display properties are restored in finally; annotations/geometry are untouched.
const fs=require('fs'),path=require('path'),crypto=require('crypto');
const puppeteer=require(process.env.PUPPETEER_MODULE||'/home/mahogny/.npm/_npx/668c188756b835f3/node_modules/puppeteer');
const [url,out]=process.argv.slice(2);if(!url||!out)throw Error('usage: URL OUTPUT');fs.mkdirSync(out,{recursive:true});
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
(async()=>{const browser=await puppeteer.launch({headless:true,executablePath:'/usr/bin/google-chrome',args:['--no-sandbox','--disable-dev-shm-usage','--enable-webgl','--ignore-gpu-blocklist']});
let page,canvas,base,original;const report={complete:false,url,dpr:Number(process.env.TEST_DPR||1),steps:[],errors:[],wire:[]};
async function api(route,body){return page.evaluate(async({route,body})=>{const r=await fetch(route,body===undefined?{}:{method:'PATCH',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});if(!r.ok)throw Error(await r.text());return r.json();},{route,body});}
async function patch(id,body){return api(base+'/'+id,body);}
async function pixels(name){const bytes=await canvas.screenshot({type:'png'});const stats=await page.evaluate(async b=>{const image=await createImageBitmap(await(await fetch('data:image/png;base64,'+b)).blob());const c=document.createElement('canvas');c.width=image.width;c.height=image.height;const ctx=c.getContext('2d');ctx.drawImage(image,0,0);const data=ctx.getImageData(0,0,c.width,c.height).data;let green=0,red=0,energy=0,cyan=0,gold=0;for(let y=32;y<c.height-32;y++)for(let x=32;x<c.width-32;x++){if(x>c.width*.82&&y>c.height*.78)continue;const i=(y*c.width+x)*4,r=data[i],g=data[i+1],b=data[i+2];if(g>20&&g>r*1.5&&g>b*1.5){green++;energy+=g;}if(r>35&&r>g*1.5&&r>b*1.5)red++;if(g>65&&b>65&&g>r*1.25&&b>r*1.25)cyan++;if(r>100&&g>60&&g>r*.55&&r>b*1.5)gold++;}return{green,red,greenEnergy:energy,cyan,gold,width:c.width,height:c.height};},bytes.toString('base64'));stats.hash=crypto.createHash('sha256').update(bytes).digest('hex');fs.writeFileSync(path.join(out,name+'.png'),bytes);return stats;}
async function wait(name,predicate){const start=Date.now();for(let i=0;i<100;i++){await sleep(150);const stats=await pixels(name);if(predicate(stats)&&!await page.evaluate(()=>document.body.innerText.includes('waiting for the volume frame'))){report.steps.push({name,latencyMs:Date.now()-start,stats});return stats;}}throw Error('Scientific mesh pixels did not converge: '+name);}
async function select(label){for(const row of await page.$$('button.annotation-row'))if(await row.evaluate(e=>e.textContent)===label){await row.click();await page.waitForFunction(label=>document.querySelector('[aria-label="Surface name"]')?.value===label,{},label);return;}throw Error('mesh row missing '+label);}
async function check(label,value){const e=await page.$('[aria-label="'+label+'"]');if(!e||await e.evaluate(e=>e.disabled))throw Error('missing/disabled '+label);if(await e.evaluate(e=>e.checked)!==value)await e.click();}
async function range(value){await page.$eval('[aria-label="Surface opacity"]',(e,value)=>{e.value=String(value);e.dispatchEvent(new Event('input',{bubbles:true}));e.dispatchEvent(new Event('change',{bubbles:true}));},value);}
async function color(value){await page.$eval('[aria-label="Surface color"]',(e,value)=>{e.value=value;e.dispatchEvent(new Event('change',{bubbles:true}));},value);}
try{page=await browser.newPage();await page.setViewport({width:1600,height:1100,deviceScaleFactor:report.dpr});let objectRoute;
page.on('response',r=>{if(r.url().endsWith('/physical-objects'))objectRoute=new URL(r.url()).pathname;if(r.status()>=400&&!r.url().endsWith('favicon.ico'))report.errors.push({status:r.status(),url:r.url()});});page.on('pageerror',e=>report.errors.push(String(e)));
const cdp=await page.target().createCDPSession();await cdp.send('Network.enable');cdp.on('Network.webSocketFrameSent',e=>{const b=Buffer.from(e.response.payloadData,'base64');if(b.subarray(0,4).toString()==='ROZT')report.wire.push({at:Date.now(),kind:b[6],bytes:b.length});});
const started=Date.now();await page.goto(url,{waitUntil:'domcontentloaded',timeout:60000});await page.waitForSelector('[aria-label="Surface opacity"]',{timeout:90000});canvas=await page.$('canvas.pane-canvas:not([hidden]),canvas.volume-canvas:not([hidden])');
for(let i=0;i<100&&!objectRoute;i++)await sleep(100);if(!objectRoute)throw Error('physical object route not loaded');base=objectRoute;original=await api(base);fs.writeFileSync(path.join(out,'original_display.json'),JSON.stringify(original,null,2));if(original.annotations.length!==2)throw Error('expected two production tissue meshes');
const [a,b]=original.annotations;await patch(b.id,{visible:false});await patch(a.id,{visible:true,opacity:1,colorOverrideSrgb:[0,255,0],wireframe:false});
// Reload once to establish fixture; every subsequent style change must respond without reload.
await page.goto(url,{waitUntil:'domcontentloaded'});await page.waitForSelector('[aria-label="Surface opacity"]',{timeout:90000});canvas=await page.$('canvas.pane-canvas:not([hidden]),canvas.volume-canvas:not([hidden])');await select(a.label);
const opaque=await wait('opaque_green_mesh',s=>s.green>12000&&s.cyan>100&&s.gold>100);report.firstScientificMs=Date.now()-started;
await check('Show surface',false);await wait('hidden_mesh_graphs_retained',s=>s.green<opaque.green*.02&&s.cyan>100&&s.gold>100);
await check('Show surface',true);await wait('shown_again',s=>s.green>opaque.green*.8);
await range(0);await wait('zero_opacity',s=>s.green<opaque.green*.02);
await range(25);const translucent=await wait('quarter_opacity',s=>s.greenEnergy>0&&s.greenEnergy<opaque.greenEnergy*.65);
await range(100);await wait('full_opacity',s=>s.greenEnergy>opaque.greenEnergy*.8);
await page.click('details.surface-appearance > summary');await color('#ff0000');await wait('red_override',s=>s.green<opaque.green*.02&&s.red>12000);
await color('#00ff00');await wait('green_override_restored',s=>s.green>opaque.green*.8);
await check('Surface wireframe',true);const wire=await wait('wireframe',s=>s.green>100&&s.green<opaque.green-50&&s.hash!==opaque.hash);
await check('Surface wireframe',false);await wait('solid_again',s=>s.green>opaque.green*.8);
// Colour override can be disabled independently; its picker must then be disabled.
await check('Override surface color',false);await wait('native_color',s=>s.green<opaque.green*.02);
if(!await page.$eval('[aria-label="Surface color"]',e=>e.disabled))throw Error('native color picker should be disabled');
await check('Override surface color',true);await color('#00ff00');await wait('green_again',s=>s.green>opaque.green*.8);
const scenes=()=>report.wire.filter(m=>m.kind===2).length;const before=scenes();let previous=await pixels('before_rotation');const box=await canvas.boundingBox();
for(let i=0;i<3;i++){await page.mouse.move(box.x+box.width*.5,box.y+box.height*.5);await page.mouse.down();await page.mouse.move(box.x+box.width*.5+35,box.y+box.height*.5+10,{steps:4});await page.mouse.up();previous=await wait('rotation_'+i,s=>s.hash!==previous.hash&&s.green>1000&&s.cyan>100);}
report.cameraSceneInstalls=scenes()-before;if(report.cameraSceneInstalls!==0)throw Error('camera-only rotations reinstalled scene');
await page.keyboard.down('Shift');await page.mouse.move(box.x+box.width*.5,box.y+box.height*.5);await page.mouse.down();await page.mouse.move(box.x+box.width*.5+15,box.y+box.height*.5+10,{steps:3});await page.mouse.up();await page.keyboard.up('Shift');await page.mouse.wheel({deltaY:-60});await wait('pan_zoom',s=>s.green>1000&&s.cyan>100);
const second=await browser.newPage();await second.goto('about:blank');await second.bringToFront();await sleep(300);await page.bringToFront();await wait('tab_return',s=>s.green>1000&&s.cyan>100);await second.close();
await page.screenshot({path:path.join(out,'controls_full_ui.png')});report.complete=true;
}finally{if(page&&original&&base){for(const a of original.annotations){const mesh=a.geometry.MeshAsset||a.geometry.TriangleMesh;await patch(a.id,{visible:a.visible,opacity:a.opacity??1,colorSrgb:a.color_srgb,resetColor:!a.color_override_srgb,...(a.color_override_srgb?{colorOverrideSrgb:a.color_override_srgb}:{}),wireframe:mesh.wireframe,...(a.geometry.MeshAsset?{smoothShading:mesh.smoothShading,twoSided:mesh.twoSided}:{})});}const restored=await api(base);report.exactDisplayRestoration=JSON.stringify(restored)===JSON.stringify(original);if(!report.exactDisplayRestoration)report.errors.push('display restore mismatch');}fs.writeFileSync(path.join(out,'browser.json'),JSON.stringify(report,null,2));await browser.close();}if(!report.complete||report.errors.length)throw Error(JSON.stringify(report));console.log(JSON.stringify({complete:true,steps:report.steps,errors:report.errors,exactDisplayRestoration:report.exactDisplayRestoration}));
})().catch(e=>{console.error(e);process.exitCode=1;});
