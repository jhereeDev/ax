import {test,expect} from '@playwright/test';import {build} from 'vite';let bundle='';
test.beforeAll(async()=>{const result:any=await build({configFile:false,logLevel:'error',build:{write:false,rollupOptions:{input:'virtual:agents',output:{inlineDynamicImports:true}}},plugins:[{name:'agents-test',resolveId:id=>id==='virtual:agents'?process.cwd()+'/virtual-agents.ts':null,load:id=>id.endsWith('virtual-agents.ts')?`import {createAgentsView} from './src/agents-view';import {EditorView} from '@codemirror/view';window.comparisonDocs=()=>[...document.querySelectorAll('.agents-change-content .cm-editor')].map(e=>EditorView.findFromDOM(e).state.doc.toString());window.panel=createAgentsView(document.body,{workspace:()=>'/workspace',ready:()=>true,onApplied:async()=>window.applied=true,openTerminal:id=>window.login=id,notice:m=>window.notice=String(m)});window.panel.open();`:null}]});bundle=result.output.find((x:any)=>x.type==='chunk').code;});
test.beforeEach(async({page})=>{await page.addInitScript(()=>{const w=window as any;w.calls=[];w.accounts=[{id:'c',name:'Codex personal',provider:'codex',runtime:'native',authMode:'cli-current',model:''},{id:'r',name:'Claude review',provider:'claude',runtime:'native',authMode:'cli-current',model:''}];w.runs=[];w.__TAURI_INTERNALS__={invoke:async(c:string,a:any)=>{w.calls.push({c,a});switch(c){case'agent_accounts_list':return {revision:1,accounts:w.accounts};case'agent_run_check':return [];case'agent_run_get':return (window as any).runs.find((r:any)=>r.id===a.id);case'agent_runs_list':return w.runs;case'agent_accounts_save':w.accounts.push(a.account);return;case'agent_secret_put':return;case'agent_run_start':w.started=a;return;case'agent_run_control':w.control=a;return;default:throw Error(c);}}};});await page.route('http://agents.test/**',route=>route.fulfill({contentType:route.request().url().endsWith('.js')?'text/javascript':'text/html',body:route.request().url().endsWith('.js')?bundle:'<body><script type="module" src="/test.js"></script>'}));await page.goto('http://agents.test/');await expect(page.locator('.agents-account')).toHaveCount(2);});
test('does not start automatically; starts ordered explicit workflow',async({page})=>{expect(await page.evaluate(()=>(window as any).started)).toBeUndefined();await page.locator('#agents-task').fill('Implement a feature');await page.locator('#agents-start').click();const value=await page.evaluate(()=>(window as any).started);expect(value.task).toBe('Implement a feature');expect(value.workflow.steps.map((s:any)=>[s.accountId,s.write])).toEqual([['c',true],['r',false]]);await page.locator('.agents-account').first().getByRole('button',{name:'Sign in'}).click();expect(await page.evaluate(()=>(window as any).login)).toBe('c');});
test('account API key is separated from metadata and cleared',async({page})=>{await page.locator('#agents-add-account').click();const dialog=page.getByRole('dialog');await dialog.getByLabel('Account ID',{exact:true}).fill('api');await dialog.getByLabel('Account name',{exact:true}).fill('API account');await dialog.getByLabel('Provider',{exact:true}).selectOption('openai');await dialog.getByLabel('Model',{exact:true}).fill('example');await dialog.getByLabel('API key (leave blank to keep existing)',{exact:true}).fill('fake-secret');await page.locator('#agents-account-save').click();await expect(dialog).toHaveCount(0);const calls=await page.evaluate(()=>(window as any).calls);expect(JSON.stringify(calls.find((x:any)=>x.c==='agent_accounts_save'))).not.toContain('fake-secret');expect(calls.find((x:any)=>x.c==='agent_secret_put').a).toEqual({id:'api',secret:'fake-secret'});expect(await page.evaluate(()=>localStorage.length)).toBe(0);});
test('review displays changes and approval sends exact review hash',async({page})=>{await page.evaluate(async()=>{const w=window as any;w.runs=[{id:'run1',task:'Change app',state:'awaitingApproval',currentStep:2,workflow:{steps:[]},events:[],outputs:[{stepId:'review',text:'Review complete'}],changes:[{path:'a.ts',kind:'modified',before:'old',after:'new'}],reviewHash:'exact-revision'}];await w.panel.refresh();});await page.getByRole('button',{name:'Details / review'}).click();await expect(page.getByRole('dialog')).toContainText('Review complete');await page.getByText('modified · a.ts').click();await expect(page.locator('.agents-change-content .cm-content').nth(0)).toHaveText('old');await expect(page.locator('.agents-change-content .cm-content').nth(1)).toHaveText('new');expect(await page.evaluate(()=>(window as any).control)).toBeUndefined();await page.locator('#agents-run-approve').click();expect(await page.evaluate(()=>(window as any).control)).toEqual({id:'run1',action:'approve',reviewHash:'exact-revision'});expect(await page.evaluate(()=>(window as any).applied)).toBe(true);});
test('one full read-only comparison is mounted for the selected added deleted or modified file',async({page})=>{
 await page.evaluate(async()=>{const w=window as any;w.runs=[{id:'diff',task:'Review diff',state:'awaitingApproval',events:[],outputs:[{stepId:'implement',text:'Implementation result'},{stepId:'review',text:'Reviewer findings first'}],snapshot:{omissions:['node_modules','binary.dat']},changes:[{path:'modified.txt',kind:'modified',before:'old line',after:'new line'},{path:'added.txt',kind:'added',before:null,after:'added line'},{path:'deleted.txt',kind:'deleted',before:'removed line',after:null}],reviewHash:'review-revision'}];await w.panel.refresh();});
 await page.getByRole('button',{name:'Details / review'}).click();await expect(page.locator('.agents-change-content .cm-editor')).toHaveCount(0);await expect(page.getByRole('dialog').locator('h4').first()).toHaveText('review');await expect(page.getByRole('dialog').locator('li').first()).toHaveText('node_modules');
 for(const [label,before,after]of [['modified · modified.txt','old line','new line'],['added · added.txt','','added line'],['deleted · deleted.txt','removed line','']]){await page.getByRole('button',{name:label,exact:true}).click();await expect(page.locator('.agents-change-content .cm-editor')).toHaveCount(2);await expect(page.locator('.agents-change-content .cm-content').nth(0)).toHaveText(before);await expect(page.locator('.agents-change-content .cm-content').nth(1)).toHaveText(after);await expect(page.locator('.agents-change-content .cm-content').nth(1)).toHaveAttribute('contenteditable','false');}
 await page.locator('#agents-run-close').click();await expect(page.locator('.cm-mergeView')).toHaveCount(0);
});
test('rapid file selection and close do not mount stale comparisons',async({page})=>{await page.evaluate(async()=>{const w=window as any;w.runs=[{id:'race',task:'Race',state:'awaitingApproval',events:[],changes:[{path:'first',kind:'added',after:'first text'},{path:'second',kind:'added',after:'second text'}],reviewHash:'r'}];await w.panel.refresh();});await page.getByRole('button',{name:'Details / review'}).click();await page.evaluate(()=>{const buttons=document.querySelectorAll<HTMLButtonElement>('.agents-change-files button');buttons[0].click();buttons[1].click();});await expect(page.locator('.agents-change-content .cm-content').nth(1)).toHaveText('second text');await page.evaluate(()=>{document.querySelector<HTMLButtonElement>('.agents-change-files button')!.click();document.querySelector<HTMLButtonElement>('#agents-run-close')!.click();});await expect(page.locator('.cm-mergeView')).toHaveCount(0);});
test('binary changes cannot be silently approved',async({page})=>{await page.evaluate(async()=>{const w=window as any;w.runs=[{id:'binary',task:'Binary',state:'awaitingApproval',events:[],changes:[{path:'image.dat',kind:'modified',binary:true}],reviewHash:'b'}];await w.panel.refresh();});await page.getByRole('button',{name:'Details / review'}).click();await expect(page.getByRole('dialog')).toContainText('applying this run is disabled');await expect(page.locator('#agents-run-approve')).toHaveCount(0);await page.getByRole('button',{name:'modified · image.dat (binary)'}).click();await expect(page.locator('.agents-diff-caption')).toContainText('Binary preview unavailable');});
test('runtime and model suggestions use configured account values',async({page})=>{await page.evaluate(async()=>{const w=window as any;w.accounts[0].runtime='wsl:Ubuntu-22.04';w.accounts[0].model='configured-model';await w.panel.refresh();});await page.locator('#agents-add-account').click();const dialog=page.getByRole('dialog');await dialog.getByLabel('Runtime',{exact:true}).fill('wsl:');expect(await dialog.getByLabel('Runtime',{exact:true}).evaluate((input:HTMLInputElement)=>[...input.list!.options].map(o=>o.value))).toContain('wsl:Ubuntu-22.04');await dialog.getByLabel('Model',{exact:true}).fill('configured');expect(await dialog.getByLabel('Model',{exact:true}).evaluate((input:HTMLInputElement)=>[...input.list!.options].map(o=>o.value))).toContain('configured-model');});

test('large supported files retain their complete text; oversized text prevents approval',async({page})=>{await page.evaluate(async()=>{const w=window as any;w.runs=[{id:'long',task:'Long file',state:'awaitingApproval',events:[],changes:[{path:'long.txt',kind:'modified',before:'a'.repeat(120000)+'END-OLD',after:'b'.repeat(130000)+'END-NEW'},{path:'huge.txt',kind:'added',after:'x'.repeat(2*1024*1024+1)}],reviewHash:'long'}];await w.panel.refresh();});await page.getByRole('button',{name:'Details / review'}).click();await page.getByRole('button',{name:'modified · long.txt'}).click();await expect(page.locator('.cm-mergeView')).toHaveCount(1);const docs=await page.evaluate(()=>(window as any).comparisonDocs());expect(docs[0].length).toBe(120007);expect(docs[1].length).toBe(130007);expect(docs[1].endsWith('END-NEW')).toBe(true);await expect(page.locator('#agents-run-approve')).toHaveCount(0);await page.getByRole('button',{name:'added · huge.txt'}).click();await expect(page.locator('.cm-mergeView')).toHaveCount(0);await expect(page.locator('.agents-diff-caption')).toContainText('no truncated comparison');});

test('failed review offers revisions and human review without applying automatically',async({page})=>{await page.evaluate(async()=>{const w=window as any;w.runs=[{id:'failed',task:'Fix problem',state:'reviewFailed',reviewRound:0,events:[],outputs:[{stepId:'review',text:'Add a missing test',reviewPassed:false}],changes:[],reviewHash:'hash'}];await w.panel.refresh();});await page.getByRole('button',{name:'Details / review'}).click();await expect(page.getByRole('dialog')).toContainText('reviewer reported issues');await expect(page.locator('#agents-run-approve')).toHaveCount(0);await page.locator('#agents-run-revise').click();expect(await page.evaluate(()=>(window as any).control.action)).toBe('revise');await page.evaluate(async()=>{const w=window as any;w.runs[0].reviewRound=2;await w.panel.refresh();});await page.getByRole('button',{name:'Details / review'}).click();await expect(page.locator('#agents-run-revise')).toHaveCount(0);await page.locator('#agents-run-review-anyway').click();expect(await page.evaluate(()=>(window as any).control.action)).toBe('reviewAnyway');});

test('deleting run requires confirmation and active runs do not expose deletion',async({page})=>{await page.evaluate(async()=>{const w=window as any;w.runs=[{id:'saved',task:'Saved run',state:'awaitingApproval',events:[],changes:[],reviewHash:'hash'},{id:'active',task:'Running run',state:'running',events:[],changes:[]}];await w.panel.refresh();});const saved=page.locator('.agents-run').filter({hasText:'Saved run'});await expect(page.locator('.agents-run').filter({hasText:'Running run'}).getByRole('button',{name:'Delete run',exact:true})).toHaveCount(0);await saved.getByRole('button',{name:'Delete run',exact:true}).click();await expect(page.getByRole('dialog')).toContainText('does not undo changes already applied');await page.locator('#agents-delete-run-cancel').click();expect(await page.evaluate(()=>(window as any).control)).toBeUndefined();await saved.getByRole('button',{name:'Delete run',exact:true}).click();await page.locator('#agents-delete-run-confirm').click();expect(await page.evaluate(()=>(window as any).control)).toEqual({id:'saved',action:'delete'});});

test('intermediate planner findings offer continuation without impossible send-back',async({page})=>{await page.evaluate(async()=>{const w=window as any;w.runs=[{id:'planner',task:'Plan then implement',state:'reviewFailed',currentStep:0,reviewRound:0,workflow:{steps:[{write:false},{write:true},{write:false}]},events:[],outputs:[{stepId:'plan',text:'A plan without review marker'}],changes:[]}];await w.panel.refresh();});await page.getByRole('button',{name:'Details / review'}).click();await expect(page.locator('#agents-run-revise')).toHaveCount(0);await expect(page.locator('#agents-run-approve')).toHaveCount(0);await page.getByRole('button',{name:'Continue past these findings',exact:true}).click();expect(await page.evaluate(()=>(window as any).control.action)).toBe('continueFindings');});

test('refresh never chooses an account for a custom role or restores a cleared selection',async({page})=>{await page.locator('#agents-add-role').click();await page.evaluate(async()=>{await (window as any).panel.refresh();});await expect(page.locator('.agents-step').last().getByLabel('Account',{exact:true})).toHaveValue('');await page.locator('#agents-task').fill('Do not charge an unselected role');await page.locator('#agents-start').click();expect(await page.evaluate(()=>(window as any).started)).toBeUndefined();await page.locator('.agents-step').first().getByLabel('Account',{exact:true}).selectOption('');await page.evaluate(async()=>{await (window as any).panel.refresh();});await expect(page.locator('.agents-step').first().getByLabel('Account',{exact:true})).toHaveValue('');});

test('ordered backups survive template reload and clear on primary change',async({page})=>{
 await page.evaluate(async()=>{const w=window as any;w.accounts=[...w.accounts,{...w.accounts[0],id:'extra'},{...w.accounts[0],id:'linux',runtime:'wsl:Arch'}];await w.panel.refresh();});
 const role=page.locator('.agents-step').first();
 await role.locator('.agents-backups > summary').click();
 const add=role.getByLabel('Add backup');
 await expect(add.locator('option')).toHaveCount(3);
 await add.selectOption('r');
 await add.selectOption('extra');
 await role.getByText('Earlier').last().click();
 await page.locator('.agents-saved > summary').click();await page.locator('#agents-save-workflow').click();
 await role.getByLabel('Account',{exact:true}).selectOption('r');
 await expect(role.locator('.agents-backups > summary')).toContainText('(0)');
 await page.getByLabel('Saved workflows').selectOption({index:0});
 await page.getByLabel('Saved workflows').selectOption({index:1});
 await page.locator('#agents-task').fill('Make changes');
 await page.locator('#agents-start').click();
 await expect(page.getByRole('dialog')).toContainText('Extra usage may cost money');
 await page.locator('#agents-backups-cancel').click();
 expect(await page.evaluate(()=>(window as any).started)).toBeUndefined();
 await page.locator('#agents-start').click();
 await page.locator('#agents-backups-start').click();
 expect(await page.evaluate(()=>(window as any).started.workflow.steps[0].fallbackAccountIds)).toEqual(['extra','r']);
});

for(const paid of [true,false])test('account decision binds consent to selection '+paid,async({page})=>{
 await page.evaluate(async()=>{const w=window as any;w.runs=[{id:'q',task:'Task',state:'accountRequired',currentStep:0,workflow:{steps:[{name:'Edit',accountId:'c',fallbackAccountIds:['r']}]},accountProgress:{pendingAccountId:'r',selectedAccountId:'c',pendingReason:'Billing unknown',exhaustedAccountIds:['c']},events:[]}];await w.panel.refresh();});
 await page.getByText('Details / review').click();
 const dialog=page.getByRole('dialog');
 await expect(dialog).toContainText('Billing unknown');
 const checkbox=dialog.getByRole('checkbox');
 await expect(checkbox).not.toBeChecked();
 await checkbox.check();
 if(!paid){await dialog.getByLabel('Continue with').selectOption('c');await expect(checkbox).not.toBeChecked();}
 await dialog.getByText('Continue role').click();
 expect(await page.evaluate(()=>(window as any).control)).toEqual({id:'q',action:'useFallback',accountId:paid?'r':'c',allowPaid:paid});
});

async function openChat(page:import('@playwright/test').Page, answers:any[]){
 await page.evaluate(async answers=>{
  const w=window as any,old=w.__TAURI_INTERNALS__.invoke;
  w.messages=[];
  w.accounts=[...w.accounts,{...w.accounts[0],id:'backup',name:'Codex backup'},{...w.accounts[0],id:'wsl',runtime:'wsl:Arch'}];
  await w.panel.refresh();
  w.__TAURI_INTERNALS__.invoke=async(c:string,a:any)=>{
   if(c==='chat_stop'){w.stopped=a.id;w.complete({kind:'quota',text:'late'});return;}
   if(c!=='chat_turn')return old(c,a);
   w.messages.push(a);const answer=answers.shift();
   if(answer==='wait')return new Promise(resolve=>w.complete=resolve);
   if(answer==='error')throw Error('Network unavailable');
   return answer;
  };
 },answers);
 await page.getByText('Chat with fallback',{exact:true}).first().click();
 await expect(page.getByLabel('Add chat backup').locator('option')).toHaveCount(3);
 await page.getByLabel('Add chat backup').selectOption('backup');
 const input=page.getByLabel('Chat message');
 await input.fill('First request');
 await expect(page.locator('[data-send]')).toBeDisabled();
 await page.locator('[data-permit] input').check();
 return input;
}
test('chat carries prior turns and partial public answer across one quota switch',async({page})=>{
 const input=await openChat(page,[{kind:'answer',text:'Remember blue'},{kind:'quota',text:'I edited one file'},{kind:'answer',text:'Done'},{kind:'answer',text:'Next'}]);
 await input.press('Enter');await input.fill('Continue it');await input.press('Enter');
 await expect(page.getByRole('log')).toContainText('Done');
 await input.fill('One more');await input.press('Enter');
 const calls=await page.evaluate(()=>(window as any).messages);
 expect(calls.map((a:any)=>a.accountId)).toEqual(['c','c','backup','backup']);
 for(const text of ['First request','Remember blue','I edited one file','Continue it'])expect(calls[2].turn.prompt).toContain(text);
 expect(calls[2].turn.write).toBe(false);
 await page.getByText('← Workflows').click();await page.getByText('Return to chat').click();
 await expect(page.getByRole('log')).toContainText('One more');
 await page.evaluate(()=>(window as any).panel.workspaceChanged());
 await expect(page.getByText('Return to chat')).toBeHidden();
 await expect(page.locator('.chat-log')).toBeEmpty();
});
test('unknown billing needs consent per attempt, exhaustion cannot cycle',async({page})=>{
 const input=await openChat(page,[{kind:'approval',text:'Unknown login'},{kind:'quota',text:''},{kind:'approval',text:'Backup billing'},{kind:'quota',text:''}]);
 await input.press('Enter');
 await page.locator('[data-pay]').click();
 await expect(page.getByRole('status')).toContainText('Backup billing');
 expect(await page.evaluate(()=>(window as any).messages.map((a:any)=>a.turn.allowPaid))).toEqual([false,true,false]);
 await page.locator('[data-pay]').click();
 await expect(page.locator('[data-reset]')).toBeVisible();
 expect(await page.evaluate(()=>(window as any).messages.length)).toEqual(4);
});
test('stopping prevents late quota fallback',async({page})=>{
 const input=await openChat(page,['wait']);await input.press('Enter');await page.locator('[data-stop]').click();
 await expect(page.getByRole('status')).toContainText('Stopped');
 expect(await page.evaluate(()=>{const w=window as any;return w.messages.length===1&&w.stopped===w.messages[0].id})).toBeTruthy();
});
test('other errors never switch and edits require opt in',async({page})=>{
 const input=await openChat(page,['error']);await page.locator('[data-write]').check();await input.press('Enter');
 await expect(page.getByRole('status')).toContainText('Network unavailable');
 expect(await page.evaluate(()=>(window as any).messages.map((a:any)=>[a.accountId,a.turn.write]))).toEqual([['c',true]]);
});

test('chat retry includes progress warning and keeps end of long reply',async({page})=>{
 const input=await openChat(page,[{kind:'answer',text:'x'.repeat(100000)+'Remember final detail'},'error',{kind:'answer',text:'complete'}]);
 await input.press('Enter');await input.fill('Check the file');await input.press('Enter');
 await page.locator('[data-retry]').click();
 const p=await page.evaluate(()=>(window as any).messages[2].turn.prompt);
 expect(p).toContain('Remember final detail');expect(p).toContain('avoid repeating side effects');
});
test('unconfirmed cleanup leaves no retry option',async({page})=>{
 const input=await openChat(page,[]);
 await page.evaluate(()=>{const w=window as any,old=w.__TAURI_INTERNALS__.invoke;w.__TAURI_INTERNALS__.invoke=(c:string,a:any)=>{if(c==='chat_turn')throw Error('Run cleanup could not be confirmed: helper timed out');return old(c,a);};});
 await input.press('Enter');await expect(page.getByRole('status')).toContainText('Verify all workers');
 await expect(page.locator('[data-retry]')).toBeHidden();await expect(page.locator('[data-send]')).toBeDisabled();
});

test('a saved backup can join an exhausted chat without losing messages',async({page})=>{
 const input=await openChat(page,[{kind:'answer',text:'blue context'},{kind:'quota',text:''},{kind:'quota',text:''},{kind:'answer',text:'new backup success'}]);
 await input.press('Enter');await input.fill('next message');await input.press('Enter');
 await expect(page.locator('[data-reset]')).toBeVisible();
 await page.getByText('← Workflows').click();
 await page.evaluate(async()=>{const w=window as any,old=w.__TAURI_INTERNALS__.invoke;
  w.accounts=[...w.accounts,{...w.accounts[0],id:'extra',name:'Extra'}];
  w.__TAURI_INTERNALS__.invoke=(c:string,a:any)=>c==='agent_accounts_list'?{revision:2,accounts:w.accounts}:old(c,a);
  await w.panel.refresh();});
 await page.getByText('Return to chat').click();
 await page.getByLabel('Add chat backup').selectOption('extra');
 await expect(page.locator('[data-next]')).toBeDisabled();await page.locator('[data-permit] input').check();
 await page.locator('[data-next]').click();await expect(page.getByRole('log')).toContainText('new backup success');
 const call=await page.evaluate(()=>(window as any).messages.at(-1));
 expect(call.accountId).toBe('extra');expect(call.revision).toBe(2);expect(call.turn.prompt).toContain('blue context');
 await page.getByText('Use primary again').click();await expect(page.locator('.chat-meta')).toContainText('Codex personal');
 await page.getByText('New chat',{exact:true}).click();await page.getByText('Keep chat').click();await expect(page.getByRole('log')).toContainText('blue context');
});

test('chat billing consent follows only the approved account and clears with new chat',async({page})=>{
 const input=await openChat(page,[{kind:'approval',text:'Unverified'},{kind:'answer',text:'ready'},{kind:'quota',text:''},{kind:'approval',text:'Confirm backup'}]);
 await input.press('Enter');await page.locator('[data-pay-chat]').click();
 await input.fill('next');await input.press('Enter');
 await expect(page.getByRole('status')).toContainText('Confirm backup');
 expect(await page.evaluate(()=>(window as any).messages.map((a:any)=>a.turn.allowPaid))).toEqual([false,true,true,false]);
 await page.locator('[data-clear]').click();await page.locator('#clear-chat').click();
 await page.getByText('Chat with fallback',{exact:true}).first().click();
 await input.fill('fresh');await input.press('Enter');
 await expect.poll(()=>page.evaluate(()=>(window as any).messages.length)).toBe(5);
 expect(await page.evaluate(()=>(window as any).messages.at(-1).turn.allowPaid)).toBe(false);
});
test('ordinary errors keep partial public progress for retry',async({page})=>{
 const input=await openChat(page,[{kind:'failure',text:{message:'timeout',partial:'Edited A'}},{kind:'answer',text:'Complete'}]);
 await input.press('Enter');await expect(page.getByRole('log')).toContainText('Edited A');
 await page.locator('[data-retry]').click();
 const second=await page.evaluate(()=>(window as any).messages[1]);
 expect(second.accountId).toBe('c');expect(second.turn.prompt).toContain('Edited A');
});

test('pending chat can retry after every account is removed and restored',async({page})=>{
 const input=await openChat(page,['error',{kind:'answer',text:'recovered context'}]);
 await input.press('Enter');await expect(page.locator('[data-retry]')).toBeVisible();
 await page.evaluate(async()=>{const w=window as any,old=w.__TAURI_INTERNALS__.invoke;
  w.savedAccounts=w.accounts;w.accounts=[];w.accountRevision=2;
  w.__TAURI_INTERNALS__.invoke=(c:string,a:any)=>c==='agent_accounts_list'?{revision:w.accountRevision,accounts:w.accounts}:old(c,a);
  await w.panel.refresh();});
 await expect(page.locator('.chat-status')).toContainText('Add a CLI account');
 await page.evaluate(async()=>{const w=window as any;w.accounts=w.savedAccounts;w.accountRevision=3;await w.panel.refresh();});
 await page.locator('[data-retry]').click();await expect(page.getByRole('log')).toContainText('recovered context');
});


test('deleting every account disables sending a new message',async({page})=>{
 const input=await openChat(page,[]);
 await page.evaluate(async()=>{const w=window as any,old=w.__TAURI_INTERNALS__.invoke;
 w.__TAURI_INTERNALS__.invoke=(c:string,a:any)=>c==='agent_accounts_list'?{revision:2,accounts:[]}:old(c,a);await w.panel.refresh();});
 await input.fill('keep this draft');await expect(page.locator('[data-send]')).toBeDisabled();
 await input.press('Enter');await expect(input).toHaveValue('keep this draft');
});
