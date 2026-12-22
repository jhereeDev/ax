import {uiIcon} from './ui-icons';
export function fileIcon(name:string,folder=false,expanded=false):HTMLElement{
 const icon=document.createElement('span');icon.className='file-icon';icon.setAttribute('aria-hidden','true');
 const ext=name.split('.').pop()?.toLowerCase()??'';let glyph='file',color='gray';
 if(folder){glyph=expanded?'folderOpen':'folder';color='folder';}
 else if(name.startsWith('.git')){glyph='git';color='orange';}
 else if(/^(png|jpe?g|gif|webp|ico|svg)$/.test(ext)){glyph='image';color='purple';}
 else if(/^(ts|tsx|js|jsx|html?|css|rs|py|json)$/.test(ext)){glyph='code';color=/^js/.test(ext)?'yellow':/^html|rs/.test(ext)?'orange':'blue';}
 else if(/^(sh|ps1|cmd|bat)$/.test(ext)){glyph='terminal';color='green';}
 else if(/^(toml|yaml|yml)$/.test(ext)){glyph='settings';}
 else if(ext==='lock')glyph='lock';
 else if(/^(md|markdown)$/.test(ext))color='blue';
 else if(ext==='pdf')color='red';
 icon.classList.add(color);icon.append(uiIcon(glyph));return icon;
}
