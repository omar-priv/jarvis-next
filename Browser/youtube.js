(async()=>{
 const url=new URL(location.href),query=url.searchParams.get('search_query');
 if(!query||!/^#jarvis=[a-f0-9-]{36}$/.test(url.hash))return;
 const id=url.hash.slice(8);
 const words=s=>s.toLowerCase().normalize('NFKC').replace(/[أإآ]/g,'ا').replace(/[ة]/g,'ه').replace(/ى/g,'ي').replace(/[ً-ْـ]/g,'').split(/[^\p{L}\p{N}]+/u).map(w=>w.length>3&&w.startsWith('ال')?w.slice(2):w).filter(Boolean);
 const wanted=words(query);
 const minScore=wanted.length>=2?.5:.6;
 function pick(){
 const links=[...document.querySelectorAll('ytd-video-renderer a#video-title[href],ytd-video-renderer a#video-title-link[href]')];
 return links.slice(0,14).map(el=>{
 let u;try{u=new URL(el.href)}catch{return null}
 if(u.origin!==url.origin||u.pathname!=='/watch'||!u.searchParams.get('v')||el.closest('ytd-ad-slot-renderer,ytd-promoted-video-renderer,[hidden]'))return null;
 const row=el.closest('ytd-video-renderer');
 const text=words((el.textContent||el.title)+' '+(row?.querySelector('ytd-channel-name')?.textContent||''));
 const matched=wanted.filter(w=>text.includes(w)||(w.length>=3&&text.some(t=>t.includes(w)||w.includes(t)&&t.length>=3))).length;
 const score=matched/Math.max(1,wanted.length);
 return score>=minScore?{el,score,href:el.href}:null;
 }).filter(Boolean).sort((a,b)=>b.score-a.score)[0];
 }
 let verifyFails=0;
 for(let i=0;i<75;i++){
 await new Promise(r=>setTimeout(r,400));
 if(location.href!==url.href)return;
 const best=pick();if(!best||document.hidden)continue;
 if(!await chrome.runtime.sendMessage({op:'verify',id,query}).catch(()=>false)){if(++verifyFails>=3)return;continue}
 if(location.href!==url.href||document.hidden||!best.el.isConnected||best.el.href!==best.href||pick()?.el!==best.el)return;
 best.el.click();return;
 }
})();
