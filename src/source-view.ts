import {vim, Vim, getCM} from '@replit/codemirror-vim';
import { EditorState, Compartment, type Extension, type Text } from '@codemirror/state';
import { EditorView, lineNumbers, highlightActiveLine, highlightActiveLineGutter, drawSelection, keymap } from '@codemirror/view';
import { syntaxHighlighting, HighlightStyle, bracketMatching, indentOnInput, foldGutter } from '@codemirror/language';
import { defaultKeymap, history, historyKeymap, indentWithTab } from '@codemirror/commands';
import { searchKeymap, highlightSelectionMatches } from '@codemirror/search';
import { tags } from '@lezer/highlight';
import { autocompletion, completionKeymap, completeAnyWord, acceptCompletion } from '@codemirror/autocomplete';
import { diagnosticCount, setDiagnostics } from '@codemirror/lint';
import { javascript } from '@codemirror/lang-javascript';
import { json } from '@codemirror/lang-json';
import { html } from '@codemirror/lang-html';
import { css } from '@codemirror/lang-css';
import { python } from '@codemirror/lang-python';
import { rust } from '@codemirror/lang-rust';
import { markdown } from '@codemirror/lang-markdown';

const vimSaves = new WeakMap<object, (unsupported?:boolean) => void>();
Vim.defineEx('write', 'w', (cm, params) => { vimSaves.get(cm)?.(!!params.argString?.trim() || !!params.args?.length); });

type Buffer = { key: string; path: string; diff: boolean; baseline: string; state: EditorState; savedDoc: Text; eol: string; bom: boolean; reason: string; version: number; top: number };
const colors = HighlightStyle.define([
  { tag: tags.keyword, color: '#d69dce' }, { tag: [tags.string, tags.special(tags.string)], color: '#dfac91' },
  { tag: [tags.number, tags.bool, tags.null], color: '#b5cea8' }, { tag: tags.comment, color: '#91b87a' },
  { tag: tags.variableName, color: '#9cdcfe' }, { tag: tags.function(tags.variableName), color: '#dcdcaa' },
  { tag: [tags.typeName, tags.className], color: '#69d1bf' }, { tag: tags.propertyName, color: '#9cdcfe' },
  { tag: tags.tagName, color: '#7bb9ee' }, { tag: tags.attributeName, color: '#9cdcfe' },
]);
const theme = EditorView.theme({
  '&': { height: '100%', backgroundColor: 'var(--editor)' , color: '#d4d4d4', fontSize: '13px' },
  '.cm-scroller': { fontFamily: 'Consolas, "Liberation Mono", monospace', overflow: 'auto', lineHeight: '1.6' },
  '.cm-content': { padding: '8px 0', caretColor: '#aeafad' },
  '.cm-gutters': { backgroundColor: 'var(--editor)' , color: '#858585', border: 'none', paddingRight: '12px' },
  '.cm-activeLine, .cm-activeLineGutter': { backgroundColor: '#ffffff06' },
  '&.cm-focused': { outline: 'none' },
  '.cm-panels': { backgroundColor: '#252526', color: '#ddd' },
  '.cm-searchMatch': { backgroundColor: '#613315' },
  '.cm-searchMatch-selected': { backgroundColor: '#9c5500' },
}, { dark: true });

export function createEditor(parent: HTMLElement, changed: () => void, cursor: (line: number, column: number) => void) {
  const languageSlot = new Compartment();
  const vimSlot = new Compartment();let vimEnabled=false;let onVimSave: (()=>void)|undefined;let onVimNotice:((message:string)=>void)|undefined;
  const bindVimSave=()=>{if(view){const cm=getCM(view);if(cm)vimSaves.set(cm,(unsupported)=>{if(unsupported){onVimNotice?.('Not saved. Use :w to save this file, or File → Save As.');return;}if(buffers.get(active)?.reason){onVimNotice?.('Not saved. This tab is read-only.');return;}onVimSave?.();});}};
  let languageProvider: ((path: string) => Extension) | undefined;
  const buffers = new Map<string, Buffer>();
  let active = '';
  let view: EditorView | undefined;
  const encoded = (b: Buffer) => (b.bom ? '\uFEFF' : '') + b.state.doc.toString().replace(/\n/g, b.eol);
  const dirty = (b: Buffer) => !b.reason && !b.state.doc.eq(b.savedDoc);
  const reportCursor = () => {
    if (!view) return;
    const pos = view.state.selection.main.head; const line = view.state.doc.lineAt(pos);
    cursor(line.number, pos - line.from + 1);
  };
  function stateFor(b: Buffer, raw: string) {
    b.bom = raw.startsWith('\uFEFF');
    const text = b.bom ? raw.slice(1) : raw;
    const remainder = text.replace(/\r\n/g, '');
    const mixed = remainder.includes('\r') || (text.includes('\r\n') && remainder.includes('\n'));
    b.eol = text.includes('\r\n') ? '\r\n' : '\n';
    b.reason = b.diff ? 'Read-only diff' : mixed ? 'Read-only: mixed or CR-only line endings' : '';
    const language = [];
    if (!b.diff && /\.[cm]?[jt]sx?$/.test(b.path)) language.push(javascript({ typescript: /\.[cm]?tsx?$/.test(b.path), jsx: /x$/.test(b.path) }));
    if (!b.diff && b.path.endsWith('.json')) language.push(json());
    if (!b.diff && /\.(md|markdown)$/.test(b.path)) language.push(markdown());
    if (!b.diff && /\.html?$/.test(b.path)) language.push(html());
    if (!b.diff && /\.css$/.test(b.path)) language.push(css());
    if (!b.diff && /\.py$/.test(b.path)) language.push(python());
    if (!b.diff && /\.rs$/.test(b.path)) language.push(rust());
    return EditorState.create({ doc: text, extensions: [
      vimSlot.of(vimEnabled ? vim() : []),
      languageSlot.of(!b.reason && languageProvider ? languageProvider(b.path) : []),
      EditorState.readOnly.of(!!b.reason), EditorView.editable.of(!b.reason), EditorView.contentAttributes.of({ tabindex: '0' }),
      lineNumbers(), foldGutter(), drawSelection(), highlightActiveLine(), highlightActiveLineGutter(),
      indentOnInput(), bracketMatching(), history(), highlightSelectionMatches(),
      ...(!b.reason ? [autocompletion({activateOnTyping:!(/\.(md|markdown|txt)$/i.test(b.path)),defaultKeymap:false,maxRenderedOptions:30}),EditorState.languageData.of(() => [{autocomplete:completeAnyWord}])] : []),
      keymap.of([{key:"Tab",run:acceptCompletion},...completionKeymap.filter(binding=>binding.key!=="Enter"), ...defaultKeymap, ...historyKeymap, ...searchKeymap, indentWithTab]),
      syntaxHighlighting(colors), theme, ...language,
      EditorView.updateListener.of(update => {
        const current = buffers.get(active); if (!current) return;
        current.state = update.state;
        if (update.docChanged) { current.version++; changed(); }
        if (update.selectionSet || update.docChanged) reportCursor();
      }),
    ] });
  }
  function activate(key: string) {
    const b = buffers.get(key); if (!b) return;
    const previous = buffers.get(active);
    if (previous && view) { previous.state = view.state; previous.top = view.scrollDOM.scrollTop; }
    active = key;
    if (view) view.setState(b.state); else view = new EditorView({ parent, state: b.state });
    bindVimSave();view.scrollDOM.scrollTop = b.top; view.focus(); reportCursor(); changed();
  }
  return {
    open(key: string, raw: string, path: string, diff: boolean) {
      if (!buffers.has(key)) {
        const b = { key, path, diff, baseline: raw, eol: '\n', bom: false, reason: '', version: 0, top: 0 } as Buffer;
        b.state = stateFor(b, raw); b.savedDoc = b.state.doc; buffers.set(key, b);
      }
      activate(key);
    },
    activate,
    setVim(enabled:boolean,onSave?:()=>void,onNotice?:(message:string)=>void) {
      onVimSave=onSave??onVimSave;onVimNotice=onNotice??onVimNotice;
      if(vimEnabled===enabled){bindVimSave();return;}
      vimEnabled=enabled;
      for(const b of buffers.values())b.state=b.state.update({effects:vimSlot.reconfigure(enabled?vim():[])}).state;
      if(view&&buffers.has(active))view.setState(buffers.get(active)!.state);
      bindVimSave();
    },
    setLanguage(provider?: (path: string) => Extension) {
      languageProvider = provider;
      for (const b of buffers.values()) {
        if(!provider && diagnosticCount(b.state)) b.state=b.state.update(setDiagnostics(b.state,[])).state;
        b.state = b.state.update({effects:languageSlot.reconfigure(!b.reason && provider ? provider(b.path) : [])}).state;
      }
      if(view && buffers.has(active)) view.setState(buffers.get(active)!.state);
      bindVimSave();
    },
    selection() { if(!view) return ''; const sel=view.state.selection.main; return view.state.sliceDoc(sel.from,sel.to); },
    goTo(line: number, column = 1) { if(!view)return;const target=view.state.doc.line(Math.max(1,Math.min(line,view.state.doc.lines)));const pos=Math.min(target.to,target.from+Math.max(0,column-1));view.dispatch({selection:{anchor:pos},scrollIntoView:true});view.focus(); },
    recovery() { return [...buffers.values()].filter(b=>!b.diff).map(b=>({path:b.path,baseline:dirty(b)?b.baseline:'',text:dirty(b)?encoded(b):'',dirty:!!dirty(b)})); },
    restore(path: string, baseline: string, text: string) {
      const key='file:'+path;
      const b={key,path,diff:false,baseline,eol:'\n',bom:false,reason:'',version:0,top:0} as Buffer;
      const original=stateFor(b,baseline);const eol=b.eol,bom=b.bom;b.savedDoc=original.doc;b.state=stateFor(b,text);b.eol=eol;b.bom=bom;buffers.set(key,b);activate(key);
    },
    tabs: () => [...buffers.values()].map(b => ({ key: b.key, path: b.path, diff: b.diff, dirty: !!dirty(b), reason: b.reason, eol: b.eol })),
    current: () => active,
    snapshot(key = active) {
      const b = buffers.get(key);
      return b ? { key, path: b.path, text: encoded(b), expected: b.baseline, version: b.version, doc: b.state.doc, dirty: !!dirty(b), reason: b.reason, eol: b.eol } : undefined;
    },
    saved(key: string, text: string, doc: Text) { const b = buffers.get(key); if (b) { b.baseline = text; b.savedDoc = doc; changed(); } },
    reload(key: string, text: string, version: number) {
      const b = buffers.get(key); if (!b || b.version !== version) return false;
      const selection = b.state.selection.main;
      const top = key === active && view ? view.scrollDOM.scrollTop : b.top;
      b.baseline = text; b.state = stateFor(b, text); b.savedDoc = b.state.doc; b.version++;
      b.state = b.state.update({ selection: { anchor: Math.min(selection.anchor, b.state.doc.length), head: Math.min(selection.head, b.state.doc.length) } }).state;
      b.top = top;
      if (key === active && view) { view.setState(b.state);bindVimSave(); view.scrollDOM.scrollTop = top; reportCursor(); }
      changed(); return true;
    },
    close(key: string) {
      const b = buffers.get(key); if (!b) return;
      buffers.delete(key);
      if (active === key) {
        active = ''; const next = [...buffers.keys()].at(-1);
        if (next) activate(next); else { view?.destroy(); view = undefined; }
      }
      changed();
    },
    clear() { buffers.clear(); active = ''; view?.destroy(); view = undefined; changed(); },
    focus() { view?.focus(); },
  };
}
export type SourceEditor = ReturnType<typeof createEditor>;
