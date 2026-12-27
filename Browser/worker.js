chrome.action.onClicked.addListener(async tab=>{
 try{
  const {target}=await chrome.storage.session.get('target');
  if(target){
   const previous=await chrome.tabs.sendMessage(target,{op:'off'}).catch(()=>null);
   await chrome.storage.session.remove('target');
   if(target===tab.id&&previous?.ok)return;
  }
  if(!/^https?:/.test(tab.url)||tab.url.startsWith('http://127.0.0.1:8787/'))return;
  await chrome.scripting.executeScript({target:{tabId:tab.id},files:['labels.js']});
  await chrome.storage.session.set({target:tab.id});
  await chrome.action.setBadgeText({tabId:tab.id,text:''}).catch(()=>{});
 }catch{await chrome.action.setBadgeText({tabId:tab.id,text:'!'})}
});
async function post(path,fields){
 const r=await fetch('http://127.0.0.1:8787/extension/'+path,{method:'POST',body:new URLSearchParams(fields),signal:AbortSignal.timeout(8000)});
 const data=await r.json();if(!data.ok)throw Error();return data.message;
}
chrome.runtime.onMessage.addListener((msg,sender,reply)=>{
 (async()=>{
 if(msg.op==='verify'){
 let u;try{u=new URL(sender.url)}catch{return false}
 if(u.origin!=='https://www.youtube.com'||u.pathname!=='/results'||u.hash!=='#jarvis='+msg.id||u.searchParams.get('search_query')!==msg.query)return false;
 return (await post('verify',{id:msg.id,query:msg.query}))==='ok';
 }
 if(msg.op!=='tick')return false;
 const {target}=await chrome.storage.session.get('target');
 if(!target||target!==sender.tab?.id)return false;
 const raw=await post('poll',{});if(!raw)return true;
 const job=JSON.parse(raw);if(!job)return true;
 let result;
 try{
  result=await chrome.tabs.sendMessage(target,job);
 }catch(err){
  const msg=String(err?.message||err);
  if(/No tab|Receiving end does not exist/i.test(msg)){
   await chrome.storage.session.remove('target').catch(()=>{});
  }
  result={error:'تعذّر الوصول إلى التبويب المرقّم. أعد الضغط على أيقونة إضافة JARVIS.'};
 }
 await post('reply',{id:job.id,result:JSON.stringify(result)}).catch(()=>{});
 return true;
 })().then(reply,()=>reply(false));return true;
});
