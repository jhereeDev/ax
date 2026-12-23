/** Recently opened folders. Windows share this list, so it is read again before every use. */
const KEY='ax.projects.v1',LIMIT=12;
export type Project={path:string;opened:number};
export const projectName=(path:string)=>path.replace(/[\\/]+$/,'').split(/[\\/]/).pop()||path;
/** A readable location: `~/dev/app · archlinux` for WSL, the plain path on Windows. */
export function projectPlace(path:string){
 const wsl=/^wsl:\/\/([^/]+)(\/.*)$/.exec(path);
 return wsl?`${wsl[2].replace(/^\/home\/[^/]+/,'~')} · ${wsl[1]}`:path.replace(/^\\\\\?\\/,'');
}
export function recentProjects():Project[]{
 try{
  const value:unknown=JSON.parse(localStorage.getItem(KEY)??'[]');
  if(!Array.isArray(value))return [];
  return value.filter((p):p is Project=>!!p&&typeof p.path==='string'&&p.path.length>0&&p.path.length<=4096&&Number.isFinite(p.opened)).slice(0,LIMIT);
 }catch{return [];}
}
const store=(items:Project[])=>{try{localStorage.setItem(KEY,JSON.stringify(items.slice(0,LIMIT)));}catch{/* Private storage can be unavailable; the list is a convenience. */}};
export const rememberProject=(path:string)=>store([{path,opened:Date.now()},...recentProjects().filter(p=>p.path!==path)]);
export const forgetProject=(path:string)=>store(recentProjects().filter(p=>p.path!==path));
