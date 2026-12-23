import {test,expect} from '@playwright/test';
import {classify,acceptsMessage} from '../src/agent-status';
import {score} from '../src/palette';
const at=(screen:string,title='',progress=false)=>classify({screen,title,progress});
test('AI status follows markers the CLIs really show',()=>{
 // Captured from Claude Code 2.1.356 and Codex 0.179.0 without sending a prompt.
 expect(at('Trust this folder?\n❯ No, exit\n  Yes, I trust this folder\nenter to confirm · esc to cancel')).toBe('waiting');
 expect(at('','⠋ my-project')).toBe('working');
 expect(at('','[ ! ] Action Required | my-project')).toBe('waiting');
 expect(at('Would you like to run the following command?','⠙ my-project')).toBe('waiting');
 expect(at('✻ Thinking… (12s)')).toBe('working');
 expect(at('',"",true)).toBe('working');
 expect(at('❯ Try "how do I log an error?"\n  /snow to turn off','my-project')).toBe('ready');
 expect(at('* a plain list item\n• another one')).toBe('ready');
});
test('palette ranking prefers whole words and rejects non-matches',()=>{
 expect(score('grid','Arrange terminals in a grid')!).toBeGreaterThan(score('grid','Go right, idle')??0);
 expect(score('lai','Launch all AIs')).toBeGreaterThan(0);expect(score('zzz','Launch all AIs')).toBeUndefined();
});
test('code is only inserted into a visible message box',()=>{
 for(const screen of ['ready\n❯ ','────\n❯ Try "fix the bug"\n────\n  ? for shortcuts','› Ask Codex to do anything\n  gpt-6-astra · ~/dev','│ > │','❯ earlier message\n● Done.\n❯ '])expect(acceptsMessage(screen),screen).toBe(true);
 for(const screen of ['','Loading','Allow this command?\n❯ ','❯ earlier message\n❯ 1. Yes\n  2. No','› 1. Yes, proceed (y)\n  2. No','❯ No, exit\n  Yes, I trust this folder\nenter to confirm · esc to cancel','Some new kind of prompt'])expect(acceptsMessage(screen),screen).toBe(false);
});
