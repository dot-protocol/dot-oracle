#!/usr/bin/env python3
"""Disposable e2e seats only: actual ox stdio MCP -> signed HTTP -> SQLite."""
import json, re, subprocess, sys
binary, home_a, home_b = sys.argv[1:]

def tool(home, name, args):
    # Each call is a fresh MCP process: no hidden conversation or in-memory plan.
    request = json.dumps({'jsonrpc':'2.0','id':1,'method':'tools/call','params':{'name':name,'arguments':args}})
    p = subprocess.run([binary,'--home',home,'mcp'],input=request+'\n',text=True,capture_output=True,timeout=45,check=True)
    rows=[json.loads(line) for line in p.stdout.splitlines()]
    return next(r['result'] for r in rows if r.get('id')==1)

def task(home, args, error=None):
    result=tool(home,'oracle_task',args)
    text='\n'.join(c.get('text','') for c in result.get('content',[]))
    if error:
        assert result.get('isError') and error in text,(error,result)
        return
    assert not result.get('isError') and 'signed:ok' in text,result
    return re.search(r'OBS-[A-Za-z0-9-]+',text).group()

base={'native':True,'room':'room','subject':'native.bridge','state':'working','goal':'Meet Maud and build a crossing','note':'Carry four clay to the quay','next':'2099-01-01','data':{'plan':'Meet Maud at quay','last_outcome':'route accepted; arrival unproven'}}
id_a=task(home_a,base)
task(home_a,{**base,'subject':'native.second'},'already has a working')
task(home_a,{**base,'head':'OBS-stale'},'head changed')
brief=tool(home_a,'oracle_brief',{})['structuredContent']
row=next(r for r in brief['work']['working']['rows'] if r['subject']=='native.bridge')
assert row['id']==id_a and row['goal']==base['goal'],row
source=tool(home_a,'oracle_get',{'id':id_a})
assert 'Meet Maud at quay' in json.dumps(source),source
id_b=task(home_a,{**base,'head':id_a,'state':'handed','handoff_to':'native-b'})
brief=tool(home_a,'oracle_brief',{})['structuredContent']
assert any(r['id']==id_b for r in brief['work']['active']['rows']),brief
id_c=task(home_b,{**base,'head':id_b,'handoff_response':'accept','owner':'native-b'})
task(home_a,{**base,'head':id_c,'state':'done','evidence':['test:crossed']},'current owner')
task(home_b,{**base,'head':id_c,'state':'done'},'evidence')
id_d=task(home_b,{**base,'head':id_c,'state':'done','evidence':['test:crossed']})
brief=tool(home_b,'oracle_brief',{})['structuredContent']
assert brief['work']['working']['total']==0 and any(r['id']==id_d for r in brief['work']['ended']['rows']),brief
print(json.dumps({'native_mcp':'passed','transport':'fresh ox stdio per call, actual signed HTTP','receipts':[id_a,id_b,id_c,id_d],'checks':['one working','stale CAS','goal and plan recovery','pending handoff','recipient acceptance','former owner refusal','done evidence','terminal recovery']}))
