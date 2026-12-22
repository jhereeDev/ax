// Small, local SVG set. All controls use the same 16 px, 1.5 stroke geometry.
const paths:Record<string,string>={
 plus:'M8 3v10M3 8h10',close:'m4 4 8 8M12 4l-8 8',more:'M3 8h.01M8 8h.01M13 8h.01',
 search:'M10.5 10.5 14 14M12 7a5 5 0 1 1-10 0 5 5 0 0 1 10 0',
 refresh:'M13 5A5.5 5.5 0 1 0 13 11M13 1v4H9',
 collapse:'m4 5 4-3 4 3M4 11l4 3 4-3M2 8h12',
 chevron:'m6 3 5 5-5 5',down:'m3 6 5 5 5-5',
 file:'M9 2H3v12h10V6L9 2v4h4',folder:'M2 4h5l2 2h5v7H2V4Z',folderOpen:'M2 12V3h5l2 2h4v2M2 13l2-5h11l-2 5H2Z',
 code:'m5 5-3 3 3 3m6-6 3 3-3 3M9 3 7 13',image:'M2 2h12v12H2V2Zm0 9 4-4 3 3 2-2 3 3M11 5h.01',
 settings:'M6 2h4l.5 2 2 .5 1.5 3-1.5 1.5v2l-3 2L8 12l-2 1-3-2V9L1.5 7.5 3 4.5 5 4l1-2ZM10.5 8a2.5 2.5 0 1 1-5 0 2.5 2.5 0 0 1 5 0',
 sidebar:'M2 2h12v12H2V2ZM6 2v12',panel:'M2 2h12v12H2V2ZM2 10h12',split:'M2 2h12v12H2V2ZM8 2v12',stop:'M4 4h8v8H4Z',terminal:'m3 4 4 4-4 4m6 0h4',git:'M5 4v6a3 3 0 0 0 6 0V5M5 2v2m6-1v2',check:'m3 8 3 3 7-7',save:'M3 2h9l2 2v10H2V2h1ZM5 2v4h6V2M5 14V9h6v5',lock:'M4 7h8v7H4V7Zm1 0V4a3 3 0 0 1 6 0v3',
};
export function uiIcon(name:string){const svg=document.createElementNS('http://www.w3.org/2000/svg','svg');svg.setAttribute('viewBox','0 0 16 16');svg.setAttribute('width','16');svg.setAttribute('height','16');svg.setAttribute('fill','none');svg.setAttribute('stroke','currentColor');svg.setAttribute('stroke-width','1.5');svg.setAttribute('stroke-linecap','round');svg.setAttribute('stroke-linejoin','round');svg.setAttribute('aria-hidden','true');svg.classList.add('ui-icon');const path=document.createElementNS(svg.namespaceURI,'path');path.setAttribute('d',paths[name]??paths.file);svg.append(path);return svg;}
export function iconButton(button:HTMLElement,name:string,label:string){button.replaceChildren(uiIcon(name));button.setAttribute('aria-label',label);button.title=label;button.classList.add('icon-button');}
