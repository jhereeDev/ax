import {test,expect} from '@playwright/test';import {build} from 'vite';let bundle='';
test.beforeAll(async()=>{const result:any=await build({configFile:false,logLevel:'error',build:{write:false,rollupOptions:{input:'virtual:explorer'}},plugins:[{name:'explorer-test',resolveId:id=>id==='virtual:explorer'?process.cwd()+'/virtual-explorer.ts':null,load:id=>id.endsWith('virtual-explorer.ts')?`import {createExplorer} from './src/explorer';const w=window;w.calls=[];w.entries={'':[{name:'src',path:'src',directory:true},{name:'readme.md',path:'readme.md',directory:false}],src:[{name:'nested',path:'src/nested',directory:true},{name:'a.ts',path:'src/a.ts',directory:false}],'src/nested':[{name:'b.ts',path:'src/nested/b.ts',directory:false}]};w.tree=createExplorer(document.body.appendChild(document.createElement('div')),{list:async path=>{w.calls.push(path);if(w.hold===path)await new Promise(r=>w.release=r);return {entries:w.entries[path]??[],truncated:false};},open:e=>w.opened=e.path,select:path=>w.selected=path,menu:e=>{w.menu=e.path;w.menuSelection=[...document.querySelectorAll('.tree-row.selected')].map(row=>row.dataset.path);}});w.tree.refresh();`:null}]});bundle=result.output.find((x:any)=>x.type==='chunk').code;});
test.beforeEach(async({page})=>{await page.route('http://tree.test/**',route=>route.fulfill({contentType:route.request().url().endsWith('.js')?'text/javascript':'text/html',body:route.request().url().endsWith('.js')?bundle:'<body><script type="module" src="/test.js"></script><button id="outside">Outside</button>'}));await page.goto('http://tree.test/');await expect(page.getByRole('treeitem')).toHaveCount(2);});
test('nested expansion retains root and reuses cached listings',async({page})=>{await page.getByRole('treeitem',{name:'src',exact:true}).click();await page.getByRole('treeitem',{name:'nested',exact:true}).click();await expect(page.getByRole('treeitem',{name:'b.ts',exact:true})).toHaveAttribute('aria-level','3');await expect(page.getByRole('treeitem',{name:'readme.md',exact:true})).toBeVisible();await page.getByRole('treeitem',{name:'src',exact:true}).click();await page.getByRole('treeitem',{name:'src',exact:true}).click();await expect(page.getByRole('treeitem',{name:'b.ts',exact:true})).toBeVisible();expect(await page.evaluate(()=>(window as any).calls)).toEqual(['','src','src/nested']);await page.getByRole('treeitem',{name:'b.ts',exact:true}).click();expect(await page.evaluate(()=>(window as any).opened)).toBe('src/nested/b.ts');});
test('roving keyboard navigation, parent collapse and actions',async({page})=>{const root=page.getByRole('treeitem',{name:'src',exact:true});await root.focus();await page.keyboard.press('ArrowRight');await expect(root).toHaveAttribute('aria-expanded','true');await page.keyboard.press('ArrowRight');await expect(page.getByRole('treeitem',{name:'nested',exact:true})).toBeFocused();await page.keyboard.press('ArrowLeft');await expect(root).toBeFocused();await page.keyboard.press('ArrowLeft');await expect(root).toHaveAttribute('aria-expanded','false');await page.keyboard.press('End');await expect(page.getByRole('treeitem',{name:'readme.md',exact:true})).toBeFocused();await expect(page.locator('[role=treeitem][tabindex="0"]')).toHaveCount(1);await page.keyboard.press('Shift+F10');expect(await page.evaluate(()=>(window as any).menu)).toBe('readme.md');await page.getByRole('button',{name:'Actions for src',exact:true}).click();expect(await page.evaluate(()=>(window as any).menu)).toBe('src');});
test('stale async root response cannot replace a reset tree',async({page})=>{await page.evaluate(()=>{const w=window as any;w.hold='src';void w.tree.toggle('src');});await expect.poll(()=>page.evaluate(()=>!!(window as any).release)).toBe(true);await page.evaluate(async()=>{const w=window as any;w.tree.reset();w.entries['']=[{name:'new-root.ts',path:'new-root.ts',directory:false}];await w.tree.refresh();w.release();});await expect(page.getByRole('treeitem')).toHaveCount(1);await expect(page.getByRole('treeitem',{name:'new-root.ts'})).toBeVisible();});
test('refresh restores nearest visible parent and does not steal outside focus',async({page})=>{await page.getByRole('treeitem',{name:'src',exact:true}).click();await page.getByRole('treeitem',{name:'a.ts',exact:true}).focus();await page.evaluate(async()=>{const w=window as any;w.entries.src=[];await w.tree.refresh();});await expect(page.getByRole('treeitem',{name:'src',exact:true})).toBeFocused();await page.locator('#outside').focus();await page.evaluate(()=>(window as any).tree.refresh());await expect(page.locator('#outside')).toBeFocused();await expect(page.locator('[role=treeitem][tabindex="0"]')).toHaveCount(1);});
test('caps visible rows and keeps one tab stop',async({page})=>{await page.evaluate(async()=>{const w=window as any;w.entries['']=Array.from({length:3010},(_,i)=>({name:'file-'+i,path:'file-'+i,directory:false}));await w.tree.refresh();});await expect(page.getByRole('treeitem')).toHaveCount(3000);await expect(page.locator('[role=treeitem][tabindex="0"]')).toHaveCount(1);await expect(page.getByText('Explorer limited to 3,000 visible entries.')).toBeVisible();});

test('active editor selection updates without changing creation directory or keyboard focus',async({page})=>{
  const src=page.getByRole('treeitem',{name:'src',exact:true});
  await src.click();
  await expect(src).toBeFocused();
  await page.evaluate(()=>(window as any).tree.setActive('readme.md'));
  await expect(page.locator('.tree-row.selected')).toHaveAttribute('data-path','readme.md');
  await expect(page.getByRole('treeitem',{name:'readme.md',exact:true})).toHaveAttribute('aria-selected','true');
  await expect(src).toHaveAttribute('aria-selected','false');
  await expect(src).toBeFocused();
  expect(await page.evaluate(()=>(window as any).selected)).toBe('src');
  await expect(page.locator('[role=treeitem][tabindex="0"]')).toHaveCount(1);
  await page.evaluate(()=>(window as any).tree.setActive(''));
  await expect(page.locator('.tree-row.selected')).toHaveCount(0);
});
test('right click and keyboard menus paint their selection before opening',async({page})=>{
  await page.getByRole('treeitem',{name:'readme.md',exact:true}).click();
  await page.getByRole('treeitem',{name:'src',exact:true}).click({button:'right'});
  expect(await page.evaluate(()=>(window as any).menuSelection)).toEqual(['src']);
  await expect(page.locator('.tree-row.selected')).toHaveAttribute('data-path','src');
  await expect(page.getByRole('treeitem',{name:'src',exact:true})).toHaveAttribute('aria-selected','true');
  const readme=page.getByRole('treeitem',{name:'readme.md',exact:true});await readme.focus();await page.keyboard.press('Shift+F10');
  expect(await page.evaluate(()=>(window as any).menuSelection)).toEqual(['readme.md']);
  expect(await page.evaluate(()=>(window as any).selected)).toBe('');
});
test('active selection survives pending renders and remains selected when revealed',async({page})=>{
  await page.evaluate(()=>{const w=window as any;w.entries[''].reverse();w.hold='src';void w.tree.toggle('src');});
  await expect.poll(()=>page.evaluate(()=>!!(window as any).release)).toBe(true);
  await page.locator('#outside').focus();
  await page.evaluate(()=>{const w=window as any;w.tree.setActive('readme.md');w.release();});
  await expect(page.locator('.tree-row.selected')).toHaveAttribute('data-path','readme.md');
  await expect(page.locator('#outside')).toBeFocused();
  await page.evaluate(async()=>{const w=window as any;await w.tree.collapse();w.tree.setActive('src/nested/b.ts');await w.tree.reveal('src/nested/b.ts');});
  await expect(page.locator('.tree-row.selected')).toHaveAttribute('data-path','src/nested/b.ts');
  await expect(page.locator('[role=treeitem][tabindex="0"]')).toHaveCount(1);
});
