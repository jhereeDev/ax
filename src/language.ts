// Optional TypeScript/JavaScript support through the language server the user configured.
// Load this module on demand: nothing here runs until the user enables language support.
import { Channel, invoke } from '@tauri-apps/api/core';
import type { Extension, Text } from '@codemirror/state';
import { type EditorView, ViewPlugin, type ViewUpdate, keymap } from '@codemirror/view';
import { setDiagnostics } from '@codemirror/lint';
import {
  LSPClient, LSPPlugin, Workspace, formatKeymap, hoverTooltips, serverCompletion, serverDiagnostics, signatureHelp,
  type LSPClientExtension, type Transport, type WorkspaceFile,
} from '@codemirror/lsp-client';
import DOMPurify from 'dompurify';

export type Language = {
  /** Editor extension for a workspace-relative path; empty for files the server does not handle. */
  extension(path: string): Extension;
  /**
   * Report files created, changed or deleted on disk, as workspace-relative paths. TypeScript 7 does
   * not watch files itself and needs the exact paths, or those of moved or deleted folders.
   */
  filesChanged(paths: string[]): void;
  /**
   * Give the server the unsaved text of open tabs, so that other files are checked against it. Pass
   * every unsaved buffer each time: one that is no longer listed goes back to its version on disk.
   * The file in the editor may be listed; its own text is used. Unchanged documents cost nothing.
   */
  syncDocuments(documents: { path: string; doc: Text }[]): void;
  /** Stop the server. Editors that still hold the extension stay usable without language features. */
  disconnect(): Promise<void>;
};

const LANGUAGES: Record<string, string> = {
  ts: 'typescript', mts: 'typescript', cts: 'typescript', tsx: 'typescriptreact',
  js: 'javascript', mjs: 'javascript', cjs: 'javascript', jsx: 'javascriptreact',
};
const EXITED = '$/leanIde/exited';
const REQUEST_TIMEOUT = 20_000;
const DIAGNOSTIC_DELAY = 600;
const MAX_QUEUED = 16 * 1024 * 1024;

type Position = { line: number; character: number };
type Range = { start: Position; end: Position };
type Location = { uri: string; range: Range } | { targetUri: string; targetSelectionRange: Range };
type Report = { kind: string; items?: { range: Range; severity?: number; message: string }[] };

const messageOf = (error: unknown) => String((error as { message?: unknown } | null)?.message ?? error);

/** Maps workspace-relative paths to file URIs and back, for Windows and POSIX roots. */
function paths(root: string) {
  const base = root.replace(/^\\\\\?\\(?=[a-z]:)/i, '').replaceAll('\\', '/').replace(/\/+$/, '');
  const windows = /^[a-z]:/i.test(base);
  if (!windows && !/^\/(?!\/)/.test(base)) throw new Error('Language support needs a folder on a local drive.');
  const absolute = windows ? `/${base}` : base;
  const encode = (path: string) => 'file://' + path.split('/').map(encodeURIComponent).join('/');
  /** Servers may change the drive's case or percent-encoding, so never compare URIs directly. */
  const decode = (uri: string) => { try { return decodeURIComponent(uri.replace(/^file:\/\//i, '')); } catch { return uri; } };
  const key = (uri: string) => windows ? decode(uri).toLowerCase() : decode(uri);
  return {
    root: encode(absolute),
    key,
    uri: (path: string) => encode(`${absolute}/${path.replaceAll('\\', '/')}`),
    relative(uri: string) {
      const path = decode(uri);
      return key(uri).startsWith(key(encode(absolute)) + '/') ? path.slice(absolute.length + 1) : null;
    },
  };
}

type Background = { uri: string; languageId: string; version: number; doc: Text };

/**
 * Tracks the file shown in the editor, like the library's default but tolerant of URI spelling, and
 * the unsaved files behind it. The server sees one open document per file, whichever holds it.
 */
class OpenFiles extends Workspace {
  files: (WorkspaceFile & { view: EditorView })[] = [];
  private background = new Map<string, Background>();
  private unsaved = new Set<string>();
  private versions = new Map<string, number>();
  constructor(client: LSPClient, private key: (uri: string) => string) { super(client); }
  private next(uri: string) {
    const version = (this.versions.get(uri) ?? -1) + 1;
    this.versions.set(uri, version); return version;
  }
  getFile(uri: string) { return this.files.find(file => this.key(file.uri) === this.key(uri)) ?? null; }
  syncFiles() {
    const updates = [];
    for (const file of this.files) {
      const plugin = LSPPlugin.get(file.view);
      if (!plugin || plugin.unsyncedChanges.empty) continue;
      updates.push({ file, prevDoc: file.doc, changes: plugin.unsyncedChanges });
      file.doc = file.view.state.doc; file.version = this.next(file.uri); plugin.clear();
    }
    return updates;
  }
  openFile(uri: string, languageId: string, view: EditorView) {
    const key = this.key(uri), known = this.background.get(key), doc = view.state.doc;
    if (known) { this.replace(known, doc); this.background.delete(key); }
    const file = { uri, languageId, version: known?.version ?? this.next(uri), doc, view, getView: () => view };
    this.files.push(file);
    if (!known) this.client.didOpen(file);
  }
  closeFile(uri: string, view: EditorView) {
    const file = this.files.find(open => open.uri === uri && open.view === view);
    if (!file) return;
    this.files = this.files.filter(open => open !== file);
    const key = this.key(uri);
    // The document may be slightly behind here; the syncDocuments call after a tab switch catches up.
    if (this.unsaved.has(key)) this.background.set(key, { uri, languageId: file.languageId, version: file.version, doc: file.doc });
    else this.client.didClose(uri);
  }
  /** Returns whether the server was told anything. */
  setUnsaved(documents: { uri: string; languageId: string; doc: Text }[]) {
    let changed = false;
    this.unsaved = new Set(documents.map(item => this.key(item.uri)));
    for (const [key, file] of this.background) {
      if (this.unsaved.has(key)) continue;
      this.background.delete(key); this.client.didClose(file.uri); changed = true;
    }
    for (const { uri, languageId, doc } of documents) {
      if (this.getFile(uri)) continue;
      const known = this.background.get(this.key(uri));
      if (known) { changed = this.replace(known, doc) || changed; continue; }
      const file = { uri, languageId, version: this.next(uri), doc };
      this.background.set(this.key(uri), file); this.client.didOpen({ ...file, getView: () => null }); changed = true;
    }
    return changed;
  }
  private replace(file: Background, doc: Text) {
    if (file.doc.eq(doc)) return false;
    file.doc = doc; file.version = this.next(file.uri);
    this.client.notification('textDocument/didChange', {
      textDocument: { uri: file.uri, version: file.version }, contentChanges: [{ text: doc.toString() }],
    });
    return true;
  }
}

/** Some servers, including TypeScript 7, report diagnostics only when asked; the library never asks. */
const pullDiagnostics = ViewPlugin.fromClass(class {
  private timer = 0;
  constructor(private view: EditorView) { this.schedule(); }
  update(update: ViewUpdate) { if (update.docChanged) this.schedule(); }
  destroy() { clearTimeout(this.timer); this.timer = -1; }
  schedule() { clearTimeout(this.timer); this.timer = window.setTimeout(() => void this.pull(), DIAGNOSTIC_DELAY); }
  private async pull() {
    const plugin = LSPPlugin.get(this.view);
    if (!plugin?.client.serverCapabilities?.diagnosticProvider) return;
    plugin.client.sync();
    const doc = this.view.state.doc;
    try {
      const report = await plugin.client.request<object, Report>('textDocument/diagnostic', { textDocument: { uri: plugin.uri } });
      // After an edit or tab switch these positions are wrong; the edit has scheduled another request.
      if (this.timer === -1 || this.view.state.doc !== doc || report?.kind !== 'full') return;
      const severities = ['error', 'warning', 'info', 'hint'] as const;
      this.view.dispatch(setDiagnostics(this.view.state, (report.items ?? []).map(item => ({
        from: offset(doc, item.range.start), to: offset(doc, item.range.end),
        severity: severities[(item.severity ?? 1) - 1] ?? 'error', message: item.message,
      }))));
    } catch { /* Superseded, timed out or stopped. The next edit asks again. */ }
  }
});

function offset(doc: Text, position: Position) {
  if (position.line >= doc.lines) return doc.length;
  const line = doc.line(position.line + 1);
  return Math.min(line.to, line.from + position.character);
}

/** Hover text comes from code and its dependencies: keep formatting, drop anything that can act. */
const sanitizeHTML = (html: string) => DOMPurify.sanitize(html, {
  ALLOWED_TAGS: ['p', 'br', 'hr', 'pre', 'code', 'span', 'em', 'strong', 'del', 'ul', 'ol', 'li', 'blockquote', 'h1', 'h2', 'h3', 'h4', 'h5', 'h6', 'table', 'thead', 'tbody', 'tr', 'th', 'td'],
  ALLOWED_ATTR: ['class'], ALLOW_DATA_ATTR: false, ALLOW_ARIA_ATTR: false,
});

/** Orders writes to the server and answers the requests servers make of a client. */
function createTransport(failed: (reason: string) => void) {
  const handlers = new Set<(message: string) => void>();
  let open = true, queued = 0, tail = Promise.resolve();
  const fail = (reason: string) => { if (open) { open = false; failed(reason); } };
  const write = (data: string) => {
    if (queued + data.length > MAX_QUEUED) { fail('The language server is not keeping up.'); return; }
    queued += data.length;
    tail = tail.then(async () => { if (open) await invoke('language_write', { data }); })
      .catch(error => fail(messageOf(error))).finally(() => { queued -= data.length; });
  };
  const answers: Record<string, (params: any) => unknown> = {
    'client/registerCapability': () => null,
    'client/unregisterCapability': () => null,
    'window/workDoneProgress/create': () => null,
    'workspace/configuration': params => (params?.items ?? []).map(() => null),
    'workspace/applyEdit': () => ({ applied: false, failureReason: 'Not supported by this editor.' }),
  };
  const transport: Transport = {
    send(message) {
      if (open) write(message);
      // Requests must fail at once; a notification to a stopped server has nobody to tell.
      else if ('id' in JSON.parse(message)) throw new Error('The language server is not running.');
    },
    subscribe: handler => void handlers.add(handler),
    unsubscribe: handler => void handlers.delete(handler),
  };
  return {
    transport,
    receive(message: string) {
      if (!open) return;
      let value: { id?: unknown; method?: string; params?: unknown };
      try { value = JSON.parse(message); } catch { fail('The language server sent an invalid message.'); return; }
      if (value.method === EXITED) { fail('The language server stopped unexpectedly.'); return; }
      const answer = value.id !== undefined && value.method ? answers[value.method] : undefined;
      if (answer) { write(JSON.stringify({ jsonrpc: '2.0', id: value.id, result: answer(value.params) })); return; }
      for (const handler of handlers) handler(message);
    },
    close() { open = false; },
  };
}

/**
 * Start the configured server for `root`. Rejects, with nothing left running, if it cannot start.
 * `onOpen` receives a workspace-relative path and a 1-based line when a definition is in another file.
 */
export async function createLanguage(root: string, notice: (message: string) => void, onOpen: (path: string, line?: number) => void): Promise<Language> {
  const files = paths(root);
  let ready = false, stopping: Promise<void> | undefined;
  let rejectStart: (error: Error) => void = () => {};
  const startFailed = new Promise<never>((_, reject) => { rejectStart = reject; });
  startFailed.catch(() => {});

  const channel = createTransport(reason => {
    void disconnect();
    if (ready) notice(`${reason} Language support is off.`); else rejectStart(new Error(reason));
  });

  const goToDefinition = (view: EditorView) => {
    const plugin = LSPPlugin.get(view);
    if (!plugin?.client.serverCapabilities?.definitionProvider) return false;
    plugin.client.sync();
    const doc = view.state.doc;
    plugin.client.request<object, Location | Location[] | null>('textDocument/definition', {
      textDocument: { uri: plugin.uri }, position: plugin.toPosition(view.state.selection.main.head),
    }).then(result => {
      if (LSPPlugin.get(view) !== plugin || view.state.doc !== doc) return;
      const found = Array.isArray(result) ? result[0] : result;
      if (!found) { notice('No definition found.'); return; }
      const [uri, range] = 'targetUri' in found ? [found.targetUri, found.targetSelectionRange] : [found.uri, found.range];
      if (files.key(uri) === files.key(plugin.uri)) {
        view.dispatch({ selection: { anchor: offset(doc, range.start) }, scrollIntoView: true, userEvent: 'select.definition' });
        return;
      }
      const path = files.relative(uri);
      if (path === null) notice('The definition is outside this folder.'); else onOpen(path, range.start.line + 1);
    }).catch(error => notice(`Could not find the definition: ${messageOf(error)}`));
    return true;
  };

  const pull: LSPClientExtension = {
    clientCapabilities: { textDocument: { diagnostic: { dynamicRegistration: false } } },
    editorExtension: pullDiagnostics,
  };
  // The library's rename and find-references are left out on purpose: both silently skip files that
  // are not open, so a rename would be applied to only part of the project.
  const client = new LSPClient({
    rootUri: files.root, timeout: REQUEST_TIMEOUT, sanitizeHTML,
    workspace: self => new OpenFiles(self, files.key),
    extensions: [
      serverCompletion(), hoverTooltips(), signatureHelp(), serverDiagnostics(), pull,
      keymap.of([...formatKeymap, { key: 'F12', run: goToDefinition, preventDefault: true }]),
    ],
  });

  function disconnect() {
    return stopping ??= (async () => {
      channel.close();
      // Not client.disconnect(): that leaves later requests waiting forever. Without capabilities the
      // features report themselves unavailable, and the closed transport rejects the rest.
      client.serverCapabilities = {};
      await null; // A failed write can happen inside an editor update, where dispatching is not allowed.
      for (const { view } of client.workspace.files as OpenFiles['files']) view.dispatch(setDiagnostics(view.state, []));
      await invoke('stop_language');
    })();
  }

  try {
    const output = new Channel<string>();
    output.onmessage = channel.receive;
    await Promise.race([invoke('start_language', { output }), startFailed]);
    client.connect(channel.transport);
    await Promise.race([client.initializing, startFailed]);
    ready = true;
  } catch (error) {
    await disconnect().catch(() => {});
    throw new Error(`Language support could not start: ${messageOf(error)}`);
  }
  const workspace = client.workspace as OpenFiles;
  const languageOf = (path: string) => LANGUAGES[/\.([^./\\]+)$/.exec(path)?.[1].toLowerCase() ?? ''];
  const recheck = () => { for (const { view } of workspace.files) view.plugin(pullDiagnostics)?.schedule(); };
  return {
    extension(path) {
      const id = languageOf(path);
      return id && !stopping ? client.plugin(files.uri(path), id) : [];
    },
    filesChanged(changed) {
      if (stopping || !changed.length) return;
      // Always "created". TypeScript 7 then looks at the disk, which also handles changed and missing
      // files and folders. "Changed" does nothing for a folder and "deleted" hides what still exists.
      const changes = changed.map(path => ({ uri: files.uri(path), type: 1 }));
      client.notification('workspace/didChangeWatchedFiles', { changes });
      recheck();
    },
    syncDocuments(documents) {
      if (stopping) return;
      const supported = documents.flatMap(({ path, doc }) => {
        const languageId = languageOf(path);
        return languageId ? [{ uri: files.uri(path), languageId, doc }] : [];
      });
      if (workspace.setUnsaved(supported)) recheck();
    },
    disconnect,
  };
}
