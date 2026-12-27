(()=>{
 if(globalThis.jarvisStop)globalThis.jarvisStop();
 const host=document.createElement('div');
 host.style.cssText='all:initial!important;position:fixed!important;inset:0!important;pointer-events:none!important;z-index:2147483647!important';
 const root=host.attachShadow({mode:'closed'});
 document.documentElement.append(host);
 const ids=new WeakMap(), shown=new Map();
 let counter=0, job=0;
 const name=e=>(e.getAttribute('aria-label')||e.innerText||e.placeholder||e.title||e.tagName).trim().slice(0,64);
 function visible(e){
  if(!e.isConnected||e.matches(':disabled,[aria-disabled=true],[inert],input[type=password],input[type=file]'))return;
  const r=e.getBoundingClientRect();
  if(!r.width||!r.height||r.bottom<=0||r.top>=innerHeight||r.right<=0||r.left>=innerWidth||getComputedStyle(e).opacity==='0')return;
  const at=document.elementFromPoint((Math.max(0,r.left)+Math.min(innerWidth,r.right))/2,(Math.max(0,r.top)+Math.min(innerHeight,r.bottom))/2);
  if(at&&e.contains(at))return r;
 }
 function paint(){
  job=0;shown.clear();root.replaceChildren();
  const nodes=document.querySelectorAll('a[href],button,input,textarea,select,summary,[role=button],[role=link],[role=tab],[role=checkbox],[contenteditable=true]');
  let inspected=0;
  for(const el of nodes){
   if(shown.size>=100||++inspected>2000)break;
   const r=visible(el);if(!r)continue;
   const sig=name(el)+'|'+(el.href||'')+'|'+el.type;
   if(ids.get(el)?.sig!==sig)ids.set(el,{sig,ref:'A'+(++counter)});
   const ref=ids.get(el).ref;
   const label=document.createElement('span');
   label.textContent=ref;
   label.style.cssText='position:absolute;color:#101414;background:#ffda62;border:1px solid #171711;border-radius:4px;padding:1px 4px;font:bold 12px/16px monospace;direction:ltr;left:'+Math.max(0,Math.min(innerWidth-48,r.left))+'px;top:'+Math.max(0,r.top-9)+'px';
   root.append(label);shown.set(ref,el);
  }
 }
 function schedule(){if(!job&&!document.hidden)job=setTimeout(paint,350)}
 const observer=new MutationObserver(schedule);
 observer.observe(document.documentElement,{subtree:true,childList:true,attributes:true,attributeFilter:['disabled','hidden','href','aria-label','class']});
 function receive(m,_,reply){
  if(m.op==='off'){stop();reply({ok:true});return}
  clearTimeout(job);paint();
  if(m.op==='list'){reply({items:[...shown].map(([ref,e])=>[ref,name(e)])});return}
  const e=shown.get(m.ref);
  if(m.op!=='click'||!e||!visible(e)||document.hidden||!document.hasFocus())return reply({error:'تغيّرت الصفحة أو العنصر غير ظاهر. راجع الرقم.'});
  if(!confirm('JARVIS • '+m.ref+'\n'+name(e)+'\nهل تريد تفعيل هذا العنصر؟'))return reply({error:'أُلغي الضغط.'});
  paint();
  if(shown.get(m.ref)!==e||!document.hasFocus())return reply({error:'تغيّر العنصر.'});
  e.focus();e.click();reply({ok:true});
 }
 let polling=false;const tick=setInterval(async()=>{if(polling||document.hidden)return;polling=true;try{await chrome.runtime.sendMessage({op:"tick"})}catch{}finally{polling=false}},950);
 function stop(){
  clearInterval(tick);
  observer.disconnect();clearTimeout(job);host.remove();chrome.runtime.onMessage.removeListener(receive);
  removeEventListener('scroll',schedule,true);removeEventListener('resize',schedule);
  removeEventListener('pagehide',stop);delete globalThis.jarvisStop;
 }
 globalThis.jarvisStop=stop;
 addEventListener('scroll',schedule,true);addEventListener('resize',schedule);addEventListener('pagehide',stop);
 chrome.runtime.onMessage.addListener(receive);paint();
})();
