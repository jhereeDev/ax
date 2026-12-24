/**
 * What an AI terminal is doing, read only from what the CLI itself shows. Output volume is not a signal:
 * an idle CLI can animate forever, and a working one can stay silent.
 */
export type AgentStatus='starting'|'working'|'waiting'|'ready'|'exited';
export const statusLabel:Record<AgentStatus,string>={starting:'Starting',working:'Working',waiting:'Needs you',ready:'Ready',exited:'Stopped'};
const SPINNER_TITLE=/^\s*[\u2801-\u28ff]/;
const ACTION_TITLE=/action required/i;
/** Footers and questions of approval, trust and choice prompts. */
const QUESTION=/enter to confirm|press enter to (?:confirm|continue)|do you want to (?:proceed|allow|continue|make|create|use|run)|would you like to (?:proceed|run|make|grant)|\[y\/n\]|\(y\/n\)|\b(?:allow|approve|grant|trust|proceed)\b[^\n]{0,120}\?\s*$|^\s*[│┃]?\s*[❯›]\s*\d+[.)]\s/im;
/** A verb with an ellipsis behind a spinner glyph, or the interrupt hint. */
const BUSY=/^\s*[·✢✳✶✻✽∗*•◦]\s+\S[^\n]{0,80}(?:…|\.\.\.)|esc to interrupt|ctrl\+c to interrupt/im;
/**
 * True only when the last marked line is the CLI's own message box. Menus reuse the same marker, so numbered
 * choices and any known question rule it out. Unknown screens count as not ready.
 */
export function acceptsMessage(screen:string){
 if(QUESTION.test(screen))return false;
 const marked=screen.split('\n').filter(line=>/^\s*[│┃]?\s*[❯›>](?:\s|$)/.test(line)).at(-1);
 return marked!==undefined&&!/[❯›>]\s*\d+[.)]\s/.test(marked);
}
export function classify(input:{title:string;screen:string;progress?:boolean}):AgentStatus{
 // A question outranks a spinner: some CLIs keep animating while they wait for an answer.
 if(ACTION_TITLE.test(input.title)||QUESTION.test(input.screen))return'waiting';
 if(SPINNER_TITLE.test(input.title)||input.progress||BUSY.test(input.screen))return'working';
 return'ready';
}
