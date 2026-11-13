#!/usr/bin/env python3
"""Create explicit current-revision review snapshots; never weaken restore guards.

The plan supplies dataset locators and prior 2D/3D views. Old and current metadata
fingerprints and physical frames must agree before refreshing an owner epoch.
Each resulting view shows exactly one label layer. Source datasets are untouched.
"""
from __future__ import annotations
import argparse,copy,hashlib,json,pathlib,urllib.request,urllib.parse


def request(origin,path,body=None):
    data=None if body is None else json.dumps(body).encode()
    req=urllib.request.Request(origin+path,data=data,headers={'Content-Type':'application/json'})
    return json.load(urllib.request.urlopen(req))


def fingerprint(revision):
    return revision.split(';',1)[-1]


def main():
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('plan');p.add_argument('--origin',default='http://127.0.0.1:9876');p.add_argument('--output',required=True);a=p.parse_args()
    plan=json.loads(pathlib.Path(a.plan).read_text());output=pathlib.Path(a.output);result=json.loads(output.read_text()) if output.exists() else {'schema':'surface-review-views-v1','views':[],'sourceDataWritten':False}
    for case in plan['cases']:
        dataset=case['dataset'];base='/v1/datasets/'+dataset
        image=request(a.origin,base+'/image');features=request(a.origin,base+'/features');names=[x['name']for x in features['labels']]
        primary=image['layers'][0];assert primary['layerId']==0
        templates={mode:request(a.origin,'/v1/shared-views/'+token)['snapshot']for mode,token in case['templates'].items()}
        for mode,template in templates.items():
            assert len(template['imageInstances'])==1
            old=template['imageInstances'][0]
            assert old['datasetId']==image['datasetId']
            assert fingerprint(old['sourceRevision'])==fingerprint(image['sourceRevision']), 'source metadata changed; explicit frame review needed'
            assert old['translationXyz']==primary['transform']['translation'], 'source calibration changed'
        for review in case['reviews']:
            target=review['label'];mode=review['mode'];assert target in names
            prior=next((v for v in result['views']if v['name']==review['name']),None)
            if prior and prior['admittedRevision']==image['sourceRevision']:
                print(review['name'],prior['token'],'already current',flush=True);continue
            snapshot=copy.deepcopy(templates[mode]);owner=snapshot['imageInstances'][0];old_revision=owner['sourceRevision'];owner['sourceRevision']=image['sourceRevision']
            scene=snapshot['scene'];style=copy.deepcopy(next(t['scene']['labelStyles'][0]for t in templates.values()if t['scene']['labelStyles']));scene['layers']=[x for x in scene['layers']if x['kind']!='label'];scene['labelStyles']=[]
            for name in names:
                active=name==target;scene['layers'].append({'stableKey':'label:'+name,'kind':'label','visible':active,'opacity':.55})
                entry=copy.deepcopy(style);entry.update({'stableKey':'label:'+name,'selectedIds':[],'selected3dMode':'none','all3dMode':'filled'if active and mode=='3d'else'none','shadeSelected3d':False,'shadeAll3d':False,'isolate':False,'toggledOnly':False});scene['labelStyles'].append(entry)
            scene['overlays']['title']=review['title']
            if 'sliceZ'in review:
                focus=[(image['voxelShapeXyz'][0]-1)/2,(image['voxelShapeXyz'][1]-1)/2,review['sliceZ']];scene['camera']['focusXyz']=focus;scene['slicesXyz']=focus;snapshot['workspace']['zoom2d']=[1.,1.,1.]
            # Validate the exact current owner through the real restore boundary before sharing.
            restored=request(a.origin,base+'/layers/restore',snapshot);assert restored and restored[0]['sourceRevision']==image['sourceRevision']
            link=request(a.origin,base+'/shared-views',{'snapshot':snapshot});stored=request(a.origin,'/v1/shared-views/'+link['token']);assert stored['snapshot']==snapshot
            result['views'].append({'sample':case['sample'],'name':review['name'],'label':target,'mode':mode,'title':review['title'],'dataset':dataset,'token':link['token'],'url':a.origin+'/?dataset='+urllib.parse.quote(dataset,safe='')+'&sharedView='+link['token'],'publicUrl':plan.get('publicOrigin',a.origin)+'/?dataset='+urllib.parse.quote(dataset,safe='')+'&sharedView='+link['token'],'oldRevision':old_revision,'admittedRevision':image['sourceRevision'],'metadataFingerprint':fingerprint(image['sourceRevision']),'snapshotSha256':hashlib.sha256(json.dumps(snapshot,sort_keys=True).encode()).hexdigest()})
            pathlib.Path(a.output).write_text(json.dumps(result,indent=2)+'\n');print(review['name'],link['token'],flush=True)
    print(a.output)
if __name__=='__main__':main()
