import {vim, Vim, getCM} from '@replit/codemirror-vim';
import { EditorState, Compartment, RangeSetBuilder, type Extension, type Text } from '@codemirror/state';
import { Decoration, ViewPlugin, type DecorationSet, type ViewUpdate, EditorView, lineNumbers, highlightActiveLine, highlightActiveLineGutter, drawSelection, keymap } from '@codemirror/view';
import { syntaxHighlighting, HighlightStyle, bracketMatching, indentOnInput, foldGutter } from '@codemirror/language';
import { defaultKeymap, history, historyKeymap, indentWithTab } from '@codemirror/commands';
import { searchKeymap, highlightSelectionMatches } from '@codemirror/search';
import { tags } from '@lezer/highlight';
import { unifiedMergeView, getChunks, getOriginalDoc, goToNextChunk, goToPreviousChunk } from '@codemirror/merge';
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

type Buffer = { key: string; path: string; diff: boolean; baseline: string; state: EditorState; savedDoc: Text; eol: string; bom: boolean; reason: string; version: number; top: number; original?: string };
const colors = HighlightStyle.define([
  { tag: [tags.keyword, tags.modifier, tags.operatorKeyword], color: '#cba6f7' }, { tag: [tags.string, tags.special(tags.string), tags.regexp], color: '#a6e3a1' },
  { tag: [tags.number, tags.bool, tags.null, tags.atom], color: '#fab387' }, { tag: tags.comment, color: '#7f849c', fontStyle: 'italic' },
  { tag: tags.variableName, color: '#cdd6f4' }, { tag: [tags.function(tags.variableName), tags.function(tags.propertyName)], color: '#89b4fa' },
  { tag: [tags.typeName, tags.className, tags.namespace], color: '#f9e2af' }, { tag: tags.propertyName, color: '#b4befe' },
  { tag: tags.tagName, color: '#89b4fa' }, { tag: tags.attributeName, color: '#f9e2af' }, { tag: [tags.operator, tags.punctuation], color: '#94a0c8' },
  { tag: tags.heading, color: '#cba6f7', fontWeight: '600' }, { tag: tags.link, color: '#89b4fa', textDecoration: 'underline' }, { tag: tags.url, color: '#94e2d5' },
  { tag: tags.strong, color: '#f5e0dc', fontWeight: '700' }, { tag: tags.emphasis, fontStyle: 'italic' }, { tag: tags.monospace, color: '#a6e3a1' }, { tag: tags.processingInstruction, color: '#7f849c' },
]);
/** Colours raw patch text, used when both sides of a change are not available (for example, binary or oversized files). */
const patchLines = ViewPlugin.fromClass(class {
  decorations: DecorationSet;
  constructor(view: EditorView) { this.decorations = this.build(view); }
  update(update: ViewUpdate) { if (update.docChanged || update.viewportChanged) this.decorations = this.build(update.view); }
  build(view: EditorView) {
    const builder = new RangeSetBuilder<Decoration>();
    for (const { from, to } of view.visibleRanges) for (let pos = from; pos <= to;) {
      const line = view.state.doc.lineAt(pos);
      const kind = /^(?:---|\+\+\+|diff |index |New file)/.test(line.text) ? 'meta' : line.text.startsWith('@@') ? 'hunk' : line.text.startsWith('+') ? 'add' : line.text.startsWith('-') ? 'delete' : '';
      if (kind) builder.add(line.from, line.from, Decoration.line({ class: 'patch-' + kind }));
      pos = line.to + 1;
    }
    return builder.finish();
  }
}, { decorations: plugin => plugin.decorations });
const theme = EditorView.theme({
  '&': { height: '100%', backgroundColor: 'var(--editor)' , color: 'var(--text)', fontSize: '13px' },
  '.cm-scroller': { fontFamily: 'var(--mono)', overflow: 'auto', lineHeight: '1.6' },
  '.cm-content': { padding: '8px 0', caretColor: 'var(--accent)' },
  '.cm-gutters': { backgroundColor: 'var(--editor)' , color: '#585b70', border: 'none', paddingRight: '12px' },
  '.cm-activeLine, .cm-activeLineGutter': { backgroundColor: '#ffffff06' },
  '&.cm-focused': { outline: 'none' },
  '.cm-panels': { backgroundColor: 'var(--raised)', color: 'var(--text)' },
  '.cm-searchMatch': { backgroundColor: '#f9e2af33' },
  '.cm-searchMatch-selected': { backgroundColor: '#fab38766' },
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
    const review = b.diff && b.original !== undefined, rich = !b.diff || review;
    const language: Extension[] = [];
    if (review) language.push(unifiedMergeView({ original: b.original!.replace(/^\uFEFF/, '').replace(/\r\n?/g, '\n'), mergeControls: false, gutter: true, highlightChanges: true, syntaxHighlightDeletions: true, collapseUnchanged: { margin: 4, minSize: 8 } }));
    else if (b.diff) language.push(patchLines);
    if (rich && /\.[cm]?[jt]sx?$/.test(b.path)) language.push(javascript({ typescript: /\.[cm]?tsx?$/.test(b.path), jsx: /x$/.test(b.path) }));
    if (!b.diff && b.path.endsWith('.json')) language.push(json());
    if (rich && /\.(md|markdown)$/.test(b.path)) language.push(markdown());
    if (rich && /\.html?$/.test(b.path)) language.push(html());
    if (rich && /\.css$/.test(b.path)) language.push(css());
    if (rich && /\.py$/.test(b.path)) language.push(python());
    if (rich && /\.rs$/.test(b.path)) language.push(rust());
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
        if (update.selectionSet || update.docChanged) { reportCursor(); parent.dispatchEvent(new CustomEvent('selection-change')); }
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
    open(key: string, raw: string, path: string, diff: boolean, original?: string) {
      if (!buffers.has(key)) {
        const b = { key, path, diff, baseline: raw, eol: '\n', bom: false, reason: '', version: 0, top: 0, original } as Buffer;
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
    /** Line counts and navigation for the review shown in the active tab. */
    review() {
      const b = buffers.get(active); if (!b || b.original === undefined || !view) return;
      const chunks = getChunks(view.state)?.chunks ?? [], before = getOriginalDoc(view.state), after = view.state.doc; let added = 0, removed = 0;
      const lines = (doc: Text, from: number, to: number) => to > from ? doc.lineAt(Math.min(to - 1, doc.length)).number - doc.lineAt(from).number + 1 : 0;
      for (const c of chunks) { if (after.length) added += lines(after, c.fromB, c.toB); if (before.length) removed += lines(before, c.fromA, c.toA); }
      return { added, removed, changes: chunks.length, original: b.original };
    },
    stepChange(direction: 1 | -1) { if (view) { (direction > 0 ? goToNextChunk : goToPreviousChunk)(view); view.focus(); } },
    /** The selected text with its line range, for sharing with an AI. */
    selected() {
      const b = buffers.get(active); if (!b || !view) return; const range = view.state.selection.main; if (range.empty) return;
      const from = view.state.doc.lineAt(range.from).number, to = view.state.doc.lineAt(range.to > range.from ? range.to - 1 : range.to).number;
      const box = view.coordsAtPos(range.head); return { path: b.path, text: view.state.sliceDoc(range.from, range.to), from, to, box };
    },
    snapshot(key = active) {
      const b = buffers.get(key);
      return b ? { key, path: b.path, text: encoded(b), expected: b.baseline, version: b.version, doc: b.state.doc, dirty: !!dirty(b), reason: b.reason, eol: b.eol } : undefined;
    },
    saved(key: string, text: string, doc: Text) { const b = buffers.get(key); if (b) { b.baseline = text; b.savedDoc = doc; changed(); } },
    reload(key: string, text: string, version: number, original?: string) {
      const b = buffers.get(key); if (!b || b.version !== version) return false;
      const selection = b.state.selection.main;
      const top = key === active && view ? view.scrollDOM.scrollTop : b.top;
      b.baseline = text; b.original = original; b.state = stateFor(b, text); b.savedDoc = b.state.doc; b.version++;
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
