import { invoke, Channel, isTauri } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { open } from '@tauri-apps/plugin-dialog';
import { getCurrentWindow } from '@tauri-apps/api/window';
import {createTerminals} from './terminals';
import {createTerminalContinuity} from './terminal-continuity';
import {createSettings} from './settings';
import {createRecovery} from './recovery';
import {uiIcon,iconButton} from './ui-icons';
import {fileIcon} from './icons';
import {createExplorer} from './explorer';
import {attachSuggestions,createMenu} from './ui';
import type { SourceEditor } from './source-view';
import { initLayout } from './layout';
import {createDialog} from './ui';
import {createPalette,type Command} from './palette';
import {createToasts} from './toasts';
import {recentProjects,rememberProject,forgetProject,projectName,projectPlace} from './projects';
import {launchSet,chooseLaunch} from './launch';
import './style.css';
import './theme.css';
import axIcon from './assets/ax.png';

type Entry = { name: string; path: string; directory: boolean };
type Change = { status: string; path: string };
type Lifecycle = { kind: 'closed'; exit_code: number } | { kind: 'error'; message: string };
const desktop = isTauri();
const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
$('app').innerHTML = `
<header class="topbar"><span class="app-name"><img src="${axIcon}" alt="" width="22" height="22">AX</span><button id="open-workspace">Open Folder…</button><button id="open-wsl">Open WSL…</button><button id="save-file" disabled>Save</button><button id="quick-open" disabled>Go to File… <kbd>Ctrl P</kbd></button><button id="web-preview-open">Website…</button><button id="settings-open" title="Settings JSON">⚙ Settings</button><button id="workspace-name" class="workspace-crumb">No folder open</button><button id="toggle-sidebar" title="Toggle explorer (Ctrl+B)" aria-label="Toggle explorer">Explorer</button><button id="toggle-terminal" title="Toggle terminal (Ctrl+J)" aria-label="Toggle terminal">Terminal</button></header>
<div id="wsl-connection" role="alert" hidden><span id="wsl-connection-message"></span> <button id="wsl-reconnect">Reconnect</button></div>
<div id="save-warnings" role="alert" hidden></div>
<main class="layout" id="layout"><aside class="sidebar" id="sidebar"><div class="section-head"><span>EXPLORER</span><button id="open-folder" title="Open folder" aria-label="Open folder">…</button></div><div class="sidebar-tabs"><button id="files-tab" class="selected">Files</button><button id="changes-tab">Changes <span id="change-count">0</span></button><button id="refresh" title="Refresh explorer" aria-label="Refresh workspace">↻</button></div><div class="explorer-actions"><button id="new-file" title="New file">+ File</button><button id="new-folder" title="New folder">+ Folder</button><button id="search-workspace" title="Search project (Ctrl+Shift+F)">⌕ Search</button></div><div id="directory-path" class="directory-path"></div><div id="file-list" class="file-list"><p class="aside-note">No folder open.</p></div></aside>
<div id="sidebar-resize" class="splitter vertical" role="separator" tabindex="0" aria-label="Resize explorer" aria-orientation="vertical"></div>
<section class="workbench"><section class="source-panel"><div id="editor-tabs" class="editor-tabs" role="tablist" aria-label="Open files"></div><div class="source-bar"><span id="source-title">Editor</span><span id="file-mode"></span><button id="language-enable" title="Start configured language server">Language</button><button id="send-context" disabled>Send context</button><button id="compare-file" disabled>Compare</button><button id="save-as" disabled>Save As…</button><button id="copy-file" disabled title="Copy the active buffer">Copy my version</button><button id="reload-file" disabled title="Reload the active file from disk">Reload</button><button id="viewer-only" disabled>Viewer only</button><button id="preview-file" disabled title="Toggle rendered preview">Preview</button></div>
<div id="review-bar" hidden><span id="review-stats"></span><span id="review-position"></span><span class="spacer"></span><button id="review-previous" title="Previous change (Shift+F3)">Previous</button><button id="review-next" title="Next change (F3)">Next</button><button id="review-open">Open file</button><button id="review-stage">Accept</button><button id="review-revert">Revert…</button></div>
<div id="welcome"><div class="welcome-main"><img class="welcome-logo" src="${axIcon}" alt="" width="44" height="44"><h1>AX</h1><p id="welcome-text">Your AI terminals and your code, side by side.</p><div class="welcome-actions"><button id="welcome-open" class="primary">Open a workspace</button><button id="welcome-launch" hidden>Launch AIs <kbd>F10</kbd></button></div></div><div id="welcome-recent"></div><dl class="shortcuts"><dt>Command palette</dt><dd><kbd>Ctrl Shift P</kbd></dd><dt>Go to file</dt><dd><kbd>Ctrl P</kbd></dd><dt>Send selection to an AI</dt><dd><kbd>Ctrl L</kbd></dd><dt>Projects</dt><dd><kbd>F9</kbd></dd></dl></div>
<div id="editor-surface" hidden><div id="source"></div><section id="preview-pane" hidden><div class="preview-label">STATIC PREVIEW · scripts and external assets disabled</div><iframe id="preview-frame" title="File preview" sandbox="" referrerpolicy="no-referrer"></iframe></section></div></section>
<div id="terminal-resize" class="splitter horizontal" role="separator" tabindex="0" aria-label="Resize terminal" aria-orientation="horizontal"></div>
<section class="terminal-panel" id="terminal-panel"><div class="terminal-toolbar"><div class="terminal-heading"><strong>TERMINAL</strong><span id="session-state">Stopped</span></div><div class="terminal-actions"><label class="sr-only" for="profile">Terminal profile</label><select id="profile"><option value="powershell">PowerShell</option><option value="cmd">Command Prompt</option><option value="claude">Claude Code</option><option value="codex">Codex</option></select><button id="start-terminal" disabled title="New terminal">Start session</button><button id="grid-terminal">Grid</button><button id="split-terminal" title="Split terminals side by side">◫</button><button id="stack-terminal" title="Split terminals vertically">⊟</button><button id="stop-terminal" disabled>Stop</button><button id="terminal-handoff" title="Checkpoints and switching AI">Switch AI</button><button id="insert-handoff" hidden>Insert handoff</button><button id="maximize-terminals" aria-label="Maximize terminals" title="Maximize terminals" aria-pressed="false">⛶</button><button id="hide-terminal" title="Hide terminal (session keeps running)" aria-label="Hide terminal">×</button></div></div><div id="terminal-tabs" class="terminal-tabs" role="tablist" aria-label="Terminal sessions"></div><div class="terminal-body"><div id="terminal"></div><div id="terminal-empty"><span>Select a shell or agent, then start a session.</span></div></div><div class="terminal-foot"><span id="session-detail">No active session</span><span id="terminal-profile-detail">Profiles configured in Settings</span></div></section></section></main>
<footer class="statusbar"><button id="status-project" title="Projects (F9)">AX</button><button id="status-branch" title="Git changes (F7)" hidden></button><span id="runtime-status">Local</span><span id="notice" role="status">${desktop ? 'Open a folder to begin.' : 'Browser preview — open the desktop app for files and terminal.'}</span><span id="status-ai"></span><span id="cursor-position"></span><span id="render-time" hidden></span><span class="status-keys"><button data-key="F6">F6 Zoom</button><button data-key="F7">F7 Git</button><button data-key="F8">F8 Next AI</button><button data-key="F9">F9 Projects</button><button data-key="F10">F10 Launch AIs</button></span><time id="status-clock"></time></footer>
<dialog id="web-dialog"><h2>Local website preview</h2><p>Start your development server in a terminal, then enter its URL.</p><input id="web-url" aria-label="Local website URL" value="http://localhost:3000" spellcheck="false"><p id="web-error" role="alert"></p><div class="dialog-actions"><button id="web-cancel">Cancel</button><button id="web-open">Open preview</button></div></dialog>
<dialog id="wsl-dialog"><h2>Open a WSL project</h2><label>Distribution <select id="wsl-distro"></select></label><label>Linux folder <input id="wsl-path" value="/home/" placeholder="/home/you/project" spellcheck="false"></label><p>Files, Git and agent processes run inside this distribution.</p><p id="wsl-error" role="alert"></p><div class="dialog-actions"><button id="wsl-cancel">Cancel</button><button id="wsl-open" class="primary">Open project</button></div></dialog>
<dialog id="search-dialog"><input id="search-input" aria-label="Search project" placeholder="Search file contents…"><button id="search-run">Search</button><p id="search-status"></p><div id="search-results"></div></dialog>
<dialog id="file-dialog"><h2 id="file-dialog-title">File operation</h2><input id="file-path-input" aria-label="File path"><p id="file-dialog-error" role="alert"></p><div class="dialog-actions"><button id="file-dialog-cancel">Cancel</button><button id="file-dialog-submit" class="primary">Create</button></div></dialog>
<dialog id="compare-dialog"><h2>Disk version ↔ Your version</h2><div id="compare-editors"></div><div class="dialog-actions"><button id="compare-close">Keep editing</button><button id="compare-reload">Use disk version</button><button id="compare-save">Save my version over disk</button></div><p id="compare-error" role="alert"></p></dialog>
<dialog id="restore-dialog"><h2>Restore your previous workspace?</h2><p id="restore-info"></p><p id="restore-error" role="alert"></p><div class="dialog-actions"><button id="restore-no">Start fresh</button><button id="restore-yes" class="primary">Restore workspace and drafts</button></div></dialog>
<dialog id="media-dialog"><h2 id="media-title"></h2><div id="media-content"></div><div class="dialog-actions"><button id="media-edit">Open in editor</button><button id="media-close">Close</button></div></dialog>
<dialog id="quick-dialog"><input id="quick-input" aria-label="Find file" placeholder="Search file names…" autocomplete="off"><div id="quick-results"></div><p id="quick-status"></p></dialog>
<dialog id="discard-dialog"><h2>Discard unsaved changes?</h2><p id="discard-description"></p><div class="dialog-actions"><button id="discard-yes">Discard</button><button id="discard-no" class="primary">Keep editing</button></div></dialog>
<dialog id="copy-dialog"><h2>Your unsaved version</h2><p>Select and copy this text before reloading.</p><textarea id="copy-text" readonly aria-label="Your unsaved version"></textarea><button id="copy-close">Close</button></dialog>
<dialog id="close-dialog"><h2>Save changes before closing?</h2><p id="close-description"></p><div class="dialog-actions"><button id="close-save" class="primary">Save all</button><button id="close-discard">Discard changes</button><button id="close-cancel">Cancel</button></div></dialog>`;

// Keep infrequent commands in keyboard-accessible dropdowns; preserve stable action IDs.
const topbar=document.querySelector<HTMLElement>('.topbar')!;
function commandMenu(id:string,label:string,actions:string[]) {
 const menu=document.createElement('details');menu.id=id;menu.className='command-menu';
 const summary=document.createElement('summary');summary.id=id+'-toggle';summary.textContent=label;summary.setAttribute('aria-label',label+' menu');
 const list=document.createElement('div');list.className='command-list';
 for(const action of actions)list.append($(action));menu.append(summary,list);
 menu.addEventListener('toggle',()=>{if(menu.open)for(const other of document.querySelectorAll<HTMLDetailsElement>('.command-menu'))if(other!==menu)other.open=false;});
 list.addEventListener('click',e=>{if((e.target as HTMLElement).closest('button:not(:disabled)'))menu.open=false;});
 menu.addEventListener('keydown',e=>{
  if(e.key==='Tab'){menu.open=false;return;}
  if((e.key==='ArrowLeft'||e.key==='ArrowRight')&&menu.parentElement===topbar){e.preventDefault();const menus=[...topbar.querySelectorAll<HTMLDetailsElement>(':scope > .command-menu')];const next=menus[(menus.indexOf(menu)+(e.key==='ArrowRight'?1:-1)+menus.length)%menus.length];menu.open=false;next.open=true;next.querySelector<HTMLElement>('summary')?.focus();return;}
  if(e.key==='Escape'){e.preventDefault();menu.open=false;summary.focus();return;}
  if(!['ArrowDown','ArrowUp','Home','End'].includes(e.key))return;
  e.preventDefault();menu.open=true;const items=[...list.querySelectorAll<HTMLButtonElement>('button:not(:disabled)')];
  const i=items.indexOf(document.activeElement as HTMLButtonElement),next=e.key==='Home'?0:e.key==='End'?items.length-1:e.key==='ArrowDown'?(i+1)%items.length:(i-1+items.length)%items.length;items[next]?.focus();
 });
 return menu;
}
const vimToggle=document.createElement('button');vimToggle.id='vim-mode';vimToggle.textContent='Vim keybindings';vimToggle.setAttribute('aria-pressed','false');topbar.append(vimToggle);
const shortcutButton=document.createElement('button');shortcutButton.id='keyboard-help';shortcutButton.textContent='Keyboard shortcuts';topbar.append(shortcutButton);
for(const [id,label] of [['new-window','New window'],['open-recent','Projects…'],['close-project','Close project'],['launch-choose','Choose AIs to launch…']] as const){const b=document.createElement('button');b.id=id;b.textContent=label;topbar.append(b);}
const fileActionsMenu=commandMenu('file-actions','File',['new-window','open-workspace','open-wsl','open-recent','close-project','new-folder','save-as','reload-file','compare-file','copy-file']);
const viewMenu=commandMenu('view-actions','View',['viewer-only','web-preview-open','toggle-sidebar','toggle-terminal','language-enable','vim-mode','keyboard-help']);
const terminalMenu=commandMenu('terminal-actions','Terminal',['launch-choose','grid-terminal','split-terminal','stack-terminal']);
topbar.append(fileActionsMenu,viewMenu,terminalMenu);
$('split-terminal').textContent='Split side by side';$('stack-terminal').textContent='Split vertically';
$('settings-open').textContent='Settings';$('quick-open').textContent='Go to file…';
document.querySelector('.source-bar')!.insertBefore($('save-file'),$('send-context'));
topbar.replaceChildren(document.querySelector('.app-name')!,fileActionsMenu,viewMenu,terminalMenu,$('workspace-name'),$('quick-open'),$('settings-open'));
document.addEventListener('pointerdown',e=>{for(const menu of document.querySelectorAll<HTMLDetailsElement>('.command-menu'))if(!menu.contains(e.target as Node))menu.open=false;});
const help=document.createElement('dialog');help.id='keyboard-dialog';help.innerHTML='<h2>Keyboard shortcuts</h2><dl class="shortcuts"><dt>Command palette</dt><dd>Ctrl Shift P</dd><dt>Send selection to an AI</dt><dd>Ctrl L</dd><dt>New window / Projects</dt><dd>Ctrl Shift N / F9</dd><dt>Launch AIs / Next AI</dt><dd>F10 / F8</dd><dt>Zoom terminal / Git changes</dt><dd>F6 / F7</dd><dt>Next / previous change in a review</dt><dd>F3 / Shift F3</dd><dt>Go to file / Save</dt><dd>Ctrl P / Ctrl S</dd><dt>Project search</dt><dd>Ctrl Shift F</dd><dt>Explorer / Terminal</dt><dd>Ctrl B / Ctrl J</dd><dt>Vim: insert / normal</dt><dd>i / Escape</dd><dt>Vim: move / word</dt><dd>h j k l / w b</dd><dt>Vim: visual / visual line</dt><dd>v / V</dd><dt>Vim: delete line / undo</dt><dd>dd / u</dd><dt>Vim: search / next</dt><dd>/ / n</dd><dt>Vim: save current file</dt><dd>:w Enter</dd></dl><p>Enable Vim keybindings in View. This is Vim-style editing, not a Neovim runtime or plugin host. Terminal keys belong to the running program, except F6 to F10 and Ctrl Shift P.</p><button id="keyboard-close">Close</button>';document.body.append(help);
$('keyboard-help').onclick=()=>help.showModal();$('keyboard-close').onclick=()=>help.close();

const collapseFolders=document.createElement('button');collapseFolders.id='collapse-folders';collapseFolders.textContent='Collapse all';collapseFolders.title='Collapse folders';document.querySelector('.explorer-actions')!.append(collapseFolders);
collapseFolders.onclick=()=>void explorer.collapse();
$('directory-path').tabIndex=0;$('directory-path').setAttribute('role','button');$('directory-path').title='Show workspace root';
$('directory-path').onclick=()=>{explorerBase='';directory='';void refresh();};
$('directory-path').onkeydown=e=>{if(e.key==='Enter'||e.key===' '){e.preventDefault();$('directory-path').click();}};
function decorateDialog(dialog:HTMLDialogElement){
 if(dialog.dataset.decorated)return;dialog.dataset.decorated='true';
 const heading=dialog.querySelector('h2');if(heading){heading.id ||= dialog.id+'-heading';dialog.setAttribute('aria-labelledby',heading.id);}
 dialog.classList.add('ax-dialog');
 for(const button of dialog.querySelectorAll<HTMLButtonElement>('.dialog-actions button'))button.classList.add('ax-button',button.classList.contains('primary')?'ax-button-primary':'ax-button-secondary');
}
for(const dialog of document.querySelectorAll<HTMLDialogElement>('dialog'))decorateDialog(dialog);
new MutationObserver(records=>{for(const record of records)for(const node of record.addedNodes)if(node instanceof HTMLDialogElement)decorateDialog(node);}).observe(document.body,{childList:true});
let root = '', directory = '', explorerBase = '';
let agents:ReturnType<typeof import('./agents-view').createAgentsView>|undefined;let accountProfiles:import('./settings').Profile[]=[];
const explorer=createExplorer($('file-list'),{list:path=>invoke('list_directory',{path}),open:entry=>void showFile(entry.path,false),menu:(entry,target)=>void fileMenu(entry,target),select:path=>{directory=path;}});
const filePathSuggestions=attachSuggestions($<HTMLInputElement>('file-path-input'),[]);
attachSuggestions($<HTMLInputElement>('web-url'),['http://localhost:3000','http://localhost:5173','http://localhost:8080','http://localhost:4321']);
let mode: 'files' | 'changes' = 'files';
let session: number | null = null;
let starting = false, switching = false, closing = false, closeGuardReady = !desktop, allowUnload = false;
let recoveryUndecided = desktop, closeInFlight = false, wslDisconnected = false, reconnecting = false;
let sourceRequest = 0, listRequest = 0;

let editor: SourceEditor | undefined, editorLoading: Promise<SourceEditor> | undefined;
const saves = new Map<string, Promise<boolean>>();
let preview = false, previewTimer = 0, previewRequest = 0, agentRefreshTimer = 0;
let quickGeneration = 0;
let quickPaths: string[] = [];
const pathKey = (path: string) => path.replaceAll('\\', '/');
function notice(message: unknown, error = false) { $('notice').textContent = String(message); $('notice').classList.toggle('error', error); }
function previewGuard() { if (desktop) return false; notice('Browser preview only. Run the Windows desktop app for workspace and terminal access.'); return true; }
const dirty = () => editor?.tabs().some(tab => tab.dirty) ?? false;
function buttons() {
  $<HTMLButtonElement>('terminal-handoff').disabled=!root;
  const running = session !== null;
  const emptyStart=$<HTMLButtonElement>('empty-start');if(emptyStart)emptyStart.disabled=!root||switching||closing;
  $<HTMLButtonElement>('wsl-reconnect').disabled = switching || closing || saves.size > 0 || languageBusy;
  $<HTMLButtonElement>('start-terminal').disabled = !root || switching || closing || terminals.count() >= appSettings.get().terminal.maxSessions;
  $<HTMLButtonElement>('stop-terminal').disabled = !running;
  $<HTMLSelectElement>('profile').disabled = switching || closing;
  for (const id of ['open-workspace', 'open-folder', 'welcome-open', 'open-wsl']) $<HTMLButtonElement>(id).disabled = switching || closing;
  $<HTMLButtonElement>('close-project').disabled = !root || switching || closing;
  $<HTMLButtonElement>('quick-open').disabled = !root || switching || closing;
  $('session-state').textContent = starting ? 'Starting…' : terminals.active()?.running ? 'Running' : 'Stopped';
  $<HTMLButtonElement>('stop-terminal').disabled = !terminals.active()?.running;
  const tab = editor?.tabs().find(t => t.key === editor?.current());
  $<HTMLButtonElement>('save-file').disabled = !tab?.dirty || !!tab.reason || saves.has(tab.key) || switching || closing;
  $<HTMLButtonElement>('compare-file').disabled = !tab || tab.diff || switching || closing;
  $<HTMLButtonElement>('send-context').disabled = !tab || !running;
  $<HTMLButtonElement>('copy-file').disabled = !tab || switching || closing;
  $<HTMLButtonElement>('save-as').disabled=!tab||!!tab.reason||switching||closing||saves.size>0;
  $<HTMLButtonElement>('reload-file').disabled = !tab || saves.has(tab.key) || switching || closing;
  $<HTMLButtonElement>('viewer-only').disabled = !tab || tab.diff || switching || closing || !/\.(md|markdown|html?|svg|json|csv|txt)$/i.test(tab.path);
  $('preview-file').hidden=!tab||tab.diff||!/\.(md|markdown|html?|svg|json|csv|txt)$/i.test(tab.path);
  $<HTMLButtonElement>('preview-file').disabled = !tab || tab.diff || !/\.(md|markdown|html?|svg|json|csv|txt)$/i.test(tab.path);
}
async function ensureEditor() {
  if (!editorLoading) editorLoading = import('./source-view').then(({ createEditor }) => {
    editor = createEditor($('source'), editorChanged, (line, col) => { $('cursor-position').textContent = `Ln ${line}, Col ${col}`; });
    editor.setVim(!!appSettings.get().editor?.vimMode,()=>void saveFile(),message=>notice(message,true));
    return editor;
  }).catch(e => { editorLoading = undefined; throw e; });
  return editorLoading;
}
function editorChanged() {
  syncLanguageDocuments();
  const tabs = editor?.tabs() ?? []; const active = tabs.find(t => t.key === editor?.current());
  if(active)explorer.setActive(active.path);
  $('editor-tabs').replaceChildren();
  for (const tab of tabs) {
    const holder = document.createElement('div'); holder.className = `editor-tab${tab === active ? ' active' : ''}`;
    const select = document.createElement('button'); select.setAttribute('role', 'tab'); select.setAttribute('aria-selected', String(tab === active));
    select.title = tab.path; select.textContent = `${tab.path.split('/').pop()}${tab.diff ? ' (diff)' : ''}${tab.dirty ? ' ●' : ''}${saves.has(tab.key) ? ' …' : ''}`;
    select.prepend(fileIcon(tab.path));
    select.onclick = () => activateFile(tab.key);
    const close = document.createElement('button'); close.className = 'tab-close'; close.append(uiIcon('close')); close.setAttribute('aria-label', `Close ${tab.path}${tab.diff ? ' diff' : ''}`); close.onclick = () => closeTab(tab.key);
    holder.append(select, close); $('editor-tabs').append(holder);
  }
  $('welcome').hidden = !!active; if (!active) renderWelcome(); $('editor-surface').hidden = !active;
  $('source-title').textContent = active ? `${active.path}${active.diff ? ' · changes against HEAD' : ''}` : 'Editor';
  $('file-mode').textContent = active?.reason || (active ? (active.eol === '\r\n' ? 'CRLF' : 'LF') : '');
  if (!active) $('cursor-position').textContent = '';
  buttons(); schedulePreview(); recovery.schedule(); paintReview();
}
function activateFile(key: string) { sourceRequest++; editor?.activate(key); void reloadActive(true); }
let discardPrompt: Promise<boolean> | undefined;
function confirmDiscard(path: string, action='Discard changes', title='Discard unsaved changes?'): Promise<boolean> {
  if (discardPrompt) return Promise.resolve(false);
  const dialog = $<HTMLDialogElement>('discard-dialog');
  $('discard-description').textContent = path;
  $('discard-yes').textContent=action;dialog.querySelector('h2')!.textContent=title;
  discardPrompt = new Promise<boolean>(resolve => {
    $('discard-yes').onclick = () => dialog.close('discard');
    $('discard-no').onclick = () => dialog.close('keep');
    dialog.addEventListener('close', () => resolve(dialog.returnValue === 'discard'), { once: true });
    dialog.returnValue = 'keep'; dialog.showModal();
  }).finally(() => { discardPrompt = undefined; });
  return discardPrompt;
}
async function closeTab(key = editor?.current()) {
  if (!key || closing || switching) return;
  if (saves.has(key)) { notice('Wait for this file to finish saving.', true); return; }
  const snapshot = editor?.snapshot(key); if (!snapshot) return;
  if (snapshot.dirty && !(await confirmDiscard(snapshot.path))) return;
  if (closing || switching || saves.has(key) || editor?.snapshot(key)?.version !== snapshot.version) return;
  sourceRequest++; editor?.close(key);
}
/** Ask once about everything that leaving this project affects. */
async function leaveProject(next?: string): Promise<'here'|'window'|false> {
  if (agents?.running()) { notice('Pause or stop workflows before leaving this project.', true); return false; }
  if (saves.size) { notice('Wait for files to finish saving.', true); return false; }
  const running = terminals.sessions().filter(t => t.running || t.starting), unsaved = editor?.tabs().filter(t => t.dirty) ?? [];
  if (!root || (!running.length && !unsaved.length)) return 'here';
  const body = document.createElement('ul'); body.className = 'leave-list';
  for (const text of [...running.map(t => `${t.profile.label} will stop`), ...unsaved.map(t => `${t.path} has unsaved changes`)]) { const li = document.createElement('li'); li.textContent = text; body.append(li); }
  return new Promise(resolve => {
    let answer: 'here'|'window'|false = false;
    const stop = async () => { await terminals.dispose(); if (terminals.count()) throw Error('A terminal could not be stopped cleanly. Check it before leaving this project.'); answer = 'here'; };
    const verb = next ? 'open here' : 'close';
    const dialog = createDialog({ id: 'leave-dialog', title: next ? `Open ${projectName(next)}` : `Close ${projectName(root)}?`, description: next ? `${projectName(root)} is still in use. A new window keeps it running.` : 'Your files stay on disk.', body,
      actions: [{ id: 'leave-cancel', label: 'Cancel', cancel: true },
        ...(unsaved.length ? [{ id: 'leave-discard', label: `Discard and ${verb}`, variant: 'danger' as const, run: stop }] : []),
        { id: 'leave-here', label: unsaved.length ? `Save all and ${verb}` : `Stop and ${verb}`, variant: next ? 'secondary' as const : 'primary' as const, run: async () => { if (dirty() && !(await saveAll(true))) throw Error('Some files could not be saved.'); await stop(); } },
        ...(next ? [{ id: 'leave-window', label: 'Open in new window', variant: 'primary' as const, run: () => { answer = 'window'; } }] : [])],
      onClose: () => { dialog.destroy(); resolve(answer); } });
    dialog.open();
  });
}
async function newWindow(path?: string) {
  if (previewGuard()) return;
  try { await invoke('open_window', { path }); notice(path ? `Opening ${projectName(path)} in a new window…` : 'Opening a new window…'); }
  catch (e) { notice(e, true); }
}
function forgetView() {
  directory = ''; explorerBase = ''; explorer.reset(); sourceRequest++; listRequest++; quickGeneration++; quickPaths = []; editor?.clear();
  preview = false; $('preview-pane').hidden = true;
}
let projectsOpened = 0;
async function chooseWorkspace(selected?: string) {
  if (previewGuard() || switching || closing) return;
  if (starting || languageBusy) { notice('Wait for the terminal or language server to finish starting.', true); return; }
  if (launching) { notice('Wait for your AIs to finish opening.', true); return; }
  switching = true; buttons();
  try {
    const chosen = selected ?? await open({ directory: true, multiple: false, title: 'Open folder' });
    if (typeof chosen !== 'string') return;
    // From the question until the switch ends, nothing can be typed that the answer did not cover.
    $('source').inert = true;
    const place = await leaveProject(chosen);
    if (!place) return;
    if (place === 'window') { switching = false; await newWindow(chosen); return true; }
    if(languageClient)await disableLanguage();
    const opened = await invoke<string>('open_workspace', { path: chosen });
    if(root!==opened)agents?.workspaceChanged();
    root = opened; wslDisconnected = false; $('wsl-connection').hidden = true; renderProfiles(appSettings.get()); forgetView(); showProject(); rememberProject(root);
    await refresh(); void startWatch(); recovery.schedule(); void loadAccountProfiles(); projectsOpened++; notice('Folder opened. Select a file to edit.');
    return true;
  } catch (e) { if (selected && recentProjects().some(p => p.path === selected) && /not found|no longer|does not exist|cannot find/i.test(String(e))) forgetProject(selected); notice(e, true); return false; }
  finally { switching = false; $('source').inert = false; buttons(); renderWelcome(); }
}
async function closeProject() {
  if (previewGuard() || !root || switching || closing) return;
  if (starting || languageBusy) { notice('Wait for the terminal or language server to finish starting.', true); return; }
  if (launching) { notice('Wait for your AIs to finish opening.', true); return; }
  switching = true; buttons();
  try {
    $('source').inert = true;
    if (!(await leaveProject())) return;
    if (languageClient) await disableLanguage();
    await invoke('close_workspace');
    // Nothing unsaved is left here, so the next start must not offer this project's old snapshot.
    root = ''; watchGeneration++; watchAvailable = false; wslDisconnected = false; $('wsl-connection').hidden = true;
    agents?.workspaceChanged(); forgetView(); renderProfiles(appSettings.get()); showProject(); $('change-count').textContent = '0'; $('directory-path').textContent = ''; $('status-branch').hidden = true; $('file-list').innerHTML = '<p class="aside-note">No folder open.</p>';
    try { await recovery.discard(); } finally { recovery.enable(); } notice('Project closed.');
  } catch (e) { notice(e, true); }
  finally { switching = false; $('source').inert = false; buttons(); renderWelcome(); }
}
/** Everything outside the editor that names the open project. */
function showProject() {
  const crumb = $('workspace-name'), name = root ? projectName(root) : 'No folder open';
  crumb.replaceChildren(uiIcon('folder')); const strong = document.createElement('strong'); strong.textContent = name; crumb.append(strong);
  if (root) { const place = document.createElement('span'); place.textContent = projectPlace(root); crumb.append(place); }
  crumb.append(uiIcon('down')); crumb.title = root ? `${root}\nSwitch project (F9)` : 'Open a project (F9)';
  $('status-project').textContent = root ? name : 'AX'; $('runtime-status').textContent = root.startsWith('wsl://') ? 'WSL · ' + root.slice(6).split('/')[0] : 'Local';
  if (!root) $('status-branch').hidden = true;
  // The title is cosmetic; it must never interrupt opening a project.
  if (desktop) void Promise.resolve().then(() => getCurrentWindow().setTitle(root ? `${name} — AX` : 'AX')).catch(() => {});
}
// Reopen the same backend while keeping all editor states and optimistic-save baselines.
async function reconnectWsl() {
  if (!root.startsWith('wsl://') || switching || closing || saves.size || languageBusy) return;
  switching = true; reconnecting = true; $('source').inert = true; buttons();
  const previousRoot = root, hadLanguage = !!languageClient;
  try {
    if (languageClient) await disableLanguage(); if(closing)return;
    const opened = await invoke<string>('open_workspace', {path: previousRoot}); if(closing)return;
    if (opened !== previousRoot) throw Error('The workspace path changed. Your buffers are retained; reopen the original folder.');
    wslDisconnected = false; $('wsl-connection').hidden = true;
    await startWatch(); if(closing)return;
    if (hadLanguage) await enableLanguage(); if(closing)return;
    await refresh(); if(closing)return; recovery.schedule(); notice('WSL reconnected. Your unsaved edits are preserved.');
  } catch (e) { notice(e, true); }
  finally { reconnecting = false; switching = false; if(!closing)$('source').inert = false; buttons(); }
}
$('wsl-reconnect').onclick = () => void reconnectWsl();
const connectionReady = desktop ? listen<{root:string;message:string}>('wsl-disconnected', ({payload}) => {
  if (payload.root !== root || closing) return;
  wslDisconnected = true; watchGeneration++; watchAvailable = false;
  $('wsl-connection-message').textContent = `WSL disconnected. Your edits are kept. ${payload.message}`;
  $('wsl-connection').hidden = false; buttons();
}).catch(e => notice(`WSL connection notifications unavailable: ${e}`, true)) : Promise.resolve();
function fileButton(label: string, detail: string, action: () => void, folder = false) {
  const b = document.createElement('button'); b.className = 'file-row'; b.title = label;
  const icon = fileIcon(label, folder);
  const text = document.createElement('span'); text.textContent = label; b.append(icon, text); b.onclick = action; return b;
}
async function refresh() {
  if (!root || wslDisconnected) return;
  const request = ++listRequest; const list = $('file-list');
  try {
    const changes = await invoke<Change[]>('git_changes').catch(e => { notice(e, true); return null; });
    if (request !== listRequest) return;
    $('change-count').textContent = changes ? String(changes.length) : '—';
    latestChanges = changes ?? []; explorer.setChanges(latestChanges); paintReview();
    void invoke<string>('git_branch').then(name => { if (request !== listRequest || typeof name !== 'string') return; const b = $('status-branch'); b.hidden = false; b.replaceChildren(uiIcon('branch'), `${name}${latestChanges.length ? ` · ${latestChanges.length}` : ''}`); }).catch(() => { $('status-branch').hidden = true; });
    $('directory-path').textContent = explorerBase || root.split(/[\\/]/).pop() || root;
    if (mode === 'changes') {
      explorer.cancel();list.removeAttribute('role');list.removeAttribute('aria-label');list.replaceChildren();
      if (!changes) { list.textContent = 'Git unavailable for this folder.'; return; }
      if (!changes.length) { list.textContent = 'Working tree is clean.'; return; }
      for (const c of changes) {const row=document.createElement('div');row.className='change-row';row.dataset.change=c.status.includes('D')?'deleted':c.status==='??'||c.status.startsWith('A')?'added':'modified';row.append(fileButton(c.path,c.status,()=>void showFile(c.path,true)));const action=document.createElement('button');const staged=c.status[0]!==' '&&c.status[0]!=='?';action.textContent=staged?'−':'+';action.title=staged?'Unstage':'Stage';action.onclick=()=>void invoke('git_stage',{path:c.path,staged:!staged,workspaceRoot:root}).then(refresh).catch(e=>notice(e,true));row.append(action);list.append(row);}
    } else {
      list.setAttribute('role','tree');list.setAttribute('aria-label','Workspace files');await explorer.refresh(explorerBase);

    }
  } catch (e) { if (request === listRequest) notice(e, true); }
}
type Change2 = { text: string; original?: string };
/** What each open change tab showed, so Accept and Revert act on exactly that. */
const reviewed = new Map<string, string>();
/** Both sides when possible; the raw patch for files Git cannot show as text. */
async function readChange(path: string): Promise<Change2> {
  try {
    const data = await invoke<{ original: string; current: string; review: string } | null>('git_compare', { path });
    if (data && typeof data.current === 'string') { reviewed.delete(`${data.original}\0${data.current}`); reviewed.set(`${data.original}\0${data.current}`, data.review); while (reviewed.size > 24) reviewed.delete(reviewed.keys().next().value!); }
    if (data && typeof data.current === 'string') return { text: data.current, original: data.original };
  } catch { /* The patch below reports the real problem, if there is one. */ }
  return { text: await invoke<string>('git_diff', { path }) };
}
const reviewId = (text: string) => { const data = editor?.review(); return data && reviewed.get(`${data.original}\0${text}`); };
let latestChanges: Change[] = [];
/** The review bar belongs to change tabs: counts, navigation and a decision for this file. */
function paintReview() {
  const tab = editor?.tabs().find(t => t.key === editor?.current()), bar = $('review-bar');
  bar.hidden = !tab?.diff; if (!tab?.diff) return;
  const data = editor?.review(), change = latestChanges.find(c => c.path === tab.path), at = latestChanges.findIndex(c => c.path === tab.path);
  const stats = $('review-stats'); stats.replaceChildren();
  if (data) for (const [kind, text] of [['add', `+${data.added}`], ['delete', `−${data.removed}`]]) { const e = document.createElement('b'); e.dataset.kind = kind; e.textContent = text; stats.append(e); }
  $('review-position').textContent = !change ? 'No changes left in this file' : `${data ? `${data.changes} ${data.changes === 1 ? 'change' : 'changes'} · ` : ''}file ${at + 1} of ${latestChanges.length}`;
  const staged = !!change && change.status[0] !== ' ' && change.status[0] !== '?' && change.status[1] === ' ';
  $('review-stage').textContent = staged ? 'Accepted ✓' : data ? 'Accept' : 'Stage'; $('review-stage').title = staged ? 'Staged in Git. Click to unstage.' : 'Stage this file in Git';
  $<HTMLButtonElement>('review-stage').disabled = !change || switching; $<HTMLButtonElement>('review-revert').disabled = !change || !data || switching; $('review-revert').title = data ? '' : 'AX can only revert files it can show as text. Use Git in a terminal for this one.';
  $<HTMLButtonElement>('review-open').disabled = !!change?.status.includes('D');
  for (const id of ['review-next', 'review-previous']) $<HTMLButtonElement>(id).disabled = !data?.changes;
}
async function showNextChange(after: string) {
  const at = latestChanges.findIndex(c => c.path === after), rest = latestChanges.filter(c => c.path !== after && (c.status[1] !== ' ' || c.status === '??'));
  const next = rest.find(c => latestChanges.indexOf(c) > at) ?? rest[0];
  if (next) await showFile(next.path, true); else notice('Every change has been reviewed.');
}
$('review-next').onclick = () => editor?.stepChange(1); $('review-previous').onclick = () => editor?.stepChange(-1);
$('review-open').onclick = () => { const tab = editor?.snapshot(); if (tab) void showFile(tab.path, false); };
$('review-stage').onclick = async () => {
  const tab = editor?.snapshot(); if (!tab) return; const accept = $('review-stage').textContent !== 'Accepted ✓';
  try {
    const seen = reviewId(tab.text);
    // Files shown only as a patch are staged as they are; a reviewed file must match what was shown.
    if (accept && editor?.review() && !seen) throw Error('Check this change again before accepting it.');
    await invoke('git_stage', { path: tab.path, staged: accept, workspaceRoot: root, reviewed: accept ? seen : undefined }); await refresh(); if (accept) await showNextChange(tab.path); }
  catch (e) { await reloadActive(true); notice(e, true); }
};
$('review-revert').onclick = async () => {
  const tab = editor?.snapshot(), openedRoot = root; if (!tab) return;
  if (editor?.tabs().some(t => t.path === tab.path && !t.diff && t.dirty)) { notice(`Save or close your open edits to ${tab.path} before reverting it.`, true); return; }
  if (!(await confirmDiscard(`Put ${tab.path} back to the last commit? This removes every uncommitted change in the file, whoever made it. The current version is kept in .lean-ide-trash.`, 'Revert file', 'Revert this file?'))) return;
  if (root !== openedRoot || switching || closing) return;
  try {
    const kept = await invoke<string | null>('git_revert', { workspaceRoot: openedRoot, path: tab.path, expected: reviewId(tab.text) ?? '' });
    languageClient?.filesChanged([tab.path]); await refresh(); editor?.close(tab.key); await reloadActive(true);
    toasts.show({ text: `Reverted ${tab.path}.${kept ? ' The previous version is in .lean-ide-trash.' : ''}`, tone: 'done' }); await showNextChange(tab.path);
  } catch (e) { await reloadActive(true); notice(e, true); }
};
async function showFile(path: string, diff: boolean) {
  if (switching || closing) return;
  if(!diff && /\.(png|jpe?g|gif|webp|ico|pdf)$/i.test(path)){await showMedia(path);return;}
  const request = ++sourceRequest; const openedRoot = root;
  try {
    const existing = editor?.tabs().find(t => t.key === `${diff ? 'diff:' : 'file:'}${pathKey(path)}`);
    if (existing) { layout.toggleTerminalMaximized(false); activateFile(existing.key); return; }
    if ((editor?.tabs().length ?? 0) >= 12) { notice('Close a tab before opening another (12-tab limit).', true); return; }
    const result: { path: string; text: string; original?: string } = diff ? { path: pathKey(path), ...await readChange(path) } : await invoke<{ path: string; text: string }>('read_document', { path });
    if (request !== sourceRequest || root !== openedRoot || switching) return;
    if (!diff && !closeGuardReady) { notice('File editing is waiting for native close protection. Try again.', true); return; }
    const source = await ensureEditor();
    if (request !== sourceRequest || root !== openedRoot || switching) return;
    layout.toggleTerminalMaximized(false);
    source.open(`${diff ? 'diff:' : 'file:'}${pathKey(result.path)}`, result.text, pathKey(result.path), diff, result.original);
    notice(diff ? 'Reviewing changes since the last commit.' : 'File opened.');
  } catch (e) { if (request === sourceRequest) notice(e, true); }
}
function saveWarning(warning:string) {
        const row = document.createElement('div'); const message = document.createElement('span'); message.textContent = warning;
        const dismiss = document.createElement('button'); dismiss.textContent = 'Dismiss';
        dismiss.onclick = () => { row.remove(); $('save-warnings').hidden = !$('save-warnings').childElementCount; };
        row.append(message, dismiss); $('save-warnings').append(row); $('save-warnings').hidden = false;
}
async function saveFile(key = editor?.current(), expectedOverride?: string, leaving = false): Promise<boolean> {
  if (!key || switching && !leaving) return false;
  if (saves.has(key)) return saves.get(key)!;
  const snapshot = editor?.snapshot(key); if (!snapshot || snapshot.reason) return false;
  if (!snapshot.dirty && expectedOverride === undefined) return true;
  const savedRoot = root;
  const task = (async () => {
    try {
      const warning = await invoke<string | null>('save_file', { workspaceRoot: savedRoot, path: snapshot.path, expected: expectedOverride ?? snapshot.expected, text: snapshot.text });
      if (savedRoot === root) editor?.saved(key, snapshot.text, snapshot.doc);
      languageClient?.filesChanged([snapshot.path]);
      notice(warning || `Saved ${snapshot.path}`, !!warning);
      if(warning)saveWarning(warning);
      void refresh(); return true;
    } catch (e) { const message=`Could not save ${snapshot.path}: ${String(e)}`;notice(e, true);saveWarning(message);return false; }
    finally { saves.delete(key); editorChanged(); }
  })();
  saves.set(key, task); editorChanged(); return task;
}
async function saveAll(leaving = false) {
  for (const tab of editor?.tabs() ?? []) if ((tab.dirty || saves.has(tab.key)) && !(await saveFile(tab.key, undefined, leaving))) return false;
  return !dirty();
}
async function reloadActive(automatic = false) {
  if (switching || closing) return;
  const snapshot = editor?.snapshot(); if (!snapshot || saves.has(snapshot.key)) return;
  if (snapshot.dirty && !automatic && !(await confirmDiscard(`Reload ${snapshot.path} from disk? Your unsaved edits will be discarded.`))) return;
  if (switching || closing || saves.has(snapshot.key) || editor?.snapshot(snapshot.key)?.version !== snapshot.version) return;
  const savedRoot = root;
  try {
    const isDiff = snapshot.key.startsWith('diff:');
    const { text, original }: Change2 = isDiff ? await readChange(snapshot.path) : { text: await invoke<string>('read_file', { path: snapshot.path }) };
    if (savedRoot !== root || switching || saves.has(snapshot.key)) return;
    if (automatic && snapshot.dirty) {
      if (text !== snapshot.expected) notice(`${snapshot.path} changed on disk. Your edits are kept; use Copy my version before Reload.`, true);
      return;
    }
    if (text === snapshot.expected && !snapshot.dirty && (!isDiff || original === editor?.review()?.original)) return;
    if (editor?.reload(snapshot.key, text, snapshot.version, original)) notice(`Reloaded ${snapshot.path}`);
    else if (!automatic) notice('File changed while reload was pending; your edits were kept.', true);
  } catch (e) { if (savedRoot === root && editor?.current() === snapshot.key) notice(`Cannot reload ${snapshot.path}; it may have been deleted or become unavailable. Your buffer is kept. ${e}`, true); }
}
function schedulePreview() {
  clearTimeout(previewTimer); previewRequest++;
  const tab = editor?.tabs().find(t => t.key === editor?.current());
  const available = tab && !tab.diff && /\.(md|markdown|html?|svg|json|csv|txt)$/i.test(tab.path);
  $('preview-pane').hidden = !preview || !available;
  $('preview-file').classList.toggle('selected', preview && !!available);
  if (!preview || !available) return;
  const request = previewRequest;
  previewTimer = window.setTimeout(async () => {
    const data = editor?.snapshot(); if (!data) return;
    try {
      const { renderPreview } = await import('./preview');
      if (request === previewRequest) renderPreview($<HTMLIFrameElement>('preview-frame'), data.path, data.text);
    } catch (e) { if (request === previewRequest) notice(e, true); }
  }, 250);
}
function renderQuickResults() {
  const query = $<HTMLInputElement>('quick-input').value.toLowerCase(); $('quick-results').replaceChildren();
  const paths = quickPaths.filter(p => p.toLowerCase().includes(query)).slice(0, 60);
  for (const path of paths) $('quick-results').append(fileButton(path, '', () => { $<HTMLDialogElement>('quick-dialog').close(); quickGeneration++; void showFile(path, false); }));
}
async function quickOpen() {
  if (previewGuard() || !root || switching || closing) return;
  const dialog = $<HTMLDialogElement>('quick-dialog'); if (!dialog.open) dialog.showModal();
  $<HTMLInputElement>('quick-input').value = ''; $<HTMLInputElement>('quick-input').focus();
  quickPaths = []; const scan = ++quickGeneration; const folders = ['']; let visited = 0;
  $('quick-status').textContent = 'Loading file names…'; renderQuickResults();
  try {
    while (folders.length && visited < 200 && quickPaths.length < 5000 && scan === quickGeneration && dialog.open) {
      const folder = folders.shift()!; visited++;
      const data = await invoke<{ entries: Entry[]; truncated: boolean }>('list_directory', { path: folder });
      if (scan !== quickGeneration || !dialog.open) return;
      for (const entry of data.entries) {
        if (entry.directory) { if (folders.length < 500) folders.push(entry.path); }
        else quickPaths.push(pathKey(entry.path));
      }
      renderQuickResults();
    }
    if (scan === quickGeneration) $('quick-status').textContent = `${quickPaths.length} files${folders.length ? ' · scan limit reached' : ''} · Enter opens the first match · Esc closes`;
  } catch (e) { if (scan === quickGeneration) $('quick-status').textContent = String(e); }
}
let lastAgentRefresh = 0;
function availableProfiles(value:ReturnType<typeof appSettings.get>){
 value={...value,terminal:{...value.terminal,profiles:[...value.terminal.profiles,...accountProfiles]}};
 if(!root.startsWith('wsl://'))return value.terminal.profiles.filter(p=>p.command!=='shell');
 const profiles=value.terminal.profiles.filter(p=>!['powershell','cmd'].includes(p.command));
 if(!profiles.some(p=>p.command==='shell'))profiles.unshift({id:'shell',label:'Linux shell',command:'shell',args:[]});
 return profiles;
}
function renderProfiles(value:import('./settings').Settings){
 const profile=$<HTMLSelectElement>('profile'),old=profile.value;profile.replaceChildren();
 const choices=availableProfiles(value);
 for(const p of choices){const option=document.createElement('option');option.value=p.id;option.textContent=p.label;profile.append(option);}
 if(choices.some(p=>p.id===old))profile.value=old;
}
const appSettings = createSettings(value=>{
 renderProfiles(value);const enabled=!!value.editor?.vimMode;
 editor?.setVim(enabled,()=>void saveFile(),message=>notice(message,true));$('vim-mode').setAttribute('aria-pressed',String(enabled));
 $('vim-mode').textContent=enabled?'Vim keybindings ✓':'Vim keybindings';
},notice);
$('vim-mode').onclick=()=>void appSettings.setVimMode(!appSettings.get().editor?.vimMode).catch(e=>notice(e,true));
let continuity:ReturnType<typeof createTerminalContinuity>|undefined;
const terminals=createTerminals($('terminal'),$('terminal-tabs'),{
  workspace:()=>root,checkpoint:(item,text)=>continuity?.capture(item,text),
  gridOpened:()=>layout.makeGridRoom(),notice,status:(item,previous)=>aiStatusChanged(item,previous),confirm:message=>confirmDiscard(message,'Continue','Confirm terminal action'),openFile:(path,line)=>{const clean=path.replaceAll('\\','/');const prefix=(root.startsWith('wsl://')?root.slice(root.indexOf('/',6)):root.replace(/^\\\\\?\\/,'')).replaceAll('\\','/');const relative=clean.startsWith(prefix+'/')?clean.slice(prefix.length+1):clean;void showFile(relative,false).then(()=>{if(editor?.snapshot()?.path===relative)editor.goTo(line??1);});},
  changed:()=>{continuity?.changed();const item=terminals.active();session=terminals.anyRunning()?item?.id??-1:null;starting=!!item?.starting;$('terminal-empty').hidden=terminals.count()>0;$('session-detail').textContent=`${terminals.count()} terminal tabs`;buttons();},
  activity:()=>{if(watchAvailable||!root)return;const now=Date.now();clearTimeout(agentRefreshTimer);const refreshNow=()=>{lastAgentRefresh=Date.now();void reloadActive(true);void refresh();};if(now-lastAgentRefresh>3000)refreshNow();else agentRefreshTimer=window.setTimeout(refreshNow,750);},
},appSettings.get);
const recovery=createRecovery(()=>root?{version:1,root,active:editor?.current()??'',tabs:editor?.recovery()??[]}:undefined,notice);
function fitTerminal(){
 terminals.fit();
 const button=$('maximize-terminals'),maximized=$('terminal-panel').parentElement!.classList.contains('terminal-maximized');
 button.setAttribute('aria-pressed',String(maximized));
 button.setAttribute('aria-label',maximized?'Restore terminal layout':'Maximize terminals');
 button.title=maximized?'Restore terminal layout':'Maximize terminals';
}
function queueResize(){terminals.fit();}
async function start(){if(previewGuard()||!root||switching||closing)return;const profile=availableProfiles(appSettings.get()).find(p=>p.id===$<HTMLSelectElement>('profile').value);if(profile)await terminals.spawn(profile);}
async function stop(){await terminals.stop();}
const layout = initLayout({ container: $('layout'), sidebar: $('sidebar'), sidebarHandle: $('sidebar-resize'), terminal: $('terminal-panel'), terminalHandle: $('terminal-resize'), onResize: fitTerminal, onResizeEnd: queueResize });
continuity=createTerminalContinuity(terminals,$<HTMLButtonElement>('terminal-handoff'),$<HTMLButtonElement>('insert-handoff'),{
 workspace:()=>root,ready:()=>!!root&&!switching&&!closing&&!dirty()&&!saves.size&&!wslDisconnected,
 profiles:async()=>{await loadAccountProfiles();return availableProfiles(appSettings.get());},
 context:()=>`Open editor files: ${(editor?.tabs()??[]).map(t=>t.path).join(', ')||'none'}.`,notice,
 confirm:message=>confirmDiscard(message,'Continue','Terminal handoff')
});


for (const id of ['open-workspace', 'open-folder']) $(id).onclick = () => void chooseWorkspace();
$('web-preview-open').onclick=()=>{if(previewGuard())return;$('web-error').textContent='';$<HTMLDialogElement>('web-dialog').showModal();};
$('web-cancel').onclick=()=>$<HTMLDialogElement>('web-dialog').close();
$('web-open').onclick=async()=>{try{await invoke('open_local_preview',{url:$<HTMLInputElement>('web-url').value.trim()});$<HTMLDialogElement>('web-dialog').close();}catch(e){$('web-error').textContent=String(e);}};
$('open-wsl').onclick=async()=>{
 if(previewGuard()||switching||closing)return;
 const dialog=$<HTMLDialogElement>('wsl-dialog');$('wsl-error').textContent='Loading distributions…';
 $<HTMLButtonElement>('wsl-open').disabled=true;dialog.showModal();
 try{const names=await invoke<string[]>('list_wsl_distributions');const select=$<HTMLSelectElement>('wsl-distro');select.replaceChildren();for(const name of names){const option=document.createElement('option');option.value=option.textContent=name;select.append(option);}const last=[root,...recentProjects().map(p=>p.path)].map(p=>/^wsl:\/\/([^/]+)/.exec(p)?.[1]).find(name=>name&&names.includes(name));if(last)select.value=last;$('wsl-error').textContent=names.length?'':'No WSL distributions are installed.';$<HTMLButtonElement>('wsl-open').disabled=!names.length;}
 catch(e){$('wsl-error').textContent=String(e);}
};
$('wsl-cancel').onclick=()=>$<HTMLDialogElement>('wsl-dialog').close();
$('wsl-open').onclick=async()=>{
 const distro=$<HTMLSelectElement>('wsl-distro').value,path=$<HTMLInputElement>('wsl-path').value.trim();
 if(!distro||!path.startsWith('/')){$('wsl-error').textContent='Enter an absolute Linux folder, such as /home/you/project.';return;}
 $<HTMLButtonElement>('wsl-open').disabled=true;
 try{const target=`wsl://${distro}${path}`;if(root&&(terminals.anyRunning()||dirty())){$<HTMLDialogElement>('wsl-dialog').close();await chooseWorkspace(target);}else if(await chooseWorkspace(target))$<HTMLDialogElement>('wsl-dialog').close();else $('wsl-error').textContent=$('notice').textContent;}
 finally{$<HTMLButtonElement>('wsl-open').disabled=false;}
};
$('welcome-open').onclick = () => void (root ? quickOpen() : chooseWorkspace());
$('copy-file').onclick = () => { const snapshot = editor?.snapshot(); if (!snapshot) return; $<HTMLTextAreaElement>('copy-text').value = snapshot.text; $<HTMLDialogElement>('copy-dialog').showModal(); $<HTMLTextAreaElement>('copy-text').select(); };
$('copy-close').onclick = () => $<HTMLDialogElement>('copy-dialog').close();
$('save-as').onclick=()=>void fileOperation('saveas',editor?.snapshot()?.path??'');
$('save-file').onclick = () => void saveFile(); $('reload-file').onclick = () => void reloadActive();
$('settings-open').onclick=()=>void appSettings.open();
$('maximize-terminals').onclick=()=>{
 const maximized=layout.toggleTerminalMaximized();
 const button=$('maximize-terminals');
 button.setAttribute('aria-pressed',String(maximized));
 button.setAttribute('aria-label',maximized?'Restore terminal layout':'Maximize terminals');
 button.title=maximized?'Restore terminal layout':'Maximize terminals';
 terminals.active()?.term?.focus();
};
$('grid-terminal').onclick=()=>{layout.toggleTerminal(true);terminals.toggleSplit('grid');};
$('split-terminal').onclick=()=>terminals.toggleSplit('columns');
$('stack-terminal').onclick=()=>terminals.toggleSplit('rows');
$('send-context').onclick=()=>{const tab=editor?.snapshot();if(tab)void terminals.send(`${tab.path}\n${editor?.selection()||tab.text}`);};
$('viewer-only').onclick=()=>{const snapshot=editor?.snapshot();if(snapshot)void showViewer(snapshot.path,snapshot.text,snapshot.dirty);};
$('preview-file').onclick = () => { preview = !preview; schedulePreview(); };
$('quick-open').onclick = () => void quickOpen();
$('toggle-sidebar').onclick = () => layout.toggleSidebar(); $('toggle-terminal').onclick = () => layout.toggleTerminal(); $('hide-terminal').onclick = () => layout.toggleTerminal(false);
$('start-terminal').onclick = () => { layout.toggleTerminal(true); void start(); }; $('stop-terminal').onclick = () => void stop();
$('refresh').onclick = () => { void refresh(); void reloadActive(true); };
for (const tab of ['files', 'changes'] as const) $(`${tab}-tab`).onclick = () => { mode = tab; $('files-tab').classList.toggle('selected', mode === 'files'); $('changes-tab').classList.toggle('selected', mode === 'changes'); void refresh(); };
$('quick-input').oninput = renderQuickResults;
$('quick-input').onkeydown = event => { if (event.key === 'Enter') { event.preventDefault(); $('quick-results').querySelector<HTMLButtonElement>('button')?.click(); } };
$<HTMLDialogElement>('quick-dialog').addEventListener('close', () => quickGeneration++);
$('source').addEventListener('focusin', event => { if ((event.relatedTarget as HTMLElement | null)?.closest('#terminal')) void reloadActive(true); });
window.addEventListener('focus', () => void reloadActive(true));
window.addEventListener('beforeunload', event => { if (!allowUnload && (dirty() || saves.size)) { event.preventDefault(); event.returnValue = ''; } });
window.addEventListener('keydown', event => {
  if (document.querySelector('dialog[open]')) return;
  // These work everywhere, including inside a terminal, like tmux bindings.
  if (!event.isComposing && !event.altKey) {
    const plain = !event.ctrlKey && !event.metaKey && !event.shiftKey, combo = (event.ctrlKey || event.metaKey) && event.shiftKey ? event.key.toLowerCase() : '';
    const run = plain ? functionKeys[event.key] : combo === 'p' ? () => palette.open() : combo === 'n' ? () => void newWindow() : undefined;
    if (run) { event.preventDefault(); event.stopImmediatePropagation(); if (!event.repeat) run(); return; }
    if (event.key === 'F3' && !event.ctrlKey && !event.metaKey && !$('review-bar').hidden) { event.preventDefault(); event.stopImmediatePropagation(); editor?.stepChange(event.shiftKey ? -1 : 1); return; }
  }
  const inTerminal = !!(event.target as HTMLElement)?.closest('#terminal');
  if (inTerminal) return; // Preserve agent/shell keybindings.
  const mod = event.ctrlKey || event.metaKey; const key = event.key.toLowerCase();
  const vimEditor=appSettings.get().editor?.vimMode && !!(event.target as HTMLElement).closest('#source');
  if (event.key === 'F5' || (mod && key === 'r')) {
    if(vimEditor && key==='r' && !event.shiftKey && !event.altKey)return; // Let Vim redo handle plain Ctrl+R, never the browser.
    event.preventDefault();event.stopPropagation();notice('Use Refresh or Reload to update files without restarting your session.');return;
  }
  if(vimEditor && mod && !['s','p','j','l'].includes(key) && !(key==='f'&&event.shiftKey))return;
  if (!mod || event.altKey) return;
  if(key==='f' && event.shiftKey){event.preventDefault();openSearch();return;}
  const actions: Record<string, () => void> = { s: () => { void (event.shiftKey ? saveAll() : saveFile()); }, p: () => { void quickOpen(); }, b: () => { layout.toggleSidebar(); }, j: () => { layout.toggleTerminal(); }, w: () => closeTab(), l: () => void sendSelection() };
  if (actions[key]) { event.preventDefault(); actions[key](); }
}, true);
// Run after CodeMirror so plain Ctrl+R can redo; still cancel any browser reload it leaves unhandled.
window.addEventListener('keydown',event=>{if(event.key==='F5'||((event.ctrlKey||event.metaKey)&&event.key.toLowerCase()==='r'))event.preventDefault();});
let closePrompt: Promise<boolean> | undefined;
let discardOnClose=false;
async function confirmClose(): Promise<boolean> {
  if (closePrompt) return closePrompt;
  closePrompt = (async () => {
    if ((switching && !reconnecting) || saves.size) { notice('Wait for pending file operations before closing.', true); return false; }
    if (!dirty() && session === null && !agents?.running()) return true;
    for (const modal of document.querySelectorAll<HTMLDialogElement>('dialog[open]')) modal.close('cancel');
    const dialog = $<HTMLDialogElement>('close-dialog');
    const keep = dirty() && (reconnecting || wslDisconnected);
    $('close-description').textContent = (session !== null || agents?.running() ? 'Closing will stop running terminals and interrupt agent workflows. ' : '') + (editor?.tabs().filter(t => t.dirty).map(t => t.path) ?? []).join(', ');
    const choice = await new Promise<string>(resolve => {
      for (const action of ['save', 'discard', 'cancel']) $(`close-${action}`).onclick = () => dialog.close(action);
      dialog.addEventListener('close', () => resolve(dialog.returnValue), { once: true });
      dialog.querySelector('h2')!.textContent = dirty() ? 'Save changes before closing?' : 'Stop the running session and close?';
      $('close-save').textContent = keep ? 'Keep drafts and close' : dirty() ? 'Save all and close' : 'Stop and close';
      $('close-discard').hidden = !dirty();
      dialog.returnValue = 'cancel'; dialog.showModal();
    });
    if (choice === 'cancel' || !choice) return false;
    closing = true; $('source').inert = true; buttons();
    discardOnClose=choice==='discard';
    const okay = choice === 'discard' || keep || await saveAll();
    if (!okay) { closing = false; $('source').inert = false; buttons(); }
    return okay;
  })().finally(() => { closePrompt = undefined; });
  return closePrompt;
}
if (desktop) {
  try {
    const appWindow = getCurrentWindow();
    void appWindow.onCloseRequested(async event => {
      event.preventDefault();
      if (closeInFlight) return;
      closeInFlight = true;
      try {
      if (recoveryUndecided || await confirmClose()) {
        closing = true; $('source').inert = true; buttons();
        try {
          if (!recoveryUndecided) {
            // A failed recovery store must not trap a user who saved or explicitly discarded.
            if (discardOnClose) await recovery.discard().catch(e => notice(`Draft cleanup failed: ${e}`, true));
            else await recovery.flush().catch(e => { if (dirty()) throw e; notice(`Draft recovery failed: ${e}`, true); });
          }
          recovery.suspend(); allowUnload = true; await appWindow.destroy();
        }
        catch(e) { allowUnload = false; discardOnClose=false; if(!recoveryUndecided)recovery.enable(); recovery.schedule(); closing = false; $('source').inert = false; buttons(); notice(e, true); }
      }
      } finally { closeInFlight = false; }
    }).then(() => { closeGuardReady = true; }).catch(e => notice(`Close protection unavailable: ${e}`, true));
  } catch (e) { notice(`Close protection unavailable: ${e}`, true); }
}

let watchGeneration=0;
let watchAvailable=false;
async function startWatch() {
  const generation = ++watchGeneration;
  watchAvailable=false;
  const watchedRoot = root;
  const output = new Channel<{root: string; paths: string[]}>();
  const paths = new Set<string>();
  let unknown = false, timer = 0, deadline = 0;
  const deliver = () => {
    clearTimeout(timer); clearTimeout(deadline); timer = deadline = 0;
    if (generation !== watchGeneration || root !== watchedRoot || wslDisconnected || closing) return;
    const batch = [...paths]; paths.clear();
    const restart = unknown; unknown = false;
    if (restart) void restartLanguage();
    else languageClient?.filesChanged(batch);
    void refresh(); void reloadActive(true);
  };
  output.onmessage = event => {
    if (generation !== watchGeneration || event.root !== watchedRoot || root !== watchedRoot) return;
    if (!event.paths.length) unknown = true;
    for (const path of event.paths) paths.add(path);
    if (paths.size > 2000) { paths.clear(); unknown = true; }
    clearTimeout(timer); timer = window.setTimeout(deliver, 150);
    if (!deadline) deadline = window.setTimeout(deliver, 750);
  };
  try { await invoke('watch_workspace', {changed: output});if(generation===watchGeneration)watchAvailable=true; }
  catch (e) { notice(`File watching unavailable: ${e}`, true); }
}
function openSearch(){if(!root)return;$<HTMLDialogElement>('search-dialog').showModal();$<HTMLInputElement>('search-input').focus();}
let searchRequest=0;
async function searchWorkspace(){const query=$<HTMLInputElement>('search-input').value;if(!query.trim())return;const generation=++searchRequest,workspaceRoot=root;$('search-status').textContent='Searching…';try{const data=await invoke<{matches:{path:string;line:number;column:number;text:string}[];truncated:boolean}>('search_workspace',{query,workspaceRoot});if(generation!==searchRequest||root!==workspaceRoot)return;$('search-results').replaceChildren();for(const result of data.matches){const row=fileButton(`${result.path}:${result.line}  ${result.text}`,'',()=>{$<HTMLDialogElement>('search-dialog').close();void showFile(result.path,false).then(()=>{if(editor?.snapshot()?.path===result.path)editor.goTo(result.line,result.column);});});$('search-results').append(row);}$('search-status').textContent=`${data.matches.length} matches${data.truncated?' · results limited':''}`;}catch(e){$('search-status').textContent=String(e);}}
$('search-workspace').onclick=openSearch;$('search-run').onclick=()=>void searchWorkspace();$('search-input').onkeydown=e=>{if(e.key==='Enter')void searchWorkspace();};
function closeAffectedTabs(path:string){
  const prefix=pathKey(path);
  for(const tab of editor?.tabs()??[])if(tab.path===prefix||tab.path.startsWith(prefix+'/'))editor?.close(tab.key);
}
async function fileOperation(kind:'file'|'folder'|'rename'|'saveas',from=''){
 if(!root||switching||closing)return;const openedRoot=root;
 const draft=kind==='saveas'?editor?.snapshot():undefined;
 if(kind==='saveas'&&(!draft||draft.reason||saves.size))return;
 if(kind==='rename'&&(dirty()||saves.size)){notice('Save or close modified files before renaming.',true);return;}
 const dialog=$<HTMLDialogElement>('file-dialog');let busy=false;const createdCopies=new Set<string>();
 const preventCancel=(e:Event)=>{if(busy)e.preventDefault();};dialog.addEventListener('cancel',preventCancel);
 dialog.addEventListener('close',()=>dialog.removeEventListener('cancel',preventCancel),{once:true});
 $('file-dialog-title').textContent=kind==='saveas'?'Save a copy':kind==='rename'?'Rename or move':'Create '+kind;
 $('file-dialog-submit').textContent=kind==='saveas'?'Save copy':kind==='rename'?'Rename':'Create';$('file-dialog-error').textContent='';
 $<HTMLInputElement>('file-path-input').value=from|| (directory?directory+'/':'');
 $('file-dialog-cancel').onclick=()=>{if(!busy)dialog.close();};
 $('file-dialog-submit').onclick=async()=>{
  if(busy||switching||closing||root!==openedRoot)return;
  if(kind==='rename'&&(dirty()||saves.size)){$('file-dialog-error').textContent='Save or close modified files before renaming.';return;}
  const path=$<HTMLInputElement>('file-path-input').value.trim();busy=true;switching=true;$('source').inert=true;buttons();
  $<HTMLButtonElement>('file-dialog-submit').disabled=true;
  try{
   if(kind==='rename'){await invoke('rename_entry',{workspaceRoot:openedRoot,from,to:path});languageClient?.filesChanged([from,path]);closeAffectedTabs(from);}
   else {
    if(!draft||!createdCopies.has(path)){await invoke('create_entry',{workspaceRoot:openedRoot,path,directory:kind==='folder'});if(draft)createdCopies.add(path);}
    if(draft){const warning=await invoke<string|null>('save_file',{workspaceRoot:openedRoot,path,expected:'',text:draft.text});if(warning)saveWarning(warning);if(editor?.snapshot(draft.key)?.version===draft.version)editor.close(draft.key);}
    languageClient?.filesChanged([path]);
   }
   dialog.close();await refresh();switching=false;
   if(kind==='file'||kind==='saveas')await showFile(path,false);
   notice(kind==='saveas'?`Saved ${path}`:kind==='rename'?`Renamed to ${path}`:`Created ${path}`);
  }catch(e){$('file-dialog-error').textContent=String(e);}
  finally{busy=false;switching=false;$('source').inert=false;$<HTMLButtonElement>('file-dialog-submit').disabled=false;buttons();}
 };
 filePathSuggestions.update([...quickPaths,...explorer.paths()]);dialog.showModal();$<HTMLInputElement>('file-path-input').focus();
}
$('new-file').onclick=()=>void fileOperation('file');$('new-folder').onclick=()=>void fileOperation('folder');
const menu=document.createElement('dialog');menu.id='file-menu';menu.setAttribute('role','menu');menu.setAttribute('aria-labelledby','file-menu-name');menu.innerHTML='<h2 id="file-menu-name"></h2><button id="folder-expand">Expand folder</button><button id="folder-focus">Focus this folder</button><button id="folder-root">Open as workspace…</button><button id="entry-open">Open in editor</button><button id="file-viewer">Open viewer</button><button id="file-rename">Rename / move…</button><button id="file-trash">Move to workspace Trash…</button><button id="file-menu-close">Cancel</button>';document.body.append(menu);
async function fileMenu(entry:Entry,target?:HTMLElement){
 if(switching||closing)return;const openedRoot=root;
 for(const button of menu.querySelectorAll('button'))button.setAttribute('role','menuitem');
 $('file-menu-name').textContent=entry.path;
 for(const id of ['folder-expand','folder-focus','folder-root'])$(id).hidden=!entry.directory;
 $('entry-open').hidden=entry.directory;
 $('entry-open').onclick=()=>{menu.close();void showFile(entry.path,false);};
 $('folder-expand').textContent=explorer.expanded(entry.path)?'Collapse folder':'Expand folder';
 $('folder-expand').onclick=()=>{menu.close();void explorer.toggle(entry.path);};
 $('folder-focus').onclick=()=>{menu.close();explorerBase=entry.path;directory=entry.path;void refresh();};
 $('folder-root').onclick=()=>{menu.close();const separator=root.startsWith('wsl://')||root.startsWith('/')?'/':'\\';void chooseWorkspace(root.replace(/[\\/]+$/,'')+separator+entry.path.replaceAll('/',separator));};

 $('file-viewer').hidden=entry.directory||!/\.(md|markdown|html?|svg|json|csv|txt|png|jpe?g|gif|webp|ico|pdf)$/i.test(entry.path);
 $('file-viewer').onclick=()=>{menu.close();void showViewer(entry.path);};$('file-menu-close').onclick=()=>menu.close();
 $('file-rename').onclick=()=>{menu.close();void fileOperation('rename',entry.path);};
 $('file-trash').onclick=async()=>{
  menu.close();
  if(dirty()||saves.size){notice('Save or close modified files before moving files to Trash.',true);return;}
  if(!(await confirmDiscard(`Move ${entry.path} to .lean-ide-trash? It will be retained there for recovery.`,'Move to Trash','Move file to workspace Trash?')))return;
  if(root!==openedRoot||switching||closing||dirty()||saves.size)return;
  switching=true;$('source').inert=true;buttons();
  try{const path=await invoke<string>('trash_entry',{workspaceRoot:openedRoot,path:entry.path});languageClient?.filesChanged([entry.path]);closeAffectedTabs(entry.path);await refresh();notice(`Moved to workspace Trash: ${path}`);}
  catch(e){notice(e,true);}
  finally{switching=false;$('source').inert=false;buttons();}
 };
 menu.showModal();
 if(target){const rect=target.getBoundingClientRect();menu.style.margin='0';menu.style.left=Math.max(8,Math.min(rect.left,innerWidth-280))+'px';menu.style.top=Math.max(8,Math.min(rect.bottom+4,innerHeight-menu.offsetHeight-8))+'px';}
 menu.querySelector<HTMLButtonElement>('button:not([hidden])')?.focus();
}
menu.addEventListener('click',e=>{if(e.target===menu){const r=menu.getBoundingClientRect();if(e.clientX<r.left||e.clientX>r.right||e.clientY<r.top||e.clientY>r.bottom)menu.close();}});
menu.addEventListener('keydown',e=>{if(!['ArrowDown','ArrowUp','Home','End'].includes(e.key))return;e.preventDefault();const items=[...menu.querySelectorAll<HTMLButtonElement>('button:not([hidden]):not(:disabled)')];const index=items.indexOf(document.activeElement as HTMLButtonElement);items[e.key==='Home'?0:e.key==='End'?items.length-1:(index+(e.key==='ArrowDown'?1:-1)+items.length)%items.length]?.focus();});

let comparison:{destroy:()=>void}|undefined;
$('compare-close').onclick=()=>{$<HTMLDialogElement>('compare-dialog').close();comparison?.destroy();comparison=undefined;};
$('compare-file').onclick=async()=>{const mine=editor?.snapshot();if(!mine||mine.reason)return;const workspaceRoot=root;try{const disk=await invoke<string>('read_file',{path:mine.path});if(root!==workspaceRoot)return;comparison?.destroy();$('compare-editors').replaceChildren();const {renderCompare}=await import('./compare');comparison=renderCompare($('compare-editors'),disk,mine.text);$('compare-error').textContent='';const dialog=$<HTMLDialogElement>('compare-dialog');
 const current=()=>root===workspaceRoot&&editor?.snapshot(mine.key)?.version===mine.version&&!saves.has(mine.key);
 $('compare-reload').onclick=()=>{if(!current()){$('compare-error').textContent='The buffer changed. Reopen comparison.';return;}editor?.reload(mine.key,disk,mine.version);dialog.close();};
 $('compare-save').onclick=async()=>{if(!current()){$('compare-error').textContent='The buffer changed. Reopen comparison.';return;}if(await saveFile(mine.key,disk))dialog.close();else $('compare-error').textContent=$('notice').textContent;};
 dialog.addEventListener('close',()=>{comparison?.destroy();comparison=undefined;},{once:true});dialog.showModal();}catch(e){notice(e,true);}};
let mediaUrl='',mediaGeneration=0,viewedDocument='';
let pdfViewer:{destroy:()=>void}|undefined;
async function showViewer(path:string,draft?:string,dirty=false){
 if(switching||closing)return;
 if(/\.(png|jpe?g|gif|webp|ico|pdf)$/i.test(path)){await showMedia(path);return;}
 const buffer=editor?.snapshot('file:'+pathKey(path));
 if(draft===undefined&&buffer?.dirty){draft=buffer.text;dirty=true;}
 const own=++mediaGeneration,openedRoot=root;
 try{
  const text=draft??await invoke<string>('read_file',{path});
  const {renderPreview}=await import('./preview');
  if(own!==mediaGeneration||root!==openedRoot)return;
  pdfViewer?.destroy();pdfViewer=undefined;if(mediaUrl)URL.revokeObjectURL(mediaUrl);mediaUrl='';
  viewedDocument=path;$('media-edit').hidden=false;$('media-title').textContent=path+(dirty?' · unsaved version':'');
  const frame=document.createElement('iframe');frame.id='viewer-frame';frame.title=`Preview of ${path}`;frame.setAttribute('sandbox','');
  $('media-content').replaceChildren(frame);renderPreview(frame,path,text);
  const dialog=$<HTMLDialogElement>('media-dialog');if(!dialog.open)dialog.showModal();$('media-close').focus();
 }catch(e){notice(e,true);}
}
async function showMedia(path:string){
 const own=++mediaGeneration,openedRoot=root;
 try{
  const data=await invoke<{mime:string;bytes:number[]}>('read_image',{path});
  if(own!==mediaGeneration||root!==openedRoot)return;
  pdfViewer?.destroy();pdfViewer=undefined;
  if(mediaUrl)URL.revokeObjectURL(mediaUrl);mediaUrl='';
  viewedDocument='';$('media-edit').hidden=true;$('media-content').replaceChildren();$('media-title').textContent=path;
  const dialog=$<HTMLDialogElement>('media-dialog');if(!dialog.open)dialog.showModal();$('media-close').focus();
  if(data.mime==='application/pdf'){
   const {renderPdf}=await import('./pdf-view');if(own!==mediaGeneration)return;
   const viewer=await renderPdf($('media-content'),new Uint8Array(data.bytes),notice);
   if(own!==mediaGeneration)viewer.destroy();else pdfViewer=viewer;
  }else{
   mediaUrl=URL.createObjectURL(new Blob([new Uint8Array(data.bytes)],{type:data.mime}));
   const img=document.createElement('img');img.src=mediaUrl;img.alt=path;$('media-content').append(img);
  }
 }catch(e){notice(e,true);}
}
$('media-edit').onclick=()=>{const path=viewedDocument;$<HTMLDialogElement>('media-dialog').close();if(path)void showFile(path,false);};
$('media-close').onclick=()=>$<HTMLDialogElement>('media-dialog').close();
$('media-dialog').addEventListener('close',()=>{mediaGeneration++;viewedDocument='';pdfViewer?.destroy();pdfViewer=undefined;if(mediaUrl)URL.revokeObjectURL(mediaUrl);mediaUrl='';$('media-content').replaceChildren();});
let languageClient: Awaited<ReturnType<typeof import('./language').createLanguage>> | undefined;
let languageBusy = false, languageRestartPending=false;
function syncLanguageDocuments() {
  if (!languageClient || !editor) return;
  languageClient.syncDocuments(editor.tabs().filter(tab => tab.dirty && !tab.diff)
    .map(tab => ({path: tab.path, doc: editor!.snapshot(tab.key)!.doc})));
}
async function enableLanguage() {
  const {createLanguage} = await import('./language');
  const languageRoot=root.startsWith('wsl://')?root.slice(root.indexOf('/',6)):root;
  languageClient = await createLanguage(languageRoot, message => notice(message), (path, line) => {
    void showFile(path, false).then(() => { if (editor?.snapshot()?.path === path) editor.goTo(line ?? 1); });
  });
  (await ensureEditor()).setLanguage(languageClient.extension);
  syncLanguageDocuments();
  $('language-enable').textContent = 'Language ✓';
}
async function disableLanguage() {
  const previous = languageClient; languageClient = undefined;
  editor?.setLanguage(); $('language-enable').textContent = 'Language';
  await previous?.disconnect();
}
async function restartLanguage() {
  if(languageBusy){languageRestartPending=true;return;}
  if (!languageClient || switching || closing) return;
  languageRestartPending=false;languageBusy = true;
  try { await disableLanguage(); await enableLanguage(); }
  catch (e) { notice(`Language refresh failed: ${e}`, true); }
  finally { languageBusy = false;if(languageRestartPending){languageRestartPending=false;void restartLanguage();} }
}
$('language-enable').onclick = async () => {
  if (languageBusy || !root || switching || closing) return;
  if (!languageClient && !appSettings.get().language.enabled) {
    notice('Enable language support in Settings first. The configured language server must be installed.', true);
    void appSettings.open(); return;
  }
  languageBusy = true;
  try { if (languageClient) await disableLanguage(); else await enableLanguage(); }
  catch (e) { notice(e, true); }
  finally { languageBusy = false;if(languageRestartPending){languageRestartPending=false;void restartLanguage();} }
};
async function initialize() {
  if(!desktop){recovery.enable();return;}
  switching = true; buttons();
  await connectionReady; if(closing)return;
  await appSettings.load(); if(closing)return;
  const asked = await invoke<string | null>('startup_folder').catch(() => null);
  void invoke<number>('abandoned_drafts').then(count => { if (count > 0) toasts.show({ text: count === 1 ? 'A closed window still has unsaved drafts.' : `${count} closed windows still have unsaved drafts.`, tone: 'attention', action: { label: 'Recover', run: () => void invoke('open_window', { recover: true }).catch(e => notice(e, true)) } }); }).catch(() => {});
  const loaded = await recovery.load(); if(closing)return;
  const finish = () => {if(closing)return;recoveryUndecided=false;recovery.enable();switching=false;buttons();showProject();renderWelcome();if(root)rememberProject(root);else if(asked)void chooseWorkspace(asked);};
  if(loaded.kind==='none'){finish();return;}
  // A window opened for a specific project does not ask about an older one, unless drafts would be lost.
  if(typeof asked==='string'&&loaded.kind==='valid'&&!loaded.value.tabs.some(t=>t.dirty)){finish();return;}
  const saved = loaded.kind==='valid' ? loaded.value : undefined;
  const dialog=$<HTMLDialogElement>('restore-dialog');
  $('restore-info').textContent=saved ? `${saved.root} · ${saved.tabs.length} tabs · ${saved.tabs.filter(t=>t.dirty).length} unsaved drafts. Terminal processes will not be restarted.` : 'The previous recovery file could not be read. Start fresh keeps it in a backup beside the original file.';
  $('restore-error').textContent=loaded.kind==='invalid'?loaded.error:'';
  $<HTMLButtonElement>('restore-yes').disabled=!saved;
  let busy=false;
  dialog.addEventListener('cancel',e=>e.preventDefault());
  const setBusy=(value:boolean)=>{busy=value;$<HTMLButtonElement>('restore-no').disabled=value;$<HTMLButtonElement>('restore-yes').disabled=value||!saved;};
  $('restore-no').onclick=async()=>{
    if(busy||closing)return;setBusy(true);
    try {const backup=await recovery.archive();if(closing)return;dialog.close();finish();notice(backup?`Previous drafts preserved at ${backup}`:'Started a fresh workspace.');}
    catch(e){$('restore-error').textContent=String(e);}
    finally{setBusy(false);}
  };
  $('restore-yes').onclick=async()=>{
    if(busy||!saved||closing)return;setBusy(true);
    try{
      const opened=await invoke<string>('open_workspace',{path:saved.root});
      if(closing)return;
      root=opened;renderProfiles(appSettings.get());directory='';showProject();void loadAccountProfiles();
      const source=await ensureEditor(); if(closing)return;
      for(const tab of saved.tabs){
        if(tab.dirty){
          // A save may have completed just before a crash. Do not resurrect the saved text as dirty.
          let disk:string|undefined;try{disk=(await invoke<{text:string}>('read_document',{path:tab.path})).text;}catch{}
          if(closing)return;
          if(disk===tab.text)source.open('file:'+tab.path,disk,tab.path,false);
          else source.restore(tab.path,tab.baseline,tab.text);
        }else{
          try{const doc=await invoke<{path:string;text:string}>('read_document',{path:tab.path});if(closing)return;source.open('file:'+doc.path,doc.text,doc.path,false);}catch(e){notice(e,true);}
        }
      }
      if(closing)return;
      if(saved.active)source.activate(saved.active);
      dialog.close();finish();await refresh();void startWatch();recovery.schedule();
      notice('Workspace restored. Unsaved drafts were kept; terminal sessions remain stopped.');
    }catch(e){$('restore-error').textContent=`${e}. Your previous recovery file is untouched. Start fresh preserves it in a backup.`;}
    finally{setBusy(false);}
  };
  dialog.showModal();
}
void initialize();

// Compact workbench chrome: two Explorer rows and one terminal toolbar.
const explorerHeader=document.querySelector<HTMLElement>('.sidebar-tabs')!;
explorerHeader.append($('new-file'),$('search-workspace'),$('collapse-folders'),$('open-folder'));
const explorerOverflow=commandMenu('explorer-options','Explorer actions',['refresh','new-folder']);explorerHeader.append(explorerOverflow);
iconButton(explorerOverflow.querySelector('summary')!,'more','Explorer actions');
document.querySelector('.section-head')!.remove();document.querySelector('.explorer-actions')!.remove();
for(const [id,icon,label] of [['new-file','plus','New file'],['search-workspace','search','Search project'],['collapse-folders','collapse','Collapse all folders'],['open-folder','folderOpen','Open folder'],['settings-open','settings','Settings'],['hide-terminal','close','Hide terminal'],['stop-terminal','stop','Stop'],['start-terminal','plus','Start session']] as const)iconButton($(id),icon,label);
const terminalToolbar=document.querySelector<HTMLElement>('.terminal-toolbar')!;
terminalToolbar.prepend($('terminal-tabs'));
document.querySelector('.terminal-heading')!.classList.add('sr-only');document.querySelector('.terminal-foot')!.classList.add('sr-only');
$('session-state').setAttribute('aria-live','polite');
const emptyStart=document.createElement('button');emptyStart.id='empty-start';emptyStart.textContent='New terminal';emptyStart.disabled=!root;emptyStart.className='primary';emptyStart.onclick=()=>$('start-terminal').click();$('terminal-empty').append(emptyStart);
const sourceMenu=commandMenu('source-actions','Editor actions',['send-context']);document.querySelector('.source-bar')!.append(sourceMenu);iconButton(sourceMenu.querySelector('summary')!,'more','Editor actions');
fileActionsMenu.querySelector('.command-list')!.prepend($('save-file'));$('save-file').textContent='Save';
// Controls moved out of View remain available by their existing shortcuts.
topbar.append($('toggle-sidebar'),$('toggle-terminal'));
iconButton($('toggle-sidebar'),'sidebar','Toggle explorer');iconButton($('toggle-terminal'),'panel','Toggle terminal');
$('quick-open').title='Go to file (Ctrl+P)';

const agentsButton=document.createElement('button');agentsButton.id='agents-open';agentsButton.textContent='Agents';topbar.insertBefore(agentsButton,$('workspace-name'));
const agentsHost=document.createElement('div');agentsHost.className='agents-host';agentsHost.hidden=true;document.querySelector('.source-panel')!.append(agentsHost);
const closeAgents=document.createElement('button');closeAgents.className='agents-host-close';iconButton(closeAgents,'close','Back to editor');agentsHost.append(closeAgents);closeAgents.onclick=()=>{agentsHost.hidden=true;agents?.close();agentsButton.setAttribute('aria-pressed','false');editor?.focus();};
async function loadAccountProfiles(){if(!desktop)return;try{const data=await invoke<{accounts:{id:string;name:string;provider:string;runtime:string}[]}>('agent_accounts_list');const runtime=root.startsWith('wsl://')?'wsl:'+root.slice(6).split('/')[0]:'native';accountProfiles=data.accounts.filter(a=>['claude','codex'].includes(a.provider)&&a.runtime===runtime).map(a=>({id:'account:'+a.id,accountId:a.id,label:a.name,command:a.provider,args:[]}));renderProfiles(appSettings.get());}catch(e){notice(e,true);}}
async function accountTerminal(id:string,login=false){
 if(!root||switching||closing){notice('Open a workspace before starting an account terminal.',true);return;}
 await loadAccountProfiles();const profile=accountProfiles.find(p=>p.accountId===id);if(!profile){notice('Choose an account for this workspace runtime.',true);return;}
 agentsHost.hidden=true;agents?.close();layout.toggleTerminal(true);await terminals.spawn({...profile,login,label:profile.label+(login?' · Sign in':'')});
}
agentsButton.onclick=async()=>{if(previewGuard())return;try{if(!agents){const {createAgentsView}=await import('./agents-view');agents=createAgentsView(agentsHost,{workspace:()=>root,ready:()=>!!root&&!switching&&!closing&&!dirty()&&!saves.size&&!wslDisconnected,notice,onApplied:async()=>{await reloadActive(true);await refresh();},openTerminal:(id,login)=>void accountTerminal(id,login)});}layout.toggleTerminalMaximized(false);agentsHost.hidden=false;agents.open();agentsButton.setAttribute('aria-pressed','true');void loadAccountProfiles();}catch(e){notice(e,true);}};
const profileTrigger=document.createElement('button');profileTrigger.id='profile-menu';profileTrigger.title='Choose terminal profile';profileTrigger.setAttribute('aria-label','Terminal profile');$('profile').after(profileTrigger);$('profile').hidden=true;
let profileMenu:ReturnType<typeof createMenu>|undefined;
function updateProfileMenu(){const select=$<HTMLSelectElement>('profile');profileTrigger.textContent=select.selectedOptions[0]?.textContent??'Choose profile';profileTrigger.append(uiIcon('down'));profileMenu?.destroy();profileMenu=createMenu(profileTrigger,[...select.options].map(option=>({label:option.textContent??option.value,run:()=>{select.value=option.value;updateProfileMenu();}})));}
new MutationObserver(updateProfileMenu).observe($('profile'),{childList:true});$('profile').addEventListener('change',updateProfileMenu);updateProfileMenu();

let narrowExplorer:boolean|undefined;
const adaptExplorer=()=>{const narrow=$('sidebar').clientWidth<220;if(narrow===narrowExplorer)return;narrowExplorer=narrow;$('sidebar').classList.toggle('narrow',narrow);const list=explorerOverflow.querySelector<HTMLElement>('.command-list')!;for(const [id,name,label] of [['new-file','plus','New file'],['search-workspace','search','Search project'],['collapse-folders','collapse','Collapse all folders']] as const){const button=$(id);if(narrow){button.classList.remove('icon-button');button.textContent=label;list.append(button);}else{iconButton(button,name,label);explorerHeader.insertBefore(button,explorerOverflow);}}};
new ResizeObserver(adaptExplorer).observe($('sidebar'));adaptExplorer();
explorerOverflow.addEventListener('toggle',()=>{if(!explorerOverflow.open)return;const rect=explorerOverflow.querySelector('summary')!.getBoundingClientRect(),list=explorerOverflow.querySelector<HTMLElement>('.command-list')!;list.style.position='fixed';list.style.left=Math.max(4,Math.min(rect.left,innerWidth-248))+'px';list.style.top=Math.max(4,Math.min(rect.bottom+4,innerHeight-list.offsetHeight-4))+'px';});
const panelState=()=>{$('toggle-sidebar').setAttribute('aria-pressed',String(!$('sidebar').hidden));$('toggle-terminal').setAttribute('aria-pressed',String(!$('terminal-panel').hidden));};new MutationObserver(panelState).observe($('sidebar'),{attributes:true,attributeFilter:['hidden']});new MutationObserver(panelState).observe($('terminal-panel'),{attributes:true,attributeFilter:['hidden']});panelState();

// ---- Shell: projects, AI launch, status, palette and window controls ----
const toasts=createToasts();
const launchButton=document.createElement('button');launchButton.id='launch-ais';launchButton.title='Open all your AI terminals (F10)';launchButton.append(uiIcon('spark'),'Launch AIs');
$('quick-open').replaceChildren(uiIcon('search'),'Go to file…');const quickKeys=document.createElement('kbd');quickKeys.textContent='Ctrl P';$('quick-open').append(quickKeys);
topbar.insertBefore($('workspace-name'),$('quick-open'));topbar.insertBefore(launchButton,$('settings-open'));topbar.setAttribute('data-tauri-drag-region','');
if(desktop){
 const controls=document.createElement('div');controls.className='window-controls';
 const control=(id:string,icon:string,label:string,run:()=>Promise<void>)=>{const b=document.createElement('button');b.id=id;b.tabIndex=-1;b.append(uiIcon(icon));b.setAttribute('aria-label',label);b.title=label;b.onclick=()=>void run().catch(e=>notice(e,true));controls.append(b);};
 control('window-minimize','minimize','Minimize window',()=>getCurrentWindow().minimize());
 control('window-maximize','maximize','Maximize or restore window',()=>getCurrentWindow().toggleMaximize());
 control('window-close','close','Close window',()=>getCurrentWindow().close());
 topbar.append(controls);
}
let launching=false,launchQueued=false;
async function launchAis(){
 if(previewGuard()||launchQueued)return;
 // Pressed while a project is opening: launch in that project once it is ready, however long that takes.
 if(switching){
  if(document.querySelector('dialog[open]'))return;
  launchQueued=true;const before=projectsOpened;notice('Your AIs will open when the project is ready.');
  try{while(switching&&!closing)await new Promise(r=>setTimeout(r,50));}finally{launchQueued=false;}
  // The open failed or was cancelled; its own message explains why.
  if(closing||root&&projectsOpened===before)return;
 }
 if(!root){notice('Open a project first, then launch your AIs.',true);palette.open('Projects');return;}
 if(launching||switching||closing)return;const openedRoot=root;launching=true;launchButton.disabled=true;
 try{
  await loadAccountProfiles();if(root!==openedRoot||switching||closing)return;const wanted=launchSet(availableProfiles(appSettings.get()));
  if(!wanted.length){notice('Add a Claude or Codex account for this project in Agents first.',true);return;}
  const open=terminals.sessions().filter(t=>t.running||t.starting),missing=wanted.filter(p=>!open.some(t=>t.profile.id===p.id||!!p.accountId&&t.profile.accountId===p.accountId));
  layout.toggleTerminal(true);
  if(!missing.length){notice('Your AIs are already open.');terminals.arrange(terminals.count()>2?'grid':terminals.count()>1?'columns':'none');return;}
  const room=appSettings.get().terminal.maxSessions-terminals.count();
  if(missing.length>room)notice(`Only ${Math.max(0,room)} more terminals fit. Raise the limit in Settings or close one.`,true);
  layout.toggleTerminalMaximized(true);let started=0;
  for(const profile of missing.slice(0,Math.max(0,room))){
   if(root!==openedRoot||switching||closing)break;const item=await terminals.spawn(profile);if(item?.running)started++;
   terminals.arrange(terminals.count()>2?'grid':terminals.count()>1?'columns':'none');
  }
  if(started)notice(`${started} AI ${started===1?'terminal is':'terminals are'} ready.`);
 }finally{launching=false;launchButton.disabled=false;}
}
launchButton.onclick=$('welcome-launch').onclick=()=>void launchAis();
$('launch-choose').onclick=()=>void (async()=>{if(!root){notice('Open a project first.',true);return;}await loadAccountProfiles();chooseLaunch(availableProfiles(appSettings.get()),()=>void launchAis());})();

type Terminal=ReturnType<typeof terminals.sessions>[number];
const aiSessions=()=>terminals.sessions().filter(t=>t.running&&['claude','codex'].includes(t.profile.command));
function paintAiStatus(){
 const list=aiSessions(),host=$('status-ai'),count=(s:string)=>list.filter(t=>t.status===s).length;host.replaceChildren();
 for(const [status,label] of [['waiting','need you'],['working','working'],['ready','ready']] as const){const n=count(status);if(!n)continue;const b=document.createElement('span');b.dataset.status=status;b.textContent=`${n} ${status==='waiting'&&n===1?'needs you':label}`;host.append(b);}
}
function aiStatusChanged(item:Terminal,previous:string){
 paintAiStatus();
 const finished=item.status==='ready'&&previous==='working';if(item.status!=='waiting'&&!finished)return;
 const watching=document.hasFocus()&&!!item.host.offsetParent;if(watching)return;
 toasts.show({text:item.status==='waiting'?`${item.profile.label} needs your answer.`:`${item.profile.label} finished.`,tone:item.status==='waiting'?'attention':'done',action:{label:'Show',run:()=>{layout.toggleTerminal(true);terminals.focus(item.id);}}});
 if(desktop&&!document.hasFocus())void getCurrentWindow().requestUserAttention(2).catch(()=>{});
}
function nextAi(){
 const list=aiSessions();if(!list.length){notice('No AI terminals are open. Press F10 to launch them.');return;}
 const at=list.findIndex(t=>t.id===terminals.active()?.id),rotated=[...list.slice(at+1),...list.slice(0,at+1)];
 const target=rotated.find(t=>t.status==='waiting')??rotated[0];layout.toggleTerminal(true);terminals.focus(target.id);
}
async function sendTo(id:number,text:string){
 try{layout.toggleTerminal(true);await terminals.insert(id,text);notice('Inserted. Add your question, then press Enter.');}
 catch(e){let copied=false;try{await navigator.clipboard.writeText(text);copied=true;}catch{}notice(`${String(e).replace(/^Error: /,'')} Nothing was inserted.${copied?' The code is on your clipboard.':''}`,true);}
}
function selectionText(){
 const range=editor?.selected();if(!range)return;
 const fence='`'.repeat(Math.max(3,...[...range.text.matchAll(/`+/g)].map(m=>m[0].length+1)));
 return `${range.path}:${range.from}${range.to>range.from?`-${range.to}`:''}\n${fence}\n${range.text.replace(/\n$/,'')}\n${fence}\n`;
}
async function sendSelection(){
 const text=selectionText()??(editor?.snapshot()?`${editor.snapshot()!.path}\n`:'');if(!text){notice('Open a file or select some code first.',true);return;}
 const list=aiSessions();if(!list.length){notice('No AI terminal is open. Press F10 to launch your AIs.',true);return;}
 selectionButton.hidden=true;
 if(list.length===1){await sendTo(list[0].id,text);return;}
 pendingText=text;palette.open('Send to');
}
let pendingText='';
const selectionButton=document.createElement('button');selectionButton.id='send-selection';selectionButton.hidden=true;selectionButton.append(uiIcon('send'),'Send to AI');const sendKeys=document.createElement('kbd');sendKeys.textContent='Ctrl L';selectionButton.append(sendKeys);
document.querySelector('.source-panel')!.append(selectionButton);selectionButton.onpointerdown=e=>e.preventDefault();selectionButton.onclick=()=>void sendSelection();
let selectionTimer=0;
$('source').addEventListener('selection-change',()=>{clearTimeout(selectionTimer);selectionButton.hidden=true;selectionTimer=window.setTimeout(()=>{
 const range=editor?.selected(),panel=document.querySelector('.source-panel')!.getBoundingClientRect();if(!range?.box||!aiSessions().length||!$('welcome').hidden||range.box.top<panel.top||range.box.bottom>panel.bottom)return;
 selectionButton.hidden=false;const above=range.box.top-panel.top>110;
 selectionButton.style.left=Math.max(8,Math.min(range.box.left-panel.left,panel.width-selectionButton.offsetWidth-12))+'px';selectionButton.style.top=(above?range.box.top-panel.top-selectionButton.offsetHeight-6:range.box.bottom-panel.top+6)+'px';
},250);});
$('source').addEventListener('scroll',()=>{selectionButton.hidden=true;},true);$('source').addEventListener('focusout',()=>{selectionButton.hidden=true;});

function commands():Command[]{
 const click=(id:string)=>()=>$(id).click(),off=(id:string,why:string)=>($(id) as HTMLButtonElement).disabled?why:false,noProject=root?false:'Open a project first';
 const list:Command[]=[];
 if(pendingText)for(const t of aiSessions())list.push({id:'send-'+t.id,label:t.profile.label,detail:{waiting:'Needs you',working:'Working',ready:'Ready',starting:'',exited:''}[t.status],group:'Send to',icon:'send',run:()=>sendTo(t.id,pendingText)});
 list.push(
  {id:'launch',label:'Launch all AIs',group:'AI',icon:'spark',keys:'F10',disabled:noProject,run:launchAis},
  {id:'launch-choose',label:'Choose AIs to launch…',group:'AI',icon:'settings',disabled:noProject,run:click('launch-choose')},
  {id:'next-ai',label:'Go to the AI that needs you',group:'AI',icon:'terminal',keys:'F8',run:nextAi},
  {id:'send',label:'Send selection to an AI',group:'AI',icon:'send',keys:'Ctrl L',disabled:editor?.current()?false:'Open a file first',run:sendSelection},
  {id:'switch-ai',label:'Continue this work in another AI…',group:'AI',icon:'swap',disabled:noProject,run:click('terminal-handoff')},
  {id:'agents',label:'Agent workflows and accounts',group:'AI',icon:'settings',run:click('agents-open')});
 for(const p of availableProfiles(appSettings.get()))list.push({id:'start-'+p.id,label:`New terminal: ${p.label}`,group:'Terminal',icon:'terminal',disabled:noProject,run:()=>{layout.toggleTerminal(true);return terminals.spawn(p);}});
 list.push(
  {id:'zoom',label:'Zoom the active terminal',group:'Terminal',icon:'maximize',keys:'F6',run:zoomTerminal},
  {id:'grid',label:'Arrange terminals in a grid',group:'Terminal',icon:'split',run:click('grid-terminal')},
  {id:'maximize',label:'Maximize or restore the terminal area',group:'Terminal',icon:'panel',run:click('maximize-terminals')},
  {id:'review',label:'Review changes',detail:latestChanges.length?`${latestChanges.length} changed files`:'',group:'Code',icon:'git',keys:'F7',disabled:noProject,run:reviewChanges},
  {id:'file',label:'Go to file…',group:'Code',icon:'file',keys:'Ctrl P',disabled:noProject,run:()=>quickOpen()},
  {id:'search',label:'Search in project…',group:'Code',icon:'search',keys:'Ctrl Shift F',disabled:noProject,run:openSearch},
  {id:'save',label:'Save file',group:'Code',icon:'save',keys:'Ctrl S',disabled:off('save-file','Nothing to save'),run:()=>saveFile()},
  {id:'vim',label:'Toggle Vim keybindings',group:'Code',icon:'code',run:click('vim-mode')},
  {id:'open-folder',label:'Open folder…',group:'Projects',icon:'folderOpen',run:()=>chooseWorkspace()},
  {id:'open-wsl',label:'Open WSL project…',group:'Projects',icon:'terminal',run:click('open-wsl')},
  {id:'new-window',label:'New window',group:'Projects',icon:'window',keys:'Ctrl Shift N',run:()=>newWindow()},
  {id:'close-project',label:'Close project',group:'Projects',icon:'close',disabled:noProject,run:closeProject});
 for(const p of recentProjects())if(p.path!==root){list.push({id:'open-'+p.path,label:projectName(p.path),detail:projectPlace(p.path),group:'Projects',icon:'folder',run:()=>chooseWorkspace(p.path)});if(root)list.push({id:'window-'+p.path,label:`${projectName(p.path)} in a new window`,detail:projectPlace(p.path),group:'Projects',icon:'window',run:()=>newWindow(p.path)});}
 list.push({id:'settings',label:'Settings',group:'AX',icon:'settings',run:click('settings-open')},{id:'keys',label:'Keyboard shortcuts',group:'AX',icon:'code',run:click('keyboard-help')},
  {id:'sidebar',label:'Toggle explorer',group:'AX',icon:'sidebar',keys:'Ctrl B',run:click('toggle-sidebar')},{id:'panel',label:'Toggle terminal',group:'AX',icon:'panel',keys:'Ctrl J',run:click('toggle-terminal')});
 return list;
}
const palette=createPalette(commands,notice);
$('command-palette').addEventListener('close',()=>{queueMicrotask(()=>setTimeout(()=>{pendingText='';}));});
function zoomTerminal(){if(!terminals.count()){notice('No terminal is open.');return;}layout.toggleTerminal(true);if(terminals.count()===1)$('maximize-terminals').click();else terminals.zoom();}
function reviewChanges(){if(!root)return;layout.toggleTerminalMaximized(false);layout.toggleSidebar(true);$('changes-tab').click();const first=latestChanges[0];if(first&&!editor?.tabs().some(t=>t.diff))void showFile(first.path,true);}
const functionKeys:Record<string,()=>void>={F6:zoomTerminal,F7:reviewChanges,F8:nextAi,F9:()=>palette.open('Projects'),F10:()=>void launchAis()};
for(const b of document.querySelectorAll<HTMLButtonElement>('.status-keys button'))b.onclick=()=>functionKeys[b.dataset.key!]();
$('new-window').onclick=()=>void newWindow();$('close-project').onclick=()=>void closeProject();
$('open-recent').onclick=$('workspace-name').onclick=$('status-project').onclick=()=>palette.open('Projects');$('status-branch').onclick=reviewChanges;
function renderWelcome(){
 $('welcome-open').textContent=root?'Go to File…':'Open a workspace';$('welcome-launch').hidden=!root;
 $('welcome-text').textContent=root?'Launch your AIs, or pick a file from the explorer.':'Your AI terminals and your code, side by side.';
 const host=$('welcome-recent');host.replaceChildren();const items=recentProjects().filter(p=>p.path!==root).slice(0,5);host.hidden=!items.length;if(!items.length)return;
 const heading=document.createElement('h2');heading.textContent='Recent projects';host.append(heading);
 for(const p of items){const b=document.createElement('button');b.className='recent-project';const name=document.createElement('strong'),place=document.createElement('span');name.textContent=projectName(p.path);place.textContent=projectPlace(p.path);b.append(uiIcon('folder'),name,place);b.onclick=()=>void chooseWorkspace(p.path);host.append(b);}
}
const clock=()=>{const now=new Date();$('status-clock').textContent=now.toLocaleTimeString([],{hour:'2-digit',minute:'2-digit',hour12:false});setTimeout(clock,60000-now.getSeconds()*1000);};clock();
setInterval(paintAiStatus,1000);showProject();renderWelcome();buttons();
