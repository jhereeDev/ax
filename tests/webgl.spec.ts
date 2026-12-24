import {test,expect} from '@playwright/test';
import {opened,say} from './shell-fixture';
// Software WebGL, so the GPU renderer is covered on machines without one.
test.use({launchOptions:{args:['--use-gl=angle','--use-angle=swiftshader','--enable-unsafe-swiftshader']}});
test('terminals draw with WebGL and fall back when the context is lost',async({page})=>{
 await opened(page,{accounts:1});await page.keyboard.press('F10');const term=page.locator('.xterm');await expect(term).toHaveAttribute('data-renderer','webgl');
 await page.evaluate(()=>{for(const c of document.querySelectorAll('canvas')){const gl=(c as HTMLCanvasElement).getContext('webgl2');gl?.getExtension('WEBGL_lose_context')?.loseContext();}});
 await expect(term).toHaveAttribute('data-renderer','dom',{timeout:8000});await say(page,0,'after loss');await expect(page.locator('.xterm-rows')).toContainText('after loss');
 });
