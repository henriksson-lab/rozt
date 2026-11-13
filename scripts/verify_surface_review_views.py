#!/usr/bin/env python3
"""Read-only browser pixel acceptance for current single-layer surface review views."""
from __future__ import annotations
import argparse,base64,io,json,pathlib,struct,time
import numpy as np
from PIL import Image
import browser_fetch_regression as browser
from retained_2d_acceptance import evaluate


def wait(client,expression,timeout=90):
    until=time.monotonic()+timeout
    while time.monotonic()<until:
        result=evaluate(client,expression)
        if result:return result
        time.sleep(.2)
    raise AssertionError('Timed out: '+expression+'\n'+evaluate(client,'document.body.innerText')[-3500:])


def observe_frames(client):
    client.volume_requests=[];client.volume_finals=set();original=client.handle_event
    def handle(event):
        original(event)
        if event.get('method')not in ['Network.webSocketFrameSent','Network.webSocketFrameReceived']:return
        frame=event.get('params',{}).get('response',{})
        if frame.get('opcode')!=2:return
        data=base64.b64decode(frame.get('payloadData',''))
        if len(data)<24 or data[:4]!=b'ROZT':return
        identity=struct.unpack_from('<Q',data,16)[0]
        if event['method'].endswith('Sent')and len(data)>=88 and data[6]==3:client.volume_requests.append(identity)
        if event['method'].endswith('Received')and len(data)>=212 and data[6]==1 and data[49]==3:client.volume_finals.add(identity)
    client.handle_event=handle


def settle(client,mode,previous=None):
    if mode=='3d':
        until=time.monotonic()+90
        while time.monotonic()<until:
            evaluate(client,'0')
            if client.volume_requests and (previous is None or len(client.volume_requests)>previous)and client.volume_requests[-1]in client.volume_finals:
                time.sleep(.4);return
            time.sleep(.2)
        raise AssertionError('No finalized current volume frame')
    time.sleep(1.2)


def capture(client,mode):
    if mode=='3d':expression="[...document.querySelectorAll('.pane.volume canvas.pane-canvas')].find(e=>!e.hidden&&e.getBoundingClientRect().width>20).toDataURL()"
    else:expression="""(()=>{const source=document.querySelector('.plane-workspace-canvas'),cr=source.getBoundingClientRect(),r=[...document.querySelectorAll('.raw-plane-anchor')].map(e=>e.getBoundingClientRect()).find(r=>r.width>20&&r.height>20);if(!r)return null;const c=document.createElement('canvas');c.width=Math.min(1024,Math.round(r.width));c.height=Math.round(c.width*r.height/r.width);c.getContext('2d').drawImage(source,(r.x-cr.x)*source.width/cr.width,(r.y-cr.y)*source.height/cr.height,r.width*source.width/cr.width,r.height*source.height/cr.height,0,0,c.width,c.height);return c.toDataURL();})()"""
    data=evaluate(client,expression);assert data
    return Image.open(io.BytesIO(base64.b64decode(data.split(',')[1]))).convert('RGB')


def toggle(client,label,mode,enabled):
    expression="""(({name,mode,enabled})=>{const label=[...document.querySelectorAll('label.card-title')].find(e=>e.title===name);if(!label)throw Error('missing label '+name);const card=label.closest('.feature-card');if(mode==='3d'){const s=card.querySelector('label[title="Render every nonzero identity from this label layer in 3D"] select');s.value=enabled?'filled':'none';s.dispatchEvent(new Event('change',{bubbles:true}));}else{const c=label.querySelector('input[type="checkbox"]');if(c.checked!==enabled)c.click();}})("""+json.dumps({'name':label,'mode':mode,'enabled':enabled})+")"
    evaluate(client,expression)


def stats(image):
    a=np.asarray(image).astype(np.int16);maximum=a.max(axis=2);span=a.max(axis=2)-a.min(axis=2)
    return {'size':image.size,'nonblack':int((maximum>8).sum()),'colored':int(((maximum>45)&(span>25)).sum()),'stddev':a.std(axis=(0,1)).tolist()}


def diff(a,b):
    assert a.size==b.size
    aa=np.asarray(a).astype(np.int16);bb=np.asarray(b).astype(np.int16);changed=(np.abs(aa-bb).max(axis=2)>15);span=bb.max(axis=2)-bb.min(axis=2)
    return {'changedScientificPixels':int(changed.sum()),'coloredChangedPixels':int((changed&(span>25)&(bb.max(axis=2)>45)).sum())}


def run(row,args,out):
    result={'name':row['name'],'url':row['publicUrl'],'label':row['label'],'mode':row['mode'],'qualified':False,'annotationWrites':False}
    with browser.chromium_case(args.chrome)as c:
        observe_frames(c);c.command('Runtime.enable');c.command('Network.enable');c.command('Emulation.setDeviceMetricsOverride',{'width':1500,'height':1050,'deviceScaleFactor':1,'mobile':False});c.command('Page.navigate',{'url':row['url']})
        try:
            label=row['label'];mode=row['mode'];wait(c,"[...document.querySelectorAll('label.card-title')].some(e=>e.title==="+json.dumps(label)+")")
            if mode=='2d':wait(c,"Boolean(document.querySelector('.raw-plane-anchor'))")
            settle(c,mode);initial=capture(c,mode);initial.save(out/'initial.png');before=len(c.volume_requests)
            toggle(c,label,mode,False);settle(c,mode,before);base=capture(c,mode);base.save(out/'af-only.png');assert stats(base)['nonblack']>200 and max(stats(base)['stddev'])>5,'scientific AF blank/flat'
            before=len(c.volume_requests);toggle(c,label,mode,True);settle(c,mode,before);on=capture(c,mode);on.save(out/'label-on.png');delta=diff(base,on);assert delta['changedScientificPixels']>50 and delta['coloredChangedPixels']>20,delta
            before=len(c.volume_requests);toggle(c,label,mode,False);settle(c,mode,before);off=capture(c,mode);restored=diff(base,off);assert restored['changedScientificPixels']<max(200,delta['changedScientificPixels']*.01),restored
            before=len(c.volume_requests);toggle(c,label,mode,True);settle(c,mode,before);final=capture(c,mode);final.save(out/'restored.png')
            if mode=='2d':assert not c.volume_requests,'unexpected startup/motion volume requests in 2D view'
            assert not c.console_errors,c.console_errors
            writes=[r for r in c.api_requests if '/surface-paint'in r['url']or(r['method']=='POST'and r['url'].endswith('/labels'))];assert not writes
            result.update({'qualified':True,'af':stats(base),'labelOn':stats(on),'toggleDifference':delta,'offRestoration':restored,'volumeRequests':len(c.volume_requests),'finalVolumeFrames':len(c.volume_finals),'consoleErrors':c.console_errors,'httpErrors':[r for r in c.api_responses if r['status']>=400]});assert not result['httpErrors'],result['httpErrors']
        except Exception as error:
            result.update({'error':repr(error),'body':evaluate(c,'document.body.innerText'),'consoleErrors':c.console_errors,'httpErrors':[r for r in c.api_responses if r['status']>=400]});raise
        finally:(out/'report.json').write_text(json.dumps(result,indent=2)+'\n')
    return result


def main():
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('views');p.add_argument('--output',required=True);p.add_argument('--chrome',default='/usr/bin/google-chrome');p.add_argument('--name',action='append');a=p.parse_args();output=pathlib.Path(a.output);output.mkdir(parents=True,exist_ok=True);rows=json.loads(pathlib.Path(a.views).read_text())['views'];results=[]
    for row in rows:
        if a.name and row['name']not in a.name:continue
        out=output/row['name'];out.mkdir();results.append(run(row,a,out));(output/'summary.json').write_text(json.dumps(results,indent=2)+'\n');print(row['name'],'PASS',flush=True)
if __name__=='__main__':main()
