"""Exercise session MCP tools with isolated fake CLIs; never use a real login."""
import json, os, pathlib, subprocess, tempfile, time, select
from pathlib import Path
helper=Path(os.environ.get('AX_TEST_HELPER', 'src-tauri/target/debug/lean-ide-bridge')).resolve()
with tempfile.TemporaryDirectory(prefix='ax06-mcp-') as temp:
 root=Path(temp)
 for name in ['workspace','bin','one','two','unknown','session']:(root/name).mkdir()
 (root/'workspace/original.txt').write_text('unchanged')
 program='''#!/usr/bin/python3
import sys,json,os
from pathlib import Path
provider=Path(sys.argv[0]).name
profile=os.environ.get('CODEX_HOME') if provider=='codex' else os.environ.get('CLAUDE_CONFIG_DIR')
root=Path(__file__).resolve().parent.parent
if 'status' in sys.argv:
 if profile.endswith('/unknown'): print('Not logged in');sys.exit(1)
 if provider=='codex':print('Logged in using ChatGPT')
 else:print(json.dumps(dict(loggedIn=True,authMethod='claude.ai',apiKeySource='none',apiProvider='firstParty',subscriptionType='pro')))
 sys.exit()
request=sys.stdin.read()
if 'WAIT_FOR_CANCEL' in request:
 import time
 (root/'peer-pid').write_text(str(os.getpid()))
 time.sleep(120)
with open(root/'calls.jsonl','a') as f:f.write(json.dumps(dict(provider=provider,profile=profile,args=sys.argv[1:],request=request))+'\\n')
if provider=='codex':
 print(json.dumps(dict(type='item.completed',item=dict(type='agent_message',text='codex reviewer response'))))
 print(json.dumps(dict(type='turn.completed',usage={})))
else:print(json.dumps(dict(type='result',subtype='success',is_error=False,result='claude reviewer response',usage={},total_cost_usd=0)))
'''
 for provider in ['claude','codex']:
  p=root/'bin'/provider;p.write_text(program);p.chmod(0o700)
 peers=[dict(id=name,name=name,provider=provider,model='gpt-6-astra' if provider=='codex' else 'opus',runtime='native',authMode='cli-isolated',configDir=str(root/name)) for name,provider in [('one','codex'),('two','claude'),('unknown','codex')]]
 config=root/'session/session.json';config.write_text(json.dumps(dict(workspace=str(root/'workspace'),session=123,peers=peers)))
 env=dict(os.environ,PATH=str(root/'bin')+':/usr/bin:/bin')
 for key in ['ANTHROPIC_API_KEY','ANTHROPIC_AUTH_TOKEN','CLAUDE_CODE_OAUTH_TOKEN','CODEX_API_KEY','CODEX_ACCESS_TOKEN','OPENAI_API_KEY']:env.pop(key,None)
 proc=subprocess.Popen([str(helper),'--ax-agent-tools',str(config)],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True,env=env)
 seq=0
 def rpc(method,params={}):
  global seq
  seq+=1;proc.stdin.write(json.dumps(dict(jsonrpc='2.0',id=seq,method=method,params=params))+'\n');proc.stdin.flush()
  reply=json.loads(proc.stdout.readline());assert reply['id']==seq,reply
  return reply['result']
 def tool(name,args={}):return rpc('tools/call',dict(name=name,arguments=args))
 assert rpc('initialize')['serverInfo']['name']=='ax-terminal'
 assert len(rpc('tools/list')['tools'])==3
 assert len(json.loads(tool('list_peers')['content'][0]['text']))==3
 assert not tool('save_handoff',dict(summary='Goal: finish A. Tests: two passed. Next: B.')).get('isError')
 assert json.loads((root/'session/recovery.json').read_text())['summary'].endswith('Next: B.')
 assert tool('ask_peer_review',dict(accountId='unknown',request='Read the original file.'))['isError']
 assert not (root/'calls.jsonl').exists(),'unverified billing started a model turn'
 for name in ['one','two']:
  reply=tool('ask_peer_review',dict(accountId=name,request='Read-only review; return findings.'))
  assert not reply.get('isError'),reply
 calls=[json.loads(line) for line in (root/'calls.jsonl').read_text().splitlines()]
 assert len(calls)==2
 assert calls[0]['profile'].endswith('/one') and calls[1]['profile'].endswith('/two')
 assert calls[0]['args'][calls[0]['args'].index('--sandbox')+1]=='read-only'
 assert calls[1]['args'][calls[1]['args'].index('--tools')+1]=='Read,Glob,Grep'
 assert all('Do not call another agent' in call['request'] for call in calls)
 assert (root/'workspace/original.txt').read_text()=='unchanged'
 # A long peer must not block ping or checkpoint saving. Cancel ends its process.
 seq+=1;slow=seq
 proc.stdin.write(json.dumps(dict(jsonrpc='2.0',id=slow,method='tools/call',params=dict(name='ask_peer_review',arguments=dict(accountId='one',request='WAIT_FOR_CANCEL'))))+'\n');proc.stdin.flush()
 deadline=time.monotonic()+10
 while not (root/'peer-pid').exists() and time.monotonic()<deadline:time.sleep(.05)
 assert (root/'peer-pid').exists()
 assert rpc('ping')=={}
 assert not tool('save_handoff',dict(summary='x'*32000)).get('isError')
 assert tool('save_handoff',dict(summary='x'*32001))['isError']
 assert len(json.loads((root/'session/recovery.json').read_text())['summary'])==32000
 proc.stdin.write(json.dumps(dict(jsonrpc='2.0',method='notifications/cancelled',params=dict(requestId=slow)))+'\n');proc.stdin.flush()
 assert select.select([proc.stdout],[],[],10)[0], 'cancel did not finish'
 cancelled=json.loads(proc.stdout.readline());assert cancelled['id']==slow and cancelled['result']['isError'],cancelled
 pid=int((root/'peer-pid').read_text());assert not Path(f'/proc/{pid}').exists(),'peer survived cancellation'
 # EOF while another peer is active cancels it as well.
 (root/'peer-pid').unlink();seq+=1
 proc.stdin.write(json.dumps(dict(jsonrpc='2.0',id=seq,method='tools/call',params=dict(name='ask_peer_review',arguments=dict(accountId='two',request='WAIT_FOR_CANCEL'))))+'\n');proc.stdin.flush()
 deadline=time.monotonic()+10
 while not (root/'peer-pid').exists() and time.monotonic()<deadline:time.sleep(.05)
 assert (root/'peer-pid').exists()
 pid=int((root/'peer-pid').read_text())
 proc.stdin.close();assert proc.wait(15)==0,proc.stderr.read()
 assert not Path(f'/proc/{pid}').exists(),'peer survived MCP EOF'
 # Restart reads the maximum saved handoff unchanged.
 assert len(json.loads((root/'session/recovery.json').read_text())['summary'])==32000
 print('PASS: MCP handshake, durable authored handoff, different provider/account review, read-only flags, unknown billing refusal, 32,000-byte preservation, responsive ping/save during reviews, cancellation and active-peer EOF cleanup.')
