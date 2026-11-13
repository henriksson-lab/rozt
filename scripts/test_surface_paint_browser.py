#!/usr/bin/env python3
"""Real-Chrome acceptance for metadata-only layer creation and isosurface painting.

Run against a disposable server state directory: this intentionally creates a label
layer and exercises persistent paint/undo/redo. Source image arrays are never edited.
Uses the repository CDP harness, not a browser driver. Screenshots sample only the
visible scientific canvas, excluding ribbon/cursor/axis overlays.
"""
from __future__ import annotations
import argparse, base64, io, json, pathlib, time
import browser_fetch_regression as browser
from retained_2d_acceptance import evaluate
from PIL import Image, ImageStat, ImageFilter


def wait(client, expression, timeout=45):
    deadline=time.monotonic()+timeout
    while time.monotonic()<deadline:
        value=evaluate(client, expression)
        if value:
            return value
        time.sleep(.15)
    pathlib.Path('/tmp/rozt-surface-paint-last-failure.json').write_text(json.dumps({'requests':evaluate(client,'window.surfacePaintRequests||[]'),'errors':client.console_errors},indent=2))
    raise AssertionError(f"Timed out waiting: {expression}\n{evaluate(client,'document.body.innerText')[-4500:]}")


def click(client, text, selector="button"):
    expression=f"[...document.querySelectorAll({json.dumps(selector)})].find(e=>e.textContent.trim()==={json.dumps(text)}&&!e.disabled)"
    wait(client, f"Boolean({expression})")
    evaluate(client, f"({expression}).click()")


def canvas_image(client):
    data=evaluate(client,"[...document.querySelectorAll('.pane.volume canvas.pane-canvas')].find(e=>!e.hidden&&e.getBoundingClientRect().width>0)?.toDataURL()")
    assert data and data.startswith('data:image/png;'), 'No visible scientific canvas'
    return Image.open(io.BytesIO(base64.b64decode(data.split(',')[1]))).convert('RGB')


def drag(client, rect, dx=10, modifiers=0, point=None):
    x=rect['x']+rect['width']/2; y=rect['y']+rect['height']/2
    if point is not None: x,y=point
    for kind, offset in [('mousePressed',0),('mouseMoved',dx/2),('mouseMoved',dx),('mouseReleased',dx)]:
        client.command('Input.dispatchMouseEvent',{'type':kind,'x':x+offset,'y':y,'button':'left','buttons':0 if kind=='mouseReleased' else 1,'clickCount':1,'modifiers':modifiers})


def run(args, dpr):
    name=f"browser_surface_{time.time_ns()}"
    with browser.chromium_case(args.chrome,extra_args=(f'--force-device-scale-factor={dpr}',)) as c:
        c.command('Runtime.enable');c.command('Network.enable')
        c.command('Emulation.setDeviceMetricsOverride',{'width':1280,'height':900,'deviceScaleFactor':dpr,'mobile':False})
        start=time.monotonic()
        c.command('Page.navigate',{'url':f'{args.origin}/?dataset={args.dataset}'})
        wait(c,"Boolean(document.querySelector('.channel-volume-toggle select'))")
        evaluate(c,"(()=>{const s=document.querySelector('.channel-volume-toggle select');s.value='isosurface';s.dispatchEvent(new Event('change',{bubbles:true}));})()")
        if args.isovalue is not None:
            wait(c,"Boolean(document.querySelector('.channel-isovalue-row input'))")
            evaluate(c,f"(()=>{{const s=document.querySelector('.channel-isovalue-row input');s.value={args.isovalue};s.dispatchEvent(new Event('input',{{bubbles:true}}));}})()")
        wait(c,"Boolean(document.querySelector('canvas[data-volume-presented=\"true\"]'))")
        for _ in range(args.zoom_steps):
            r=evaluate(c,"document.querySelector('.pane.volume').getBoundingClientRect().toJSON()")
            c.command('Input.dispatchMouseEvent',{'type':'mouseWheel','x':r['x']+r['width']/2,'y':r['y']+r['height']/2,'deltaX':0,'deltaY':-100})
            time.sleep(.1)
        time.sleep(1)
        before=canvas_image(c)
        stats=ImageStat.Stat(before)
        assert max(stats.stddev)>8, f'Blank/flat scientific image: {stats.stddev}'
        assert sum(1 for p in before.getdata() if max(p)-min(p)<25 and max(p)>40)>30, 'No scientific grayscale tissue content'
        pathlib.Path(args.output).mkdir(parents=True,exist_ok=True)
        before.save(pathlib.Path(args.output)/f'{args.dataset}-dpr{dpr}-before.png')
        first_ms=(time.monotonic()-start)*1000
        print('scientific frame',args.dataset,dpr,flush=True)
        evaluate(c,"(()=>{window.surfacePaintRequests=[];const f=window.fetch.bind(window);window.fetch=async(u,o)=>{const r=new Request(u instanceof Request?u.clone():u,o);if(!r.url.includes('/surface-paint'))return f(u,o);const entry={url:r.url,body:JSON.parse(await r.clone().text()),startedAtUnixMs:Date.now()};window.surfacePaintRequests.push(entry);const response=await f(u,o);entry.endedAtUnixMs=Date.now();entry.status=response.status;entry.result=await response.clone().json();return response;};})()")
        click(c,'Labels','.ribbon-tab')
        evaluate(c,"[...document.querySelectorAll('button')].find(e=>e.title==='Create an empty annotation label layer without copying the image').click()")
        evaluate(c,f"(()=>{{const e=document.querySelector('[aria-label=\"New annotation layer name\"]');e.value={json.dumps(name)};e.dispatchEvent(new Event('input',{{bubbles:true}}));}})()")
        click(c,'Create')
        print('create submitted',name,flush=True)
        wait(c,"Boolean(document.querySelector('.surface-paint-interaction'))")
        wait(c,"document.querySelector('.proof-message')?.textContent.includes('Created')")
        time.sleep(1)
        print('layer ready',flush=True)
        rect=evaluate(c,"document.querySelector('.surface-paint-interaction').getBoundingClientRect().toJSON()")
        mask=before.convert('L').point(lambda v:255 if v>70 else 0).filter(ImageFilter.MinFilter(9))
        candidates=[(x,y) for y in range(mask.height) for x in range(mask.width) if mask.getpixel((x,y))]
        assert candidates, 'No interior scientific surface pixel for brush'
        px,py=min(candidates,key=lambda p:(p[0]-mask.width/2)**2+(p[1]-mask.height/2)**2)
        paint_point=[rect['x']+px/before.width*rect['width'],rect['y']+py/before.height*rect['height']]
        drag(c,rect,point=paint_point)
        wait(c,"window.surfacePaintRequests?.at(-1)?.status===200")
        print('stroke submitted',flush=True)
        message=wait(c,"(()=>{const t=document.querySelector('.proof-message')?.textContent;return t?.includes('Painted')?t:null;})()")
        time.sleep(1)
        painted=canvas_image(c)
        assert painted.tobytes()!=before.tobytes(), 'Paint did not change the scientific viewport'
        wait(c,"!document.querySelector('[aria-label=\"Undo map edit\"]').disabled")
        evaluate(c,"document.querySelector('[aria-label=\"Undo map edit\"]').click()")
        wait(c,"!document.querySelector('[aria-label=\"Redo map edit\"]').disabled")
        evaluate(c,"document.querySelector('[aria-label=\"Redo map edit\"]').click()")
        wait(c,"!document.querySelector('[aria-label=\"Undo map edit\"]').disabled")
        time.sleep(1)
        # A second stroke extends the same selected object; erase corrects it.
        first_id=evaluate(c,'window.surfacePaintRequests.at(-1).result.targetId')
        previous=evaluate(c,'window.surfacePaintRequests.length')
        drag(c,rect,dx=-10,point=paint_point)
        wait(c,f'window.surfacePaintRequests.length>{previous}&&window.surfacePaintRequests.at(-1).status===200')
        assert evaluate(c,'window.surfacePaintRequests.at(-1).result.targetId')==first_id
        evaluate(c,"(()=>{const s=document.querySelector('[aria-label=\"Surface brush target\"]');s.value='erase';s.dispatchEvent(new Event('change',{bubbles:true}));})()")
        previous=evaluate(c,'window.surfacePaintRequests.length')
        time.sleep(1)
        drag(c,rect,point=paint_point)
        wait(c,f'window.surfacePaintRequests.length>{previous}&&window.surfacePaintRequests.at(-1).status===200')
        assert evaluate(c,'window.surfacePaintRequests.at(-1).result.targetId')==0
        evaluate(c,"document.querySelector('[aria-label=\"Undo map edit\"]').click()")
        wait(c,"!document.querySelector('[aria-label=\"Redo map edit\"]').disabled")
        time.sleep(1)
        motion=[]
        fingerprint="[...document.querySelectorAll('.pane.volume canvas.pane-canvas')].find(e=>!e.hidden&&e.getBoundingClientRect().width>0).toDataURL()"
        for modifiers in (1,8,1):
            prior=evaluate(c,fingerprint)
            begin=time.monotonic()
            drag(c,rect,dx=15,modifiers=modifiers)
            wait(c,f"({fingerprint})!=={json.dumps(prior)}",timeout=15)
            motion.append({'gesture':'orbit' if modifiers==1 else 'pan','inputToChangedScientificPixelsMs':(time.monotonic()-begin)*1000})
        assert max(ImageStat.Stat(canvas_image(c)).stddev)>8, 'Scientific content vanished during camera motion'
        assert not c.console_errors, c.console_errors
        output=pathlib.Path(args.output);output.mkdir(parents=True,exist_ok=True)
        before.save(output/f'{args.dataset}-dpr{dpr}-before.png');painted.save(output/f'{args.dataset}-dpr{dpr}-painted.png')
        return {'dataset':args.dataset,'dpr':dpr,'layer':name,'firstScientificFrameMs':first_ms,'paintMessage':message,'motion':motion,'scientificStddev':stats.stddev,'surfacePaintRequests':evaluate(c,'window.surfacePaintRequests'),'apiRequests':c.api_requests,'apiResponses':c.api_responses,'errors':c.console_errors}


def main():
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('--origin',default='http://127.0.0.1:9878');p.add_argument('--dataset',default='paint-fixture');p.add_argument('--chrome',default='/usr/bin/google-chrome');p.add_argument('--output',default='/tmp/rozt-surface-paint-acceptance/browser');p.add_argument('--dpr',type=float,action='append');p.add_argument('--zoom-steps',type=int,default=0);p.add_argument('--isovalue',type=float)
    args=p.parse_args();results=[run(args,dpr) for dpr in (args.dpr or [1,2])];pathlib.Path(args.output,'result.json').write_text(json.dumps(results,indent=2));print(json.dumps(results,indent=2))
if __name__=='__main__':main()
