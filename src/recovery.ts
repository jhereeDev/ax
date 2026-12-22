import {invoke} from '@tauri-apps/api/core';
export type Recovery={version:1;root:string;active:string;tabs:{path:string;baseline:string;text:string;dirty:boolean}[]};
export type RecoveryLoad={kind:'none'}|{kind:'valid';value:Recovery}|{kind:'invalid';error:string};
export function createRecovery(snapshot:()=>Recovery|undefined,notice:(s:unknown,error?:boolean)=>void){
 let timer=0,deadline=0;let pending:Promise<void>=Promise.resolve();let suspended=true;
 const flush=()=>{
  clearTimeout(timer);clearTimeout(deadline);timer=deadline=0;
  if(suspended)return pending;
  const data=snapshot();if(!data)return pending;
  const text=JSON.stringify(data);
  if(new TextEncoder().encode(text).length>32*1024*1024){const error=new Error('Draft recovery exceeds 32 MiB. Save files to reduce unsaved data.');notice(error,true);return Promise.reject(error);}
  pending=pending.catch(()=>{}).then(()=>invoke<void>('write_recovery',{text}));
  return pending;
 };
 const background=()=>{void flush().catch(e=>notice(`Draft recovery failed: ${e}`,true));};
 return {
  load:async():Promise<RecoveryLoad>=>{
   try{
    const data=await invoke<{text:string}>('read_recovery');if(!data.text)return {kind:'none'};
    const value=JSON.parse(data.text);
    if(value.version!==1||typeof value.root!=='string'||!value.root||typeof value.active!=='string'||!Array.isArray(value.tabs)||value.tabs.length>12)throw Error('Invalid workspace recovery snapshot.');
    for(const tab of value.tabs)if(typeof tab.path!=='string'||typeof tab.baseline!=='string'||typeof tab.text!=='string'||typeof tab.dirty!=='boolean')throw Error('Invalid draft in recovery snapshot.');
    return {kind:'valid',value};
   }catch(e){return {kind:'invalid',error:String(e)};}
  },
  archive:()=>invoke<string|null>('archive_user_file',{recovery:true}),
  enable:()=>{suspended=false;},
  suspend:()=>{suspended=true;clearTimeout(timer);clearTimeout(deadline);timer=deadline=0;},
  discard:async()=>{
   suspended=true;clearTimeout(timer);clearTimeout(deadline);timer=deadline=0;
   // Drain queued writes before deleting, so a delayed snapshot cannot resurrect discarded drafts.
   await pending.catch(()=>{});
   await invoke<void>('write_recovery',{text:''});
  },
  schedule:()=>{if(suspended)return;clearTimeout(timer);timer=window.setTimeout(background,500);if(!deadline)deadline=window.setTimeout(background,3000);},
  flush
 };
}
