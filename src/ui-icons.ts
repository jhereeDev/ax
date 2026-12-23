// Small, local SVG set. All controls use the same 16 px, 1.5 stroke geometry.
const paths:Record<string,string>={
 plus:'M8 3v10M3 8h10',minimize:'M3 8h10',maximize:'M3.5 3.5h9v9h-9Z',window:'M3 5.5h8v8H3ZM5.5 5.5v-3h8v8H11',spark:'M8 1.5 9.6 6.4 14.5 8 9.6 9.6 8 14.5 6.4 9.6 1.5 8 6.4 6.4Z',send:'M14 2 7 9M14 2 9.5 14 7 9 2 6.5Z',undo:'M3 7h6.5a3.5 3.5 0 0 1 0 7H6M6 4 3 7l3 3',up:'m3 10 5-5 5 5',clock:'M8 4.5V8l2.5 1.5M14 8A6 6 0 1 1 2 8a6 6 0 0 1 12 0',swap:'M3 5.5h9L9.5 3M13 10.5H4L6.5 13',branch:'M5 5.5v5M5 5.5a1.5 1.5 0 1 0 0-3 1.5 1.5 0 0 0 0 3ZM5 13.5a1.5 1.5 0 1 0 0-3 1.5 1.5 0 0 0 0 3ZM11 6.5a1.5 1.5 0 1 0 0-3 1.5 1.5 0 0 0 0 3ZM11 6.5C11 9 8 8.5 5 10.5',close:'m4 4 8 8M12 4l-8 8',more:'M3 8h.01M8 8h.01M13 8h.01',
 search:'M10.5 10.5 14 14M12 7a5 5 0 1 1-10 0 5 5 0 0 1 10 0',
 refresh:'M13 5A5.5 5.5 0 1 0 13 11M13 1v4H9',
 collapse:'m4 5 4-3 4 3M4 11l4 3 4-3M2 8h12',
 chevron:'m6 3 5 5-5 5',down:'m3 6 5 5 5-5',
 file:'M9 2H3v12h10V6L9 2v4h4',folder:'M2 4h5l2 2h5v7H2V4Z',folderOpen:'M2 12V3h5l2 2h4v2M2 13l2-5h11l-2 5H2Z',
 code:'m5 5-3 3 3 3m6-6 3 3-3 3M9 3 7 13',image:'M2 2h12v12H2V2Zm0 9 4-4 3 3 2-2 3 3M11 5h.01',
 settings:'M2 4.5h6.5M11.5 4.5H14M2 11.5h2.5M7.5 11.5H14M10 3v3M6 10v3',
 sidebar:'M3.5 2.5h9a1.5 1.5 0 0 1 1.5 1.5v8a1.5 1.5 0 0 1-1.5 1.5h-9A1.5 1.5 0 0 1 2 12V4a1.5 1.5 0 0 1 1.5-1.5ZM6.5 2.5v11M4 5.5h.5M4 8h.5',panel:'M3.5 2.5h9a1.5 1.5 0 0 1 1.5 1.5v8a1.5 1.5 0 0 1-1.5 1.5h-9A1.5 1.5 0 0 1 2 12V4a1.5 1.5 0 0 1 1.5-1.5ZM2 9.5h12M4.5 11.5h2',split:'M3.5 2.5h9a1.5 1.5 0 0 1 1.5 1.5v8a1.5 1.5 0 0 1-1.5 1.5h-9A1.5 1.5 0 0 1 2 12V4a1.5 1.5 0 0 1 1.5-1.5ZM8 2.5v11',stop:'M4 4h8v8H4Z',terminal:'m3 4 4 4-4 4m6 0h4',git:'M5 4v6a3 3 0 0 0 6 0V5M5 2v2m6-1v2',check:'m3 8 3 3 7-7',save:'M3 2h9l2 2v10H2V2h1ZM5 2v4h6V2M5 14V9h6v5',lock:'M4 7h8v7H4V7Zm1 0V4a3 3 0 0 1 6 0v3',
};
export function uiIcon(name:string){const svg=document.createElementNS('http://www.w3.org/2000/svg','svg');svg.setAttribute('viewBox','0 0 16 16');svg.setAttribute('width','16');svg.setAttribute('height','16');svg.setAttribute('fill','none');svg.setAttribute('stroke','currentColor');svg.setAttribute('stroke-width','1.5');svg.setAttribute('stroke-linecap','round');svg.setAttribute('stroke-linejoin','round');svg.setAttribute('aria-hidden','true');svg.classList.add('ui-icon');const path=document.createElementNS(svg.namespaceURI,'path');path.setAttribute('d',paths[name]??paths.file);svg.append(path);return svg;}
export function iconButton(button:HTMLElement,name:string,label:string){button.replaceChildren(uiIcon(name));button.setAttribute('aria-label',label);button.title=label;button.classList.add('icon-button');}
