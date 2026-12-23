import {uiIcon} from './ui-icons';
/** File types as small coloured badges: readable at a glance, drawn locally, no icon font. */
const badges:Record<string,[string,string]>={
 ts:['TS','blue'],mts:['TS','blue'],cts:['TS','blue'],tsx:['TX','sky'],js:['JS','yellow'],mjs:['JS','yellow'],cjs:['JS','yellow'],jsx:['JX','yellow'],
 json:['{}','yellow'],jsonc:['{}','yellow'],html:['<>','orange'],htm:['<>','orange'],css:['#','sky'],scss:['#','pink'],vue:['V','green'],svelte:['S','orange'],
 rs:['RS','orange'],py:['PY','blue'],go:['GO','sky'],rb:['RB','red'],php:['PH','purple'],java:['JA','red'],kt:['KT','purple'],cs:['C#','purple'],c:['C','blue'],h:['H','purple'],cpp:['C+','blue'],lua:['LU','blue'],
 md:['M','sky'],markdown:['M','sky'],mdx:['M','yellow'],txt:['T','gray'],pdf:['PF','red'],csv:['CS','green'],sql:['DB','pink'],
 sh:['$','green'],bash:['$','green'],zsh:['$','green'],ps1:['>_','blue'],cmd:['>_','gray'],bat:['>_','gray'],
 toml:['TM','orange'],yaml:['YM','pink'],yml:['YM','pink'],xml:['<>','green'],
};
const folders:[RegExp,string][]=[[/^\.?(claude)$/i,'orange'],[/^\.?(codex|agents?)$/i,'green'],[/^(src|app|lib|projects)$/i,'blue'],[/^(docs?|references|journal|context)$/i,'sky'],[/^(tests?|spec|__tests__)$/i,'green'],[/^(scripts?|bin|tools|templates)$/i,'yellow'],[/^(assets|public|images?|inputs|media)$/i,'pink'],[/^(archives?|dist|build|target|node_modules|\.git.*|\.lean-ide-trash)$/i,'gray']];
export function fileIcon(name:string,folder=false,expanded=false):HTMLElement{
 const icon=document.createElement('span');icon.className='file-icon';icon.setAttribute('aria-hidden','true');
 const base=name.split(/[\\/]/).pop()??name,ext=base.split('.').pop()?.toLowerCase()??'';
 if(folder){icon.classList.add('folder',folders.find(([match])=>match.test(base))?.[1]??'purple');icon.append(uiIcon(expanded?'folderOpen':'folder'));return icon;}
 const svg=(glyph:string,color:string)=>{icon.classList.add(color);icon.append(uiIcon(glyph));return icon;};
 if(base.startsWith('.git'))return svg('git','orange');
 if(/^\.env/.test(base)||ext==='lock'||/lock\.(json|yaml)$/.test(base))return svg('lock',/^\.env/.test(base)?'yellow':'gray');
 if(/^(png|jpe?g|gif|webp|ico|svg)$/.test(ext))return svg('image','purple');
 if(/^licen[sc]e/i.test(base))return svg('check','green');
 const badge=base.includes('.')?badges[ext]:undefined;
 if(!badge)return svg('file','gray');
 // Drawn by CSS from the attribute, so the row's text stays exactly the file name.
 icon.classList.add('badge',badge[1]);icon.dataset.badge=badge[0];return icon;
}
