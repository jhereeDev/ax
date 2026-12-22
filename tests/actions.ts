import type {Page} from '@playwright/test';
export async function action(page:Page,id:string){
 const target=page.locator('#'+id);
 const summary=await target.evaluate(el=>{const menu=el.closest('details');return menu&&!menu.open?menu.querySelector('summary')?.id:null;});
 if(summary)await page.locator('#'+summary).click();
 await target.click();
}

export async function selectProfile(page:Page,id:string){const label=await page.locator('#profile option').evaluateAll((options,id)=>options.find(o=>(o as HTMLOptionElement).value===id)?.textContent,id);await page.locator('#profile-menu').click();await page.getByRole('menuitem',{name:label??id,exact:true}).click();}
