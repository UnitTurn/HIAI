"use strict";

const $ = id => document.getElementById(id);
const all = s => [...document.querySelectorAll(s)];
const paths = {
  monitor:'M4 4h16a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2ZM12 17v4m-4 0h8',
  orbit:'M12 2a10 10 0 1 0 10 10m-10-4a4 4 0 1 0 4 4m-4 0L20 4m0 0h-4m4 0v4',
  tag:'M3 4v7l9 10 9-9-10-8H3zm5 4h.01',
  chart:'M3 4v16h18M8 15v-4m5 4V5m5 10V8',
  pause:'M8 5v14m8-14v14',
  expand:'M8 4H4v4m12-4h4v4M4 16v4h4m8 0h4v-4',
  shrink:'M4 8h4V4m8 0v4h4M4 16h4v4m8 0v-4h4',
  minus:'M5 12h14',
  focus:'M21 12h-4M7 12H3m9-9v4m0 10v4M4 12a8 8 0 1 0 16 0 8 8 0 1 0-16 0m7 0a1 1 0 1 0 2 0 1 1 0 0 0-2 0',
  left:'M15 6l-6 6 6 6',
  right:'M9 6l6 6-6 6',
  flight:'M2 12h17m-5-5 5 5-5 5',
  sendBack:'M14 5l6 6-6 6M20 11H10a6 6 0 0 0-6 6v2',
  grid:'M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h7v7h-7z',
  folderAdd:'M3 5h6l2 2h9a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1zM9 13h6m-3-3v6',
  plus:'M5 12h14M12 5v14',
  search:'M17 10a7 7 0 1 1-14 0 7 7 0 0 1 14 0Zm-2 5 6 6',
  chevronDown:'m6 9 6 6 6-6',
  pen:'m4 16 12-12a2 2 0 0 1 3 0l1 1a2 2 0 0 1 0 3L8 20l-5 1zM14 6l4 4',
  copy:'M9 9h11v12H9zM5 16H3V3h11v2',
  external:'M13 4h7v7M20 4 10 14M16 14v6H4V8h6',
  disconnect:'M4 4l16 16M13 6l2-2a4 4 0 0 1 6 6l-2 2M11 18l-2 2a4 4 0 0 1-6-6l2-2',
  settings:'M3 6h10m4 0h4M3 12h4m4 0h10M3 18h10m4 0h4M17 6a2 2 0 1 1-4 0 2 2 0 0 1 4 0ZM11 12a2 2 0 1 1-4 0 2 2 0 0 1 4 0ZM17 18a2 2 0 1 1-4 0 2 2 0 0 1 4 0Z',
  network:'M12 8v4M5 16v-4h14v4M9 3h6v5H9zM2 16h6v5H2zM16 16h6v5h-6z',
  list:'M9 5h12M9 12h12M9 19h12M3 5h1M3 12h1M3 19h1',
  history:'M3 12a9 9 0 1 0 3-6.7L3 8M3 3v5h5m4-1v5l3 2',
  power:'M12 2v10M6.3 5.4a9 9 0 1 0 11.4 0',
  folder:'M3 5h6l2 2h9a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1zM3 10h18',
  info:'M12 3a9 9 0 1 0 0 18 9 9 0 1 0 0-18M12 11v5m0-9v.1',
  person:'M12 4a4 4 0 1 0 0 8 4 4 0 1 0 0-8M4 21v-2a5 5 0 0 1 5-4h6a5 5 0 0 1 5 5v1',
  code:'m7 7-5 5 5 5M17 7l5 5-5 5m-4-13-4 16',
  pulse:'M2 12h5l3-8 4 16 3-8h5',
  relay:'M4 8h16m-4-4 4 4-4 4M20 16H4m4 4-4-4 4-4',
  play:'M7 4v16l13-8z',
  stop:'M6 6h12v12H6z',
  retry:'M4 3v6h6M20 21v-6h-6M4 9a8.5 8.5 0 0 1 16 0M4 15a8.5 8.5 0 0 0 16 0',
  arrow:'M4 12h15m-6-6 6 6-6 6',
  up:'M12 20V4m-7 7 7-7 7 7',
  ok:'m4 12 5 5 11-11',
  clock:'M12 3a9 9 0 1 0 0 18 9 9 0 1 0 0-18M12 7v5l3 2',
  lock:'M5 10h14v11H5zM8 10V7a4 4 0 0 1 8 0v3',
  close:'M5 5l14 14M19 5 5 19',
  message:'M4 4h16v13H9l-5 4zM8 9h8m-8 4h4'
};
const icon = key => '<svg viewBox="0 0 24 24" class="glyph" aria-hidden="true"><path d="'+paths[key]+'"/></svg>';
all('i[data-icon]').forEach(el=>el.innerHTML=icon(el.dataset.icon));
const esc = x => String(x??'').replace(/[&<>"']/g, ch=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[ch]));
// Eight original glyphs share the same family as the point clouds. Only the
// palette index and fixed geometry are used to construct their SVG.
const emblems=Array.from({length:8},(_,i)=>{
  const rings=Array.from({length:9},(_,j)=>{
    const angle=j*(8+3*i)+i*19;
    const a=20+4*Math.sin(.75*j+i),b=9+6*Math.cos(.56*j+i);
    return '<ellipse rx="'+a.toFixed(1)+'" ry="'+b.toFixed(1)+'" transform="rotate('+angle+')" opacity="'+(.35+.06*j).toFixed(2)+'"/>'
  }).join('');
  return '<div class="avatar t'+(i%4)+'"><svg viewBox="-30 -30 60 60" aria-hidden="true">'+
   '<g fill="none" stroke="currentColor" stroke-width="1.45">'+rings+'<circle r="25.5" stroke-dasharray="1 4" opacity=".8"/></g>'+
   '<circle r="3.1" fill="white"/><circle cx="19" cy="-12" r="1.9" fill="currentColor"/></svg></div>'
});
function avatar(i){return emblems[Math.max(0,i)%emblems.length]}
const statusNames={empty:'示例团队',invalid:'配置异常',draft:'待启动',starting:'握手中',verified:'验证通过',ready:'已就绪',reused:'已复用',idle:'待启动',failed:'启动失败',changed:'待同步',stopped:'已停用',bound:'已指定',sleeping:'休眠',offline:'已离线'};
const sleeping=m=>m?.mode==='native'&&m.phase==='sleeping'&&m.harness==='codex';
const reachable=m=>sleeping(m)||['ready','verified','reused'].includes(m?.phase);
const wakeHint='主动消息会尝试唤醒原会话';
function memberState(m){
  if(m.desktop_pending)return '待确认';
  if(m.mode==='native'&&m.phase==='ready'){
    return ({active:'工作中',idle:'空闲',present:'已连接'})[m.lifecycle]||statusNames.ready
  }
  return statusNames[m.phase]||'待启动'
}
function nativeCaption(m){
  return planLabel(m)+(m.mode==='native'?' · '+memberState(m):'')
}
const stamp=(ms,full=false)=>ms?new Date(ms).toLocaleString('zh-CN',{...(full?{month:'2-digit',day:'2-digit'}:{}),hour:'2-digit',minute:'2-digit',second:'2-digit',hour12:false}):'';
const asTime=(ms,full=false)=>'<time>'+esc(stamp(ms,full))+'</time>';
const token=location.hash.slice(1)||sessionStorage.getItem('hiai-access')||'';
if(location.hash){sessionStorage.setItem('hiai-access',token);history.replaceState(null,'',location.pathname)}
const headers={Authorization:'Bearer '+token};
let data,selected,originalText,toastId,mode='graph',filter='messages',pending='',streamReady=false,stopped=false,sequence=0;
const drafts=new Map();
// Keep a key only while a submission lacks a response. Never retry on a
// stream refresh. An explicit retry of the same draft can reuse its receipt.
const submissions=new Map();
const inFlight=new Map();
let activeProject='',shownTab='space';
const draftKey=(role)=>JSON.stringify([activeProject,data?.team.revision,role]);
const members=()=>data?.team?.members||[];
const current=()=>members().find(m=>m.role===selected);
const index=role=>members().findIndex(m=>m.role===role);
const label=role=>role==='operator'?'我':members().find(m=>m.role===role)?.title||role;
const provider=m=>m?.harness==='codex'?'Codex':m?.native_host==='agy'||m?.provision==='desktop'?'AGY 桌面':m?.phase==='needs_binding'?'AGY':'AGY CLI';
const isReady=()=>data?.team.state==='ready';
const busy=()=>!!pending||data?.busy;
function toast(msg){$('toast').textContent=msg;$('toast').hidden=false;clearTimeout(toastId);toastId=setTimeout(()=>$('toast').hidden=true,4100)}
function message(text){$('alert').textContent=text;$('alert').hidden=!text}
async function request(path,body,projectId){
  const h=projectId?{...headers,'X-HIAI-Project':projectId}:headers;
  const res=await fetch('/api/'+path,body===undefined?{headers:h}:{headers:{...h,'Content-Type':'application/json'},method:'POST',body:JSON.stringify(body)});
  if(res.status===403)throw Error('连接凭据失效。请使用本次 hiai ui 启动时给出的完整网址。');
  const result=await res.json().catch(()=>({error:'请求格式有误或服务暂不可用'}));
  if(!res.ok)throw Error(result.error||'请求失败');
  return result
}
// The wallpaper opens on an isolated origin. Do not pass the workbench
// credential, the current project or the opener's session storage to it.
async function boardLink(live){
  const open=$('openBoard'),copy=$('copyBoard');
  const version=boardLink.version=Symbol();
  const current=()=>boardLink.version===version && streamReady;
  function disable(why){
    open.removeAttribute('href');
    open.setAttribute('aria-disabled','true');
    open.tabIndex=-1;copy.disabled=true;copy.onclick=null;
    open.title=copy.title=why
  }
  disable(live?'正在获取只读链接':'工作台已断开');
  if(!live)return;
  try{
    const result=await request('board-link');
    if(!current())return;
    const text=result?.url;
    if(typeof text!=='string')throw Error();
    const match=/^http:\/\/127\.0\.0\.1(?::([0-9]{1,5}))?\/#([0-9a-fA-F]{32,128})$/.exec(text);
    if(!match||match[0]!==text||!token||match[2].toLowerCase()===token.toLowerCase())throw Error();
    const target=new URL(text);
    if(target.origin===location.origin||Number(match[1]||80)<1||target.port==='0')throw Error();
    open.href=target.href;
    open.title='在新标签页打开只读看板';
    open.setAttribute('aria-disabled','false');open.tabIndex=0;
    copy.title='复制看板链接 · 仅本机使用，关闭工作台服务后失效';
    copy.disabled=false;
    copy.onclick=async event=>{
      if(!event.isTrusted||!current()||copy.disabled)return;
      copy.disabled=true;
      try{
        await navigator.clipboard.writeText(target.href);
        if(current())toast('已复制看板链接，关闭工作台服务后失效')
      }catch{
        if(current())toast('请右键「只读看板」复制链接地址')
      }finally{
        if(current())copy.disabled=false
      }
    }
  }catch{
    if(current())disable('只读链接暂不可用，请刷新工作台')
  }
}
function connection(live){
  streamReady=live;
  if(!live)CommsStats.close();
  if(!live&&$('taskDesk')?.open)TaskDesk.close();
  if(!live&&$('collabDesk')?.open)Collab.close();
  if(!live&&$('coordDesk')?.open)Coord.close();
  boardLink(live);
  $('online').querySelector('em').className=live?'green':'red';
  $('online').querySelector('span').textContent=live?'本机在线':stopped?'服务已关闭':'已断开';
  $('exit').disabled=!live;
  $('spaceNew').disabled=$('spaceCreate').disabled=$('spaceAttach').disabled=$('newProject').disabled=$('attachProject').disabled=$('refreshProjects').disabled=!live;
  if(shownTab==='library' && catalog)renderLibrary();
  Gravity.connection(live)
}
async function events(){
  try{
    const r=await fetch('/api/events',{headers});
    if(!r.ok)throw Error('无法订阅团队变化');
    const reader=r.body.getReader();
    connection(true);
    const decoder=new TextDecoder();
    let buffer='';
    for(;;){
      const {done,value}=await reader.read();
      if(done){
        if(!stopped)message('工作台连接已关闭。重新打开工作台即可继续接收通信。');
        break
      }
      buffer=(buffer+decoder.decode(value,{stream:true})).replace(/\r\n/g,'\n');
      const parts=buffer.split('\n\n');
      buffer=parts.pop();
      if(parts.some(e=>/^data:\s*(ready|update)\s*$/m.test(e)))await refreshView();
      else {
        if(parts.some(e=>/^data:\s*usage\s*$/m.test(e)))CommsStats.usageChanged();
        if(parts.some(e=>/^data:\s*health\s*$/m.test(e)))OpsDesk.refresh()
      }
    }
  } catch(e) { if(!stopped)message('连接已断开。请刷新页面或重新打开本地控制台。') }
  finally{connection(false);if(data)controls()}
}
async function reload(){
  if(!activeProject||shownTab==='library')return;
  const id=++sequence;
  try{
    const d=await request('state',undefined,activeProject);
    if(id!==sequence||d.project_id!==activeProject)return;
    const changed=d.team.revision!==data?.team.revision||!d.team.members?.some(m=>m.role===selected);
    data=d;
    if(!current())selected=members()[0]?.role;
    render(changed)
  }catch(e){if(id===sequence)await projectUnavailable(e)}
}
async function action(params,done){
  if(!activeProject||shownTab==='library'||busy()||!streamReady)return;
  const project=activeProject;
  const sentDraft=params.body?draftKey(params.role):null;
  inFlight.set(project,params.action);
  pending=params.action;message('');render();
  try{
    const result=await request('action',params,project);
    const draft=sentDraft&&drafts.get(sentDraft);
    if(Comms.same(draft,params))drafts.delete(sentDraft);
    if(sentDraft&&submissions.get(sentDraft)?.key===params.key)submissions.delete(sentDraft);
    if(activeProject===project&&shownTab!=='library')done?.(result);
  }catch(e){
    if(activeProject!==project||shownTab==='library')toast('项目操作未完成，请在对应项目查看记录。');
    else if($('bindingDialog').open)bindingError(e.message);
    else if($('editor').open){$('validation').textContent=e.message;$('validation').className='fail'}
    else message(e.message);
  }finally{
    inFlight.delete(project);
    if(activeProject===project)pending='';
    if(shownTab==='library')await loadLibrary();
    else if(activeProject===project)await reload()
  }
}
function ask(title,body,fn){
  $('confirmTitle').textContent=title;$('confirmText').textContent=body;
  $('cancel').onclick=()=>$('confirm').close();
  $('accept').onclick=()=>{$('confirm').close();fn()};
  $('confirm').showModal()
}
function setTab(name){
  if(name==='space')return showSpace();
  if(name==='library')return showLibrary();
  if(!activeProject)return openProject(highlight,name);
  displayTab(name);
}
function displayTab(name){
  if(shownTab==='library'&&name!=='library')OpsDesk.clear();
  shownTab=name;
  document.body.dataset.view=name;
  $('spaceView').hidden=name!=='space';$('library').hidden=name!=='library';$('teamHeading').hidden=!['team','log'].includes(name);
  $('teamView').hidden=name!=='team';$('logView').hidden=name!=='log';
  all('[data-tab]').forEach(e=>{e.classList.toggle('active',e.dataset.tab===name);e.setAttribute('aria-pressed',e.dataset.tab===name)});
  Gravity.view(name);
  if(data){renderHistory();if(name==='team')renderCards()}
}
function render(restore=false){
  if(!data||shownTab==='library'||shownTab==='space')return;
  const team=data.team;
  document.title=team.name+' · HIAI';
  $('project').textContent=data.project;$('teamName').textContent=team.name;
  $('teamName').title=team.name;
  $('version').textContent='v'+data.version;
  const phase=pending==='up'?'starting':team.state;
  const sleepingTeam=phase==='ready'&&team.sleeping>0;
  $('health').textContent=team.offline?team.offline+' 位离线':sleepingTeam?team.sleeping+' 位休眠':statusNames[phase]||phase;
  $('health').className='tag '+(team.offline?'error':sleepingTeam?'progress':phase==='ready'?'live':['failed','invalid'].includes(phase)?'error':phase==='starting'?'progress':'');
  if(team.error)message(team.error);
  $('foot').textContent=isReady()?'HIAI '+data.version+' · 文本协作模式':'启动握手将使用本机已登录的模型额度';
  renderCards();renderChat(restore);renderEvents();renderHistory();controls()
}
function controls(){
  const state=data.team.state, loading=busy();
  const plan=startSummary();
  $('up').innerHTML=icon(loading?'clock':isReady()?'retry':'play')+
     (pending==='up'?'正在核对':isReady()?(members().every(m=>m.mode==='native')?'核对登记':'重新握手'):state==='empty'?'创建并启动':state==='failed'?'重试启动':state==='changed'?'应用并启动':'启动团队');
  $('up').disabled=loading||state==='invalid'||!streamReady;
  if(!loading&&plan.unbound.length)$('up').innerHTML=icon('person')+'选择已有会话';
  else if(!loading&&plan.blocked)$('up').innerHTML=icon('info')+'检查桌面请求';
  $('edit').disabled=loading||!streamReady;
  $('assignNative').disabled=$('bindFromProfile').disabled=loading||!streamReady;
  $('down').hidden=!data.team.revision;$('down').disabled=loading||!streamReady;
  $('details').disabled=!current();$('exit').disabled=!streamReady;
  $('teamStats').disabled=$('logStats').disabled=!streamReady||!activeProject;
  $('teamTasks').disabled=!streamReady||!activeProject;
  $('teamCollab').disabled=!streamReady||!activeProject;
  $('teamCoord').disabled=!streamReady||!activeProject;
  $('fresh').disabled=loading||!streamReady;
  $('fresh').hidden=!data.config||['empty','draft','invalid'].includes(state)||!members().some(m=>m.mode==='managed')||plan.desktop.length>0||plan.unbound.length>0;
  $('replace').disabled=loading||!streamReady;
  $('replace').hidden=current()?.mode!=='managed'||!data.team.can_replace||!['ready','failed'].includes(state);
  $('save').disabled=$('validate').disabled=$('template').disabled=$('writingTemplate').disabled=loading||!streamReady;
  const m=current(),to=$('relay').value,target=to&&members().find(other=>other.role===to);
  const can=isReady()&&reachable(m)&&streamReady;
  const blocked=to&&!reachable(target);
  const quiet=Comms.controlsFor(can&&!loading,to);
  $('input').disabled=!can;$('relay').disabled=!can||loading;
  $('send').disabled=!can||loading||blocked||!$('input').value.trim();
  $('input').placeholder=!streamReady?'等待连接…':!isReady()?'启动团队后即可对话':!reachable(m)?'原会话暂不可用，请检查绑定':to?'描述要转交的任务…':'给 '+label(selected)+' 发消息…';
  $('hint').textContent=!streamReady?'工作台已断开':!isReady()?'团队尚未就绪':!can?'请在角色信息中检查原会话':blocked?'转交对象不可用，请重新选择':
    quiet?'只存入收件箱，不唤醒对方':sleeping(m)||sleeping(target)?wakeHint:to?'将依次调用两位成员':'Enter 发送 · Shift + Enter 换行'
}
function renderCards(){
  const list=members(), asleep=list.filter(sleeping).length;
  const ready=list.filter(m=>reachable(m)&&!sleeping(m)).length,other=list.length-ready-asleep;
  $('field').classList.toggle('list',mode==='list');
  $('memberCount').textContent=list.length;
  $('readyCount').textContent='已就绪 '+ready;
  $('idleCount').textContent=asleep?'休眠 '+asleep+(other?' · 未就绪 '+other:''):'未就绪 '+other;
  $('scope').textContent=summaryFor(list);
  all('[data-mode]').forEach(e=>{const on=e.dataset.mode===mode;e.classList.toggle('active',on);e.disabled=false;e.setAttribute('aria-pressed',on)});
  if(mode==='graph'){
    Gravity.team(list);
    return
  }
  Gravity.hideTeam();
  $('cards').innerHTML=list.map((m,i)=>{
    const phase=m.phase||'idle',ok=['ready','verified','reused'].includes(phase),fail=phase==='failed'||phase==='offline';
    return '<button class="card t'+i%4+(selected===m.role?' selected':'')+'" data-idx="'+i+'" aria-pressed="'+(selected===m.role)+'" title="'+esc(m.error||m.title+' · @'+m.role+(sleeping(m)?' · 主动消息可唤醒':''))+'">'+
    '<span class="member-state '+(ok?'ok':fail?'fail':'')+'"><em class="'+(ok?'green':fail?'red':phase==='starting'?'pulsing':'')+'"></em>'+esc(memberState(m))+'</span>'+
    avatar(i)+'<span class="member-data"><b>'+esc(m.title)+'</b><small>'+provider(m)+' <span>· @'+esc(m.role)+'</span></small></span></button>'
  }).join('');
  if(!list.length)$('cards').innerHTML='<p class="blank">请编辑 team.toml 修复配置</p>';
  all('[data-idx]').forEach(el=>el.onclick=()=>chooseMember(list[+el.dataset.idx]?.role));
}
function chooseMember(next,focus=false){
  if(!next||index(next)<0)return;
  if(next!==selected){
    saveInput();selected=next;
    renderCards();renderChat(true);controls()
  }
  if(focus&&!$('input').disabled)$('input').focus({preventScroll:true});
  if(matchMedia('(max-width:900px)').matches)$('chat').scrollIntoView({behavior:'auto',block:'start'})
}
function renderChat(restore=false){
  const draft=restore?drafts.get(draftKey(selected)):null;
  if(restore){$('input').value=draft?.body||'';Comms.restore(draft)}
  const m=current(),i=index(selected),old=restore?draft?.to:$('relay').value;
  $('desktopOrigin').hidden=!m?.desktop_project;
  $('desktopOriginName').textContent=m?.desktop_project?.name||'';
  if(!m){$('messages').textContent='暂无可选角色';$('recipient').textContent='角色会话';$('toAvatar').replaceChildren();$('toMeta').textContent='';return}
  $('toAvatar').innerHTML=avatar(i);
  $('recipient').textContent=m.title;
  $('toMeta').innerHTML=provider(m)+' · <span class="at">@'+esc(m.role)+'</span> · '+esc(nativeCaption(m));
  $('toMeta').title=sleeping(m)?'主动消息可唤醒，静默消息仅存入收件箱':$('toMeta').textContent;
  if($('profile').open&&$('profileStatus'))$('profileStatus').textContent=nativeCaption(m);
  $('relay').replaceChildren(new Option('直接对话',''));
  members().filter(other=>other.role!==selected&&reachable(other)).forEach(other=>
    $('relay').add(new Option('转交给 '+other.title+(sleeping(other)?' · 休眠':''),other.role)));
  if(old){
    // A live status change must never silently turn a relay into a direct send.
    if(![...$('relay').options].some(o=>o.value===old)){
      const unavailable=new Option('转交给 '+label(old)+' · 不可用',old);
      unavailable.disabled=true;$('relay').add(unavailable)
    }
    $('relay').value=old
  }
  const list=data.messages.filter(x=>x.to===selected||x.from===selected);
  const box=$('messages'),near=box.scrollHeight-box.clientHeight-box.scrollTop<65,prev=box.scrollTop;
  if(!list.length){
    const explanation=m.desktop_pending?'有未完成的桌面请求，请查看角色信息。':m.phase==='needs_binding'?'请先选择本项目已有的原会话。':m.phase==='pending_desktop'?'启动后会话将归入「'+data.project+'」桌面项目。':m.mode==='native'?'启动后沿用已绑定的原会话。':'启动后将分配独立的 '+provider(m)+' 托管会话。';
    box.innerHTML='<div class="blank">'+avatar(i)+'<h3>'+esc(isReady()?'与'+m.title+'开始对话':m.title)+'</h3><p>'+esc(m.error||m.instructions)+'</p>'+
        (isReady()&&reachable(m)?'<button id="intro">'+icon('message')+'让成员介绍职责</button>':m.phase==='offline'?'':'<p>'+esc(explanation)+'</p>')+'</div>';
    if($('intro'))$('intro').onclick=()=>{$('input').value='请简要介绍你的职责，以及你需要哪些输入。';$('input').focus();controls()};
  }else {
    const answered=new Set(list.filter(x=>x.parent).map(x=>x.parent));
    box.innerHTML=list.map(x=>{
      const mine=x.from==='operator',other=!mine&&x.to!=='operator';
      const progress=Comms.presentation(x,answered.has(x.id));
      return '<div class="bubble t'+Math.max(0,index(x.from))%4+(mine?' mine':'')+'">'+
        '<div class="by"><strong>'+esc(label(x.from))+(other?' → '+esc(label(x.to)):'')+'</strong>'+Comms.badge(x)+asTime(x.time)+'</div>'+
        '<div class="content">'+esc(x.body)+'</div>'+progress+(x.error?'<div class="failed">'+esc(x.error)+'</div>':'')+'</div>'
    }).join('')
  }
  if(list.some(x=>!Comms.silent(x)&&['team_queued','team_running'].includes(x.route)))box.insertAdjacentHTML('beforeend','<div class="busy"><em class="pulsing"></em>正在处理消息…</div>');
  box.scrollTop=near||restore?box.scrollHeight:prev
}
function eventRow(item){
  const fail=item.kind.includes('failed'),ok=['verified','reused','ready','answered'].includes(item.kind);
  return '<div class="event"><span class="evticon '+(fail?'fail':ok?'success':'')+'">'+icon(fail?'close':ok?'ok':item.kind==='sent'?'message':'pulse')+'</span>'+
    '<span class="event-text" title="'+esc(item.text)+'">'+(item.role?'<strong>'+esc(label(item.role))+'</strong>':'')+esc(item.text)+'</span>'+asTime(item.time)+'</div>'
}
function renderEvents(){
  $('activity').innerHTML=data.events.length?data.events.slice(0,4).map(eventRow).join(''):
    ['核对成员和职责，按需编辑 team.toml','启动时会向每位成员发送一次握手请求','全部通过后，即可按角色名发送消息'].map((v,i)=>'<div class="event"><span class="evticon">'+(i+1)+'</span><span class="event-text">'+esc(v)+'</span></div>').join('')
}
function renderHistory(){
  if($('logView').hidden)return;
  const chat=filter==='messages';
  const rows=chat?[...data.messages].reverse():data.events;
  const answered=new Set(chat?rows.filter(x=>x.parent).map(x=>x.parent):[]);
  $('history').innerHTML=rows.map(x=>
    '<div class="record">'+asTime(x.time,true)+'<label>'+esc(chat?label(x.from)+' → '+label(x.to):x.role?label(x.role):'团队')+'</label><p>'+(chat?Comms.badge(x):'')+esc(chat?x.body:x.text)+
    (chat?Comms.presentation(x,answered.has(x.id)):'')+
    (x.error?'<br><span class="error">'+esc(x.error)+'</span>':'')+'</p></div>'
  ).join('')||'<div class="blank">这里还没有记录</div>'
}
function send(){
  if($('send').disabled)return;
  const body=$('input').value.trim(), role=selected, to=$('relay').value;
  const id=draftKey(role),previous=submissions.get(id);
  const args={role,body,revision:data.team.revision,...(to?{action:'relay',to}:{action:'send',...Comms.intent()})};
  args.key=Comms.same(previous,args)?previous.key:crypto.randomUUID();
  submissions.set(id,args);
  action(args,result=>{
    const same=selected===role&&draftKey(role)===id&&Comms.same(args,{body:$('input').value,to:$('relay').value,...Comms.draft()});
    if(same){$('input').value='';if(!to)$('notifyResult').checked=false}
    if(result.duplicate)toast('这条请求已提交，没有重复发送');
    else if(Comms.silent(result))toast(Delivery.get('silent').label);
    else if(result.native)toast(Delivery.describe(Delivery.get(result.route)));
    else if(to)toast('转交完成，已收到'+label(to)+'的反馈');
    if(to&&same)$('relay').value=''
  })
}
$('send').onclick=send;$('input').oninput=controls;$('relay').onchange=controls;
$('input').onkeydown=e=>{if(e.key==='Enter'&&!e.shiftKey&&!e.isComposing){e.preventDefault();send()}};
let draft,dirtyForm=false;
function editorMode(mode){
  const form=mode==='design';
  $('design').classList.toggle('active',form);$('source').classList.toggle('active',!form);
  $('add').hidden=!form;$('builder').hidden=!form;$('toml').hidden=form;
  $('validation').className='';
  $('validation').textContent=form?'支持 1 到 8 名成员。保存后需启动团队才会调用模型。':'源码保留注释和排版。角色代号和名称都能用于寻址。';
}
function printDraft(){
  if(!$('builder').hidden && dirtyForm){
    const quote=value=>JSON.stringify(value).replace(/\u007f/g,'\\u007f');
    const lines=['version = 1','','[team]','name = '+quote(draft.name)];
    draft.members.forEach(m=>{
      lines.push('','[[members]]','role = '+quote(m.role),'title = '+quote(m.title),
        'harness = '+quote(m.harness==='agy-cli'?'agy':m.harness),'mode = '+quote(m.provision||'managed'),'instructions = '+quote(m.instructions));
      if(Array.isArray(m.declaration?.skills))lines.push('skills = '+quote(m.declaration.skills));
      if(Number.isInteger(m.declaration?.capacity))lines.push('capacity = '+m.declaration.capacity)
    });
    $('toml').value=lines.join('\n')+'\n'
  }
  return $('toml').value
}
function markDraft(){
  dirtyForm=true;$('validation').className='';
  $('validation').textContent='可视化修改将重新生成 TOML。要保留注释和自定义排版，请改用源码编辑。'
}
function drawBuilder(){
  $('name').value=draft.name;
  $('members').innerHTML=draft.members.map((m,i)=>
    '<section class="edit-member">'+avatar(i)+
    '<label>角色名称<input data-key="title" value="'+esc(m.title)+'" placeholder="例如，架构师"></label>'+
    '<label>角色代号<input data-key="role" value="'+esc(m.role)+'" placeholder="architect"></label>'+
    '<label>宿主<select data-key="harness"><option value="codex">Codex</option><option value="agy-cli"'+(m.harness==='agy-cli'?' selected':'')+'>AGY</option></select></label>'+
    '<button class="icon remove" aria-label="移除成员 '+(i+1)+'" '+(draft.members.length===1?'disabled':'')+'>'+icon('close')+'</button>'+
    '<div class="role-options"></div><label class="duty">职责<textarea rows="2" data-key="instructions" placeholder="这个角色负责什么，交付什么？">'+esc(m.instructions)+'</textarea></label></section>'
  ).join('');
  $('add').disabled=draft.members.length>=8;
  all('.edit-member').forEach((section,i)=>{
    showSessionControl(section.querySelector('.role-options'),draft.members[i]);
    section.querySelectorAll('[data-key]').forEach(field=>field.oninput=()=>{
      const m=draft.members[i],key=field.dataset.key;
      m[key]=field.value;
      if(key==='harness')m.address='';
      if(key==='role'||key==='harness')drawOptions();
      markDraft()
    });
    section.querySelector('.remove').onclick=()=>{draft.members.splice(i,1);markDraft();drawBuilder()}
  });
  drawOptions()
}
function loadBuilder(spec,keep=false){
  draft={name:spec.name,members:spec.members.map(m=>planMember(m,keep))};
  dirtyForm=false;drawBuilder();editorMode('design');$('builder').scrollTop=0
}
$('edit').onclick=()=>{
  if(!data)return;
  beginEditorPlan();
  originalText=data.config;$('toml').value=originalText??data.template;
  draft=null;
  if(members().length)loadBuilder(data.team);else editorMode('source');
  $('editor').showModal()
};
$('name').oninput=()=>{draft.name=$('name').value;markDraft()};
$('add').onclick=()=>{
  if(draft.members.length>=8)return;
  draft.members.push({title:'',role:'',harness:'codex',instructions:'',provision:'managed',address:''});
  markDraft();drawBuilder();
  $('members').lastElementChild.querySelector('input').focus()
};
$('source').onclick=()=>{printDraft();editorMode('source')};
$('design').onclick=()=>{if($('builder').hidden)action({action:'validate',text:$('toml').value},r=>loadBuilder(r.spec,true))};
function loadTemplate(text){
  $('toml').value=text;editorMode('source');
  action({action:'validate',text},r=>loadBuilder(r.spec))
}
$('template').onclick=()=>loadTemplate(data.template);
$('writingTemplate').onclick=()=>loadTemplate(data.writing_template);
$('toml').oninput=()=>{$('validation').textContent='可先校验配置，再保存到项目。';$('validation').className=''};
$('validate').onclick=()=>action({action:'validate',text:printDraft()},r=>{
  $('validation').className='';$('validation').textContent='校验通过 · '+r.spec.name+' · '+r.spec.members.length+' 个角色'
});
$('save').onclick=()=>saveSessionPlan();
function startTeam(confirmStart=false){
  const plan=startSummary();
  if(plan.unbound.length||plan.blocked){
    const member=plan.unbound[0]||plan.blocked;
    saveInput();selected=member.role;render(true);
    if(plan.unbound.length)showBinding();else $('details').click();
    return
  }
  const args={action:'up',config:data.config??data.template,revision:data.team.revision,verify:isReady()};
  const go=()=>action(args,r=>toast('团队已就绪 · 新建 '+r.created+' · 复用 '+r.reused));
  if(plan.desktop.length)ask('确认启动团队？',
    '将在 '+[...new Set(plan.desktop.map(m=>m.harness==='codex'?'Codex':'AGY'))].join(' 和 ')+' 桌面端创建或复用「'+data.project+'」项目，目录与 HIAI 一致。\n'+
    (plan.desktop.some(m=>m.harness==='codex')?'若检测到 Codex 旧版侧栏，新建项目前会备份相关登记，再由桌面端打开项目目录。可能出现一个空白输入页。\n':'')+
    (plan.newDesktop.length?'将新建 '+plan.newDesktop.length+' 条可见的桌面会话。\n'+plan.newDesktop.map(m=>provider(m)+' · '+m.title+'  @'+m.role).join('\n')+'\n':'')+
    (plan.desktop.length!==plan.newDesktop.length?'已有创建记录的角色会核对原 ID。\n':'')+
    '启动和握手会使用模型额度。已绑定的原会话保持不变。',go);
  else if(args.verify&&members().every(m=>m.mode==='native'))go();
  else if(args.verify) ask('重新握手','只向托管成员发送新的验证请求并使用模型额度。已绑定的原会话只核对项目登记。',go);
  else if(confirmStart) ask('启动「'+data.project+'」的团队？','将根据当前配置为成员建立会话并握手，使用所选宿主的模型额度。',go);
  else go()
}
$('up').onclick=()=>startTeam();
$('down').onclick=()=>{
  const revision=data.team.revision;
  ask('停用「'+data.project+'」的团队？','将停止通过角色名投递新消息，已有原生对话和历史记录会保留。',()=>action({action:'down',revision},()=>toast('团队已停用')))
};
$('fresh').onclick=()=>{
  $('profile').close();
  const args={action:'up',config:data.config,revision:data.team.revision,fresh:true};
  ask('重建托管成员？','仅为托管角色创建新会话、重新握手并使用模型额度。已绑定的原会话和旧记录保留。',()=>action(args,()=>toast('已重建托管成员')))
};
$('replace').onclick=()=>{
  $('profile').close();
  const args={action:'up',config:data.config,revision:data.team.revision,replace:selected};
  ask('只重建'+label(selected)+'？','仅该角色会使用新会话并重新握手。旧会话保留，其他成员的地址和上下文不变。',()=>action(args,()=>toast('单个角色已重新握手')))
};
$('desktopOrigin').onclick=()=>$('details').click();
$('details').onclick=()=>{
  const m=current();if(!m)return;
  $('bindFromProfile').textContent=m.mode==='native'?'更换或解除绑定':'绑定原会话';
  $('profileBody').innerHTML=avatar(index(m.role))+'<h2>'+esc(m.title)+'</h2><p>'+provider(m)+' · @'+esc(m.role)+' · <span id="profileStatus">'+esc(nativeCaption(m))+'</span></p><p>'+esc(m.instructions)+'</p><p class="mono">'+esc(m.address||'尚未分配会话')+'</p><p>'+(m.mode==='native'?'绑定时间 · '+esc(stamp(m.bound_ms,true)):'最后验证 · '+esc(stamp(m.verified_ms,true)||'等待启动'))+'</p>';
  showRecovery(m);
  $('profile').showModal()
};
$('exit').onclick=()=>ask('关闭本地服务','停止新连接，进行中的任务会继续至结束或超时。团队和配置仍保存在项目中。',async()=>{
  try{stopped=true;await request('stop',{});connection(false);controls();message('本地服务已关闭。重新运行 hiai ui 可以再次打开。')}catch(e){stopped=false;message(e.message)}
});
all('[data-mode]').forEach(b=>b.onclick=()=>{mode=b.dataset.mode;renderCards()});
all('[data-tab]').forEach(b=>b.onclick=()=>setTab(b.dataset.tab));
function setFilter(name){filter=name;all('[data-filter]').forEach(b=>b.classList.toggle('active',b.dataset.filter===name));renderHistory()}
all('[data-filter]').forEach(b=>b.onclick=()=>setFilter(b.dataset.filter));
$('showLogs').onclick=()=>{setTab('log');setFilter('events')};
document.addEventListener('visibilitychange',()=>{if(document.visibilityState==='visible'&&streamReady)refreshView()});
