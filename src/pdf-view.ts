import {getDocument,GlobalWorkerOptions,type PDFDocumentProxy,type RenderTask} from 'pdfjs-dist';
import worker from 'pdfjs-dist/build/pdf.worker.min.mjs?url';
GlobalWorkerOptions.workerSrc=worker;
/** Local, canvas-only PDF viewing. No annotations, actions or pdfDoc scripts are mounted. */
export async function renderPdf(parent:HTMLElement,bytes:Uint8Array,notice:(message:unknown,error?:boolean)=>void){
 const host=document.createElement('section');host.className='pdf-view';
 const controls=document.createElement('div');controls.className='pdf-controls';
 const previous=document.createElement('button'),next=document.createElement('button'),zoomOut=document.createElement('button'),zoomIn=document.createElement('button'),status=document.createElement('span');
 previous.textContent='Previous page';next.textContent='Next page';zoomOut.textContent='−';zoomOut.setAttribute('aria-label','Zoom out');zoomIn.textContent='+';zoomIn.setAttribute('aria-label','Zoom in');status.setAttribute('role','status');
 controls.append(previous,status,next,zoomOut,zoomIn);const canvas=document.createElement('canvas');canvas.setAttribute('aria-label','PDF page');const error=document.createElement('p');error.setAttribute('role','alert');host.append(controls,error,canvas);parent.append(host);
 let pdfDoc:PDFDocumentProxy|undefined,rendering:RenderTask|undefined,pageNumber=1,zoom=1,serial=0,disposed=false,queue=Promise.resolve();
 const loading=getDocument({data:bytes.slice(),disableAutoFetch:true,disableStream:true,useSystemFonts:true,isOffscreenCanvasSupported:false});
 const update=()=>{previous.disabled=!pdfDoc||pageNumber<=1;next.disabled=!pdfDoc||pageNumber>=pdfDoc.numPages;zoomOut.disabled=zoom<=0.5;zoomIn.disabled=zoom>=3;status.textContent=pdfDoc?`Page ${pageNumber} of ${pdfDoc.numPages} · ${Math.round(zoom*100)}%`:'Loading PDF…';};
 const render=()=>{
  const own=++serial,wanted=pageNumber,scale=zoom;rendering?.cancel();update();
  queue=queue.catch(()=>{}).then(async()=>{
   if(disposed||own!==serial||!pdfDoc)return;
   const page=await pdfDoc.getPage(wanted);if(disposed||own!==serial){page.cleanup();return;}
   const base=page.getViewport({scale});const limit=Math.min(1,4096/base.width,4096/base.height,Math.sqrt(8_000_000/(base.width*base.height)));const viewport=page.getViewport({scale:scale*limit});
   canvas.width=Math.max(1,Math.floor(viewport.width));canvas.height=Math.max(1,Math.floor(viewport.height));canvas.style.maxWidth='100%';canvas.style.height='auto';
   try{rendering=page.render({canvas,viewport});await rendering.promise;if(!disposed&&own===serial)error.textContent='';}
   finally{rendering=undefined;page.cleanup();}
  }).catch(e=>{if(!disposed&&own===serial&&e?.name!=='RenderingCancelledException'){error.textContent=`Could not render PDF: ${e}`;notice(error.textContent,true);}});
 };
 previous.onclick=()=>{if(pageNumber>1){pageNumber--;render();}};next.onclick=()=>{if(pdfDoc&&pageNumber<pdfDoc.numPages){pageNumber++;render();}};zoomOut.onclick=()=>{zoom=Math.max(.5,zoom-.25);render();};zoomIn.onclick=()=>{zoom=Math.min(3,zoom+.25);render();};
 update();
 const destroy=()=>{if(disposed)return;disposed=true;serial++;rendering?.cancel();void loading.destroy().catch(()=>{});canvas.width=canvas.height=0;host.remove();};
 // Resolve controls immediately: callers can destroy while parsing is in flight.
 void loading.promise.then(pdf=>{if(disposed){void loading.destroy();return;}pdfDoc=pdf;render();}).catch(e=>{if(!disposed){error.textContent=`Could not open PDF: ${e}`;notice(error.textContent,true);update();}});
 return {destroy};
}
