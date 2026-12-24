import {uiIcon} from './ui-icons';
export type Toast={text:string;tone?:'info'|'attention'|'done';action?:{label:string;run:()=>void}};
/** Short messages above the status bar. The status bar still holds the last notice, so nothing is lost. */
export function createToasts(){
 const host=document.createElement('div');host.id='toasts';host.setAttribute('role','status');host.setAttribute('aria-live','polite');document.body.append(host);
 return {show({text,tone='info',action}:Toast){
  while(host.childElementCount>=3)host.firstElementChild!.remove();
  const card=document.createElement('div');card.className='toast';card.dataset.tone=tone;
  const message=document.createElement('span');message.textContent=text;card.append(message);
  if(action){const button=document.createElement('button');button.textContent=action.label;button.onclick=()=>{card.remove();action.run();};card.append(button);}
  const close=document.createElement('button');close.className='icon-button';close.setAttribute('aria-label','Dismiss');close.append(uiIcon('close'));close.onclick=()=>card.remove();card.append(close);
  host.append(card);
  let timer=setTimeout(()=>card.remove(),tone==='attention'?12000:6000);
  card.onpointerenter=()=>clearTimeout(timer);card.onpointerleave=()=>{timer=setTimeout(()=>card.remove(),2500);};
 }};
}
