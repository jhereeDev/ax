import {uiIcon} from './ui-icons';
import { fileIcon } from './icons';
export type ExplorerEntry = { name: string; path: string; directory: boolean };
let explorerIds=0;
type Listing = { entries: ExplorerEntry[]; truncated: boolean };
/** Lazy tree: reads only visible expanded folders; a generation prevents late results crossing roots. */
export function createExplorer(host: HTMLElement, options: {
  list(path: string): Promise<Listing>; open(entry: ExplorerEntry): void;
  menu(entry: ExplorerEntry, target: HTMLElement): void; select(path: string): void;
}) {
  host.setAttribute('role','tree');host.setAttribute('aria-label','Workspace files');
  let roving='';
  const expanded = new Set<string>(); const cache=new Map<string,Listing>(); let generation = 0; let selected = ''; let base = '';
  const pathOf = (el: Element | null) => (el?.closest<HTMLElement>('[data-path]'))?.dataset.path;
  // Selection and keyboard focus are independent: an editor tab change must not move focus.
  function paintSelection() {
    for (const row of host.querySelectorAll<HTMLElement>('.tree-row')) {
      const active = row.dataset.path === selected;
      row.classList.toggle('selected', active);
      row.querySelector('[role=treeitem]')?.setAttribute('aria-selected', String(active));
    }
  }
  let marks = new Map<string,string>();
  /** Git state per file; folders show a dot when something inside changed. */
  function paintMarks() {
    const folders = new Set<string>();
    for (const path of marks.keys()) for (let i = path.lastIndexOf('/'); i > 0; i = path.lastIndexOf('/', i - 1)) folders.add(path.slice(0, i));
    for (const row of host.querySelectorAll<HTMLElement>('.tree-row')) {
      const path = row.dataset.path!.replaceAll('\\', '/'), mark = marks.get(path) ?? (folders.has(path) ? 'inside' : '');
      if (mark) row.dataset.change = mark; else delete row.dataset.change;
    }
  }
  async function render(path = base) {
    base = path; const ticket = ++generation;
    const focused = host.contains(document.activeElement) ? pathOf(document.activeElement) : undefined;
    host.setAttribute('aria-busy', 'true');
    const fragment = document.createDocumentFragment(); let total = 0;
    async function folder(parent: Node, directory: string, depth: number) {
      if (depth > 24 || total >= 3000) return;
      let result: Listing;
      try { result = cache.get(directory) ?? await options.list(directory);if(ticket===generation)cache.set(directory,result); }
      catch (e) { const note = document.createElement('p'); note.className = 'tree-note'; note.textContent = String(e); parent.appendChild(note); return; }
      if (ticket !== generation) return;
      for (const entry of result.entries) {
        if (++total > 3000) break;
        const row = document.createElement('div'); row.className = 'tree-row'; row.dataset.path = entry.path;
        row.style.setProperty('--depth', String(depth)); row.classList.toggle('selected', entry.path === selected);
        const button = document.createElement('button'); button.className = 'file-row'; button.title = entry.path;
        button.setAttribute('aria-label', entry.name);button.setAttribute('role','treeitem');button.setAttribute('aria-level',String(depth+1));button.setAttribute('aria-selected',String(entry.path===selected));button.tabIndex=-1;button.id='explorer-item-'+(++explorerIds);
        button.onfocus=()=>{roving=entry.path;for(const item of host.querySelectorAll<HTMLElement>('[role=treeitem]'))item.tabIndex=item===button?0:-1;};
        if (entry.directory) button.setAttribute('aria-expanded', String(expanded.has(entry.path)));
        const chevron = document.createElement('span'); chevron.className = 'tree-chevron'; chevron.setAttribute('aria-hidden', 'true');
        if(entry.directory)chevron.append(uiIcon(expanded.has(entry.path)?'down':'chevron'));
        const name = document.createElement('span'); name.className = 'tree-name'; name.textContent = entry.name;
        button.append(chevron, fileIcon(entry.name, entry.directory, expanded.has(entry.path)), name);
        const more = document.createElement('button'); more.className = 'tree-more'; more.append(uiIcon('more'));
        more.tabIndex=-1;more.setAttribute('aria-label', 'Actions for ' + entry.name); more.title = 'File actions';
        const select = () => { selected = entry.path;roving=entry.path;paintSelection();for(const item of host.querySelectorAll<HTMLElement>('[role=treeitem]')){item.setAttribute('aria-selected',String(item===button));item.tabIndex=item===button?0:-1;} options.select(entry.directory ? entry.path : entry.path.replace(/\/?[^/]+$/, '')); };
        button.onclick = () => { select(); if (entry.directory) { expanded.has(entry.path) ? expanded.delete(entry.path) : expanded.add(entry.path); void render(); } else { options.open(entry); } };
        button.onkeydown = e => {
          const rows = [...host.querySelectorAll<HTMLButtonElement>('.tree-row > .file-row')]; const i = rows.indexOf(button);
          if (['ArrowDown','ArrowUp','Home','End'].includes(e.key)) { e.preventDefault(); rows[e.key==='Home'?0:e.key==='End'?rows.length-1:Math.max(0,Math.min(rows.length-1,i+(e.key==='ArrowDown'?1:-1)))]?.focus(); }
          if (e.key === 'ArrowRight' && entry.directory) { e.preventDefault(); if (!expanded.has(entry.path)) { select(); expanded.add(entry.path); void render(); } else if(rows[i+1]&&Number(rows[i+1].getAttribute('aria-level'))>depth+1)rows[i+1].focus(); }
          if (e.key === 'ArrowLeft') { e.preventDefault(); if (entry.directory && expanded.has(entry.path)) { expanded.delete(entry.path); void render(); } else { const parentPath=entry.path.replace(/\/?[^/]+$/,''); rows.find(b=>pathOf(b)===parentPath)?.focus(); } }
          if ((e.key === 'F10' && e.shiftKey)||e.key==='ContextMenu') { e.preventDefault(); select(); options.menu(entry, more); }
        };
        more.onclick = () => { select(); options.menu(entry, more); };
        row.oncontextmenu = e => { e.preventDefault(); select(); options.menu(entry, more); };
        row.append(button, more); parent.appendChild(row);
        if (entry.directory && expanded.has(entry.path)) { const group = document.createElement('div'); group.className='tree-group';group.setAttribute('role','group');group.id=button.id+'-group';button.setAttribute('aria-owns',group.id);parent.appendChild(group); await folder(group, entry.path, depth+1); }
      }
      if (!result.entries.length || result.truncated) { const note = document.createElement('p'); note.className='tree-note'; note.style.paddingLeft = `${18+depth*14}px`; note.textContent=result.truncated?'More entries exist. Narrow to this folder to browse them.':'Empty folder'; parent.appendChild(note); }
    }
    await folder(fragment, path, 0);
    if (ticket !== generation) return;
    const restoreFocus=host.contains(document.activeElement);
    host.replaceChildren(fragment); paintSelection(); paintMarks(); host.removeAttribute('aria-busy');
    const items=[...host.querySelectorAll<HTMLButtonElement>('[role=treeitem]')];
    let wanted=focused??roving;let target=items.find(item=>pathOf(item)===wanted);
    while(!target&&wanted.includes('/')){wanted=wanted.slice(0,wanted.lastIndexOf('/'));target=items.find(item=>pathOf(item)===wanted);}
    target??=items[0];if(target){target.tabIndex=0;roving=pathOf(target)??'';if(restoreFocus)target.focus();}
    else{host.tabIndex=0;if(restoreFocus)host.focus();}
    if(items.length)host.removeAttribute('tabindex');
    if(total>=3000){const note=document.createElement('p');note.className='tree-note';note.textContent='Explorer limited to 3,000 visible entries.';host.append(note);}
  }
  return { setChanges(changes:{path:string;status:string}[]) { marks=new Map(changes.map(c=>[c.path,c.status.includes('D')?'deleted':c.status==='??'||c.status.startsWith('A')?'added':'modified']));paintMarks(); }, setActive(path:string) { selected=path;paintSelection(); }, refresh(path=base) {cache.clear();return render(path);}, paths:()=>[...cache.values()].flatMap(v=>v.entries.map(e=>e.path)), reset() { generation++; cache.clear();expanded.clear(); selected='';roving=''; base='';host.replaceChildren();host.removeAttribute('aria-busy'); },
    toggle(path:string) { expanded.has(path)?expanded.delete(path):expanded.add(path); return render(); },
    expanded: (path:string)=>expanded.has(path), collapse() { expanded.clear(); return render(); },
    reveal(path:string) { let p=path; while(p.includes('/')) { p=p.slice(0,p.lastIndexOf('/')); expanded.add(p); } return render(); },
    cancel() { generation++; host.removeAttribute('aria-busy'); },
  };
}
