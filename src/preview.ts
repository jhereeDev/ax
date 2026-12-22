import { marked } from 'marked';
import DOMPurify from 'dompurify';
DOMPurify.addHook('uponSanitizeAttribute', (_node, data) => {
  if (data.attrName === 'src' && !/^data:image\/(png|jpeg|gif|webp);base64,/i.test(data.attrValue)) data.keepAttr = false;
});
const escape = (value: string) => value.replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]!);
function csv(text: string) {
  const rows: string[][] = []; let row: string[] = [], cell = '', quoted = false;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === '"') { if (quoted && text[i + 1] === '"') { cell += '"'; i++; } else quoted = !quoted; }
    else if (!quoted && (c === ',' || c === '\n')) {
      row.push(cell); cell = '';
      if (row.length > 200) throw new Error('CSV preview is limited to 200 columns.');
      if (c === '\n') { rows.push(row); row = []; if (rows.length > 1000) throw new Error('CSV preview is limited to 1,000 rows.'); }
    } else if (c !== '\r' || quoted) cell += c;
  }
  row.push(cell); if (row.length > 1 || cell) rows.push(row);
  return `<table>${rows.map(r => `<tr>${r.map(c => `<td>${escape(c)}</td>`).join('')}</tr>`).join('')}</table>`;
}
export function renderPreview(frame: HTMLIFrameElement, path: string, text: string) {
  text = text.replace(/^\uFEFF/, '');
  let body = '';
  try {
    if (new TextEncoder().encode(text).length > 200 * 1024) throw new Error('Preview is limited to 200 KiB. The source remains available in the editor.');
    if (/\.(md|markdown)$/i.test(path)) body = marked.parse(text, { async: false });
    else if (/\.(html?|svg)$/i.test(path)) body = text;
    else if (/\.csv$/i.test(path)) body = csv(text);
    else body = `<pre>${escape(/\.json$/i.test(path) ? JSON.stringify(JSON.parse(text), null, 2) : text)}</pre>`;
  } catch (e) { body = `<p>${escape(String(e))}</p>`; }
  const safe = DOMPurify.sanitize(body, { FORBID_TAGS: ['script', 'iframe', 'object', 'embed', 'base', 'meta', 'link', 'form'], FORBID_ATTR: ['href', 'xlink:href', 'target', 'srcset', 'action', 'formaction'], ADD_TAGS: ['style'] });
  frame.srcdoc = `<!doctype html><html><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src 'none'; base-uri 'none'; form-action 'none'; frame-src 'none'; navigate-to 'none'"><style>body{font:14px/1.6 system-ui,sans-serif;margin:24px;color:#24292f;background:#fff;overflow-wrap:anywhere}pre{white-space:pre-wrap;background:#f3f4f5;padding:12px}code{font-family:Consolas,monospace}table{border-collapse:collapse}td,th{border:1px solid #bbb;padding:6px 10px}img,svg{max-width:100%}blockquote{border-left:3px solid #aaa;padding-left:14px;color:#555}a{color:#0969da}</style></head><body>${safe}</body></html>`;
}
