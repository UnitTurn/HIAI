"use strict";

// Selection is per tab. No operation changes a server-wide "current project".
let catalog=null,highlight='',scope='all',firstLoad=true,listing=0,opening=0;
let projectMode='create',formBusy=false;
const rows=()=>catalog?.projects||[];
const rowFor=id=>rows().find(x=>x.id===id);
const enabled=p=>p&&p.state!=='unavailable';
const phaseLabel=p=>p.busy?'操作中':p.state==='ready'&&p.offline?p.offline+' 位离线':p.state==='ready'&&p.sleeping?p.sleeping+' 位休眠':
  ({empty:'未配置',unavailable:'不可用',invalid:'配置异常',draft:'待启动',stopped:'已停用',ready:'已就绪',changed:'待同步',failed:'启动失败',starting:'握手中'})[p.state]||'待检查';
const routeLabel=s=>({global:'全局钩子',project:'项目钩子',none:'未接入'})[s]||'待检查';
const folderIcon=p=>'<span class="folder-art '+(p.state==='ready'?'aqua':p.state==='unavailable'||p.state==='invalid'?'coral':p.state==='empty'?'slate':'purple')+'">'+icon('folder')+'</span>';
const stateTag=p=>'<span class="tag project-phase '+(p.busy?'progress':p.state==='ready'?(p.offline?'error':p.sleeping?'progress':'live'):['unavailable','invalid','failed'].includes(p.state)?'error':['draft','changed'].includes(p.state)?'progress':'')+'"><em></em>'+esc(phaseLabel(p))+'</span>';
const configured=p=>enabled(p)&&p.state!=='empty';
const pathName=p=>p?.path||'';
const avatarGroup=p=>p.members?'<span class="mini-stack" aria-hidden="true">'+Array.from({length:Math.min(3,p.members)},(_,i)=>avatar(i)).join('')+'</span><span>'+p.members+' 人</span>':'<span class="absent">—</span>';
const newPath=(path,name)=>path.replace(/[\\/]+$/,'')+(path.startsWith('/')?'/':'\\')+name;
// The daemon belongs to this user, independently of the selected project.
const Daemon=(()=>{
  const panel=$('daemon'),badge=$('daemonState'),error=$('daemonError');
  const buttons={start:$('daemonStart'),restart:$('daemonRestart'),stop:$('daemonStop'),check:$('daemonCheck')};
  const titles={running:'运行中',stopped:'已停止',starting:'启动中',stopping:'停止中',restarting:'重启中',unavailable:'暂不可用',offline:'连接已断开',checking:'检查中'};
  const notes={
    running:'关闭工作台后，后台仍会重试推送并执行已启用的巡检。',
    stopped:'启动后，关闭工作台也能重试推送并执行已启用的巡检。',
    unavailable:'暂时无法确认后台状态，请重新检查。',
    offline:'工作台已断开连接，无法确认后台状态。',
    checking:'正在读取本机后台状态。'
  };
  let pending='',fault='',write=null;
  const provided=d=>d&&typeof d==='object'&&!Array.isArray(d);
  const valid=d=>provided(d)&&typeof d.running==='boolean'&&
    (['starting','stopping','unavailable'].includes(d.state)||d.state===(d.running?'running':'stopped'));
  const settled=d=>valid(d)&&['running','stopped'].includes(d.state);
  const same=(a,b)=>a?.state===b?.state&&a?.pid===b?.pid&&a?.version===b?.version;
  const reached=d=>settled(d)&&!same(d,write.before)&&d.running===(write.op!=='stop');
  function receive(next,ticket){
    // A read overlapping a restart may contain the old PID or its temporary
    // stopped state. A later SSE read is always authoritative.
    if(write&&ticket<=write.through&&provided(next.daemon)&&provided(catalog?.daemon)&&
      !reached(next.daemon))next.daemon=catalog.daemon;
    else fault=''
  }
  function state(){
    if(!streamReady)return 'offline';
    if(pending)return {start:'starting',stop:'stopping',restart:'restarting',check:'checking'}[pending];
    const d=catalog?.daemon;
    return fault||!valid(d)?'unavailable':d.state
  }
  // A supervisor that exhausted its recovery attempts reports unavailable.
  // An explicit start reuses an existing instance. An ambiguous POST must
  // first be reconciled with a fresh read.
  const canRecover=d=>!fault&&d.state==='unavailable'&&d.running===false;
  function allowed(op){
    if(shownTab!=='library'||!provided(catalog?.daemon)||!streamReady||pending)return false;
    if(op==='start'&&canRecover(catalog.daemon))return true;
    return state()===({start:'stopped',restart:'running',stop:'running',check:'unavailable'})[op]
  }
  function render(){
    const d=catalog?.daemon;
    panel.hidden=!provided(d);
    if(panel.hidden)return;
    const s=state(),text=titles[s],label=badge.querySelector('span');
    panel.dataset.state=s;
    if(label.textContent!==text)label.textContent=text;
    const info=[];
    if(s==='running'&&typeof d.version==='string'&&d.version)info.push('v'+d.version.replace(/^v/,''));
    if(s==='running'&&Number.isSafeInteger(d.pid)&&d.pid>0)info.push('PID '+d.pid);
    $('daemonMeta').textContent=info.join(' · ');
    const recover=s==='unavailable'&&canRecover(d);
    const paused=recover&&Number.isSafeInteger(d.restarts)&&d.restarts>0;
    $('daemonNote').textContent=paused?'已自动重启 '+d.restarts+' 次，恢复已暂停。请排查后手动启动。':
      recover?'可重新检查或尝试启动后台。已有实例会继续运行。':
      notes[s]||'操作完成后，状态会自动更新。';
    $('daemonLogin').textContent=d.autostart===true?'已启用':d.autostart===false?'未启用':'未知';
    if(error.textContent!==fault)error.textContent=fault;
    error.hidden=!fault||pending==='check';
    for(const [op,btn] of Object.entries(buttons)){
      const show=op==='start'?recover||['stopped','starting'].includes(s):op==='check'?['unavailable','checking','offline'].includes(s):
        ['running','stopping','restarting'].includes(s);
      const enabled=allowed(op);
      if(!enabled&&document.activeElement===btn)badge.focus({preventScroll:true});
      btn.hidden=!show;btn.disabled=!enabled
    }
  }
  async function run(op,before){
    if(!allowed(op)||!same(before,catalog.daemon)){
      toast('后台状态已变化，未执行操作。请检查当前状态。');return
    }
    pending=op;render();
    try{
      if(op==='check'){await loadLibrary();return}
      const result=await request('daemon',{op});
      if(!valid(result))throw Error('后台返回的状态无效。');
      const current=catalog?.daemon;
      if(!provided(current))return;
      write={before,op,through:listing};
      if(!reached(current))catalog.daemon=result
    }catch(e){
      if(provided(catalog?.daemon))fault='未能确认操作结果。'+e.message
    }finally{
      pending='';render()
    }
  }
  for(const [op,btn] of Object.entries(buttons))btn.onclick=e=>{
    if(!e.isTrusted||e.detail>1||!allowed(op))return;
    const before=catalog.daemon;
    if(op==='stop'||op==='restart'){
      const restart=op==='restart';
      ask(restart?'重启独立后台？':'停止独立后台？',
        '同一用户的所有工作台共用此后台。'+(restart?'重启期间，推送重试和巡检可能短暂延迟。':'停止后台后，若关闭所有全局工作台，推送重试和巡检将暂停。')+
        '此操作不会关闭工作台。',()=>run(op,before))
    }else run(op,before)
  };
  return {receive,render}
})();
async function refreshView(){
  const state=activeProject?reload():null;
  await Promise.all([loadLibrary(),state])
}
async function showSpace(){
  ++opening;
  if(activeProject)highlight=activeProject;
  resetProject();message('');displayTab('space');window.scrollTo(0,0);
  if(catalog)Gravity.render();
  await loadLibrary()
}
async function loadLibrary(){
  const n=++listing;
  try{
    const next=await request('projects');
    if(n!==listing)return;
    Daemon.receive(next,n);
    catalog=next;
    CommsStats.invalidate();
    if($('taskDesk')?.open)TaskDesk.invalidate();
    if($('collabDesk')?.open)Collab.invalidate();
    if($('coordDesk')?.open)Coord.invalidate();
    const initial=firstLoad&&next.initial;
    firstLoad=false;
    if(!rowFor(highlight))highlight=rowFor(initial)?.id||rows().find(x=>x.state==='ready')?.id||rows()[0]?.id||'';
    if(shownTab==='library')renderLibrary();
    if(initial&&enabled(rowFor(initial)))await openProject(initial);
    await Gravity.refresh(next);
  }catch(e){if(n===listing){OpsDesk.clear();message(e.message)}}
}
function saveInput(){
  if(!activeProject||!data||!selected)return;
  const id=draftKey(selected),body=$('input').value;
  if(body||$('relay').value||$('messageKind').value!=='task')drafts.set(id,{body,to:$('relay').value,...Comms.draft()});
  else drafts.delete(id)
}
function resetProject(){
  saveInput();++sequence;
  data=null;activeProject='';selected='';pending='';draft=null;originalText=null;
  $('input').value='';$('relay').value='';$('messages').replaceChildren();$('history').replaceChildren();
  $('profileBody').replaceChildren();$('toml').value='';$('members').replaceChildren();
  $('cards').replaceChildren();$('activity').replaceChildren();
}
async function showLibrary(){
  ++opening;
  if(activeProject)highlight=activeProject;
  resetProject();message('');displayTab('library');renderLibrary();
  await loadLibrary()
}
async function projectUnavailable(error){
  for(const el of all('dialog[open]'))el.close();
  await showLibrary();message(error.message)
}
async function openProject(id,tab='team',step='',role=''){
  if(!id||!streamReady)return;
  const ticket=++opening;message('');
  try{
    const result=await request('state',undefined,id);
    if(ticket!==opening||result.project_id!==id)return;
    resetProject();activeProject=highlight=id;pending=inFlight.get(id)||'';data=result;
    selected=members().find(m=>m.role===role)?.role||members()[0]?.role;mode='graph';
    all('nav [data-tab]').forEach(el=>el.disabled=false);
    displayTab(tab);setFilter('messages');render(true);window.scrollTo(0,0);
    if(role&&selected===role)chooseMember(role,true);
    if(step==='edit')$('edit').click();
    if(step==='bind')showBinding();
    if(step==='start'&&!isReady()&&!$('up').disabled)startTeam(true);
    if(step==='stop'&&isReady())$('down').click();
  }catch(e){if(ticket===opening)message(e.message)}
}
function visibleProjects(){
  const term=$('searchProject').value.trim().toLocaleLowerCase();
  const items=rows().filter(p=>(scope==='all'||(scope==='configured'?configured(p):p.state===scope))
    && [p.name,p.path,configured(p)?p.team_name:''].join(' ').toLocaleLowerCase().includes(term));
  if($('projectSort').value==='name')items.sort((a,b)=>a.name.localeCompare(b.name,'zh-CN',{numeric:true}));
  return items
}
function renderLibrary(){
  if(shownTab!=='library')return;
  document.title='项目工作台 · HIAI';
  if(!catalog)return;
  Daemon.render();
  const projects=rows(), items=visibleProjects();
  const valid=projects.filter(enabled), registered=valid.filter(p=>p.registered).length;
  const total=valid.filter(p=>p.state==='ready').length;
  $('version').textContent='v'+catalog.version;
  $('projectStats').innerHTML='<span><b>'+registered+'</b> 已登记</span><span><b>'+valid.filter(configured).length+'</b> 已配置团队</span><span><em class="green"></em><b>'+total+'</b> 已启动</span>';
  const warnings=[];
  if(!catalog.global_installed)warnings.push('尚未安装全局钩子。托管团队可独立工作。');
  if(catalog.invalid)warnings.push(catalog.invalid+' 条登记格式异常，已跳过。');
  if(catalog.watch_errors)warnings.push('部分目录无法监听，可手动刷新。');
  $('notices').textContent=warnings.join(' ');$('notices').hidden=!warnings.length;
  $('foot').textContent='HIAI '+catalog.version+(catalog.global_installed?' · 已安装全局钩子':' · 本机项目');
  $('projectCount').textContent=items.length;
  all('[data-scope]').forEach(btn=>{
    const active=btn.dataset.scope===scope;btn.classList.toggle('active',active);btn.setAttribute('aria-pressed',active);
  });
  if(!items.some(x=>x.id===highlight))highlight=items[0]?.id||'';
  const selectedProject=rowFor(highlight);
  all('nav [data-tab="team"],nav [data-tab="log"]').forEach(el=>el.disabled=!enabled(selectedProject)||!streamReady);
  const list=$('projectRows');
  list.innerHTML=items.map(p=>{
    const title=esc(p.name),id=esc(p.id);
    return '<div role="listitem" class="project-entry '+(p.id===highlight?'chosen':'')+'">'+
      '<button class="select-project" data-id="'+id+'" aria-pressed="'+(p.id===highlight)+'" title="'+esc(p.path)+'">'+
      '<span class="entry-identity">'+folderIcon(p)+'<span class="entry-text"><b>'+title+(p.registered?'':' <small>本地</small>')+'</b><span>'+esc(p.path)+'</span></span></span>'+
      '<span class="entry-people">'+avatarGroup(p)+'</span>'+stateTag(p)+'</button>'+
      '<button class="icon row-open" data-open="'+id+'" title="进入协作台" aria-label="进入 '+title+' 的协作台" '+(!enabled(p)||!streamReady?'disabled':'')+'>'+icon('arrow')+'</button></div>'
  }).join('');
  if(!items.length)list.innerHTML='<div class="project-blank">'+icon('folder')+'<b>'+(projects.length?'没有符合条件的项目':'还没有登记项目')+'</b><p>'+(projects.length?'试试其他关键词，或清除筛选条件。':'接入已有目录，或从团队模板创建第一个项目。')+'</p><button class="action" id="emptyAction">'+(projects.length?'清空筛选':'接入已有项目')+'</button></div>';
  if($('emptyAction'))$('emptyAction').onclick=()=>projects.length?clearFilters():showProjectForm('attach');
  renderInspector(selectedProject);
}
function clearFilters(){scope='all';$('searchProject').value='';renderLibrary()}
function renderInspector(p){
  const pane=$('inspector');
  if(!p){OpsDesk.clear();pane.innerHTML='<div class="project-blank">'+icon('network')+'<b>项目详情</b><p>选择项目后在这里管理团队。</p></div>';return}
  const focusOps=document.activeElement?.id==='opsOpen';
  const off=!streamReady||!enabled(p);
  const button=(cmd,label,symbol,style,disabled=false)=>'<button class="'+style+'" data-cmd="'+cmd+'" '+(disabled?'disabled':'')+'>'+icon(symbol)+label+'</button>';
  const body=enabled(p)?
    '<div class="team-summary"><div class="summary-heading"><span>协作团队</span>'+stateTag(p)+'</div>'+
    (configured(p)?'<strong>'+esc(p.team_name||'请检查 team.toml')+'</strong><div class="host-members">'+
    (p.codex?'<span><em></em>Codex × '+p.codex+'</span>':'')+(p.agy?'<span><em></em>AGY × '+p.agy+'</span>':'')+'</div>'+
    (p.native_count?'<p>'+p.native_count+' 个原会话 · '+(p.members-p.native_count)+' 个托管角色</p>'+
       (p.state==='ready'&&(p.sleeping||p.offline)?'<p>已就绪 '+p.ready+' · 休眠 '+(p.sleeping||0)+' · 离线 '+(p.offline||0)+'</p>':''):''):
    '<strong>尚未配置团队</strong><p>编辑角色和职责，或使用默认的研发团队。</p>')+
    '</div><div class="inspector-main">'+button('enter','进入协作台','arrow','action primary enter',off)+
    '<div class="collab-links">'+button('tasks','任务工作台','list','action',off)+button('collab','讨论与能力','message','action',off)+
      button('coord','协作记忆','history','action',off)+'</div>'+
    '<div>'+button('edit','团队配置','settings','action',off||p.busy)+
    (p.state==='ready'?button('stop','停用团队','stop','action',off||p.busy):button('start','启动团队','play','action',off||p.busy||p.state==='invalid'))+'</div>'+
    '<div class="inspector-links">'+button('bind','给已有会话分配角色','person','link bind-link',off||p.busy)+
      button('stats','通信统计','chart','link',off)+button('usage','桌面用量','monitor','link',off)+
      button('workload','角色参与','network','link',off)+'</div></div>'+
    '<div class="access"><span>会话接入</span><div><span>Codex</span>'+esc(routeLabel(p.codex_route))+'</div><div><span>AGY</span>'+esc(routeLabel(p.agy_route))+'</div></div>':
    '<p class="project-issue">'+esc(p.issue||'项目不可用，请重新接入')+'</p>';
  pane.innerHTML='<div class="inspector-top"><div class="selected-label"><span>项目详情</span><span class="scope-mark">'+(p.registered?(enabled(p)?'已登记':'登记失效'):'本地项目')+'</span></div>'+
    '<div class="selected-title">'+folderIcon(p)+'<h2>'+esc(p.name)+'</h2></div>'+
    '<div class="selected-path"><span>'+esc(p.path)+'</span><button data-cmd="copy" class="icon" aria-label="复制项目路径" title="复制项目路径">'+icon('copy')+'</button></div></div>'+
    '<button type="button" id="opsOpen" aria-haspopup="dialog" aria-controls="opsDesk" hidden></button>'+
    body+'<div class="project-links">'+(enabled(p)?button('folder','打开目录','external','link',off)+button('details','会话与诊断','pulse','link',off):'')+
    (p.registered?button('detach','取消登记','disconnect','link detach',!streamReady||p.busy):button('attach','登记此项目','folderAdd','link',off))+'</div>';
  pane.dataset.id=p.id;
  OpsDesk.select(off||!p.registered?null:p,focusOps)
}
async function copyText(text){
  try{await navigator.clipboard.writeText(text);toast('已复制')}
  catch{toast('复制未完成，请选中文字手动复制。')}
}
async function diagnosis(p){
  const dlg=$('diagnostics');
  $('diagnosis').textContent='读取中…';dlg.dataset.id=p.id;dlg.showModal();
  try{
    const result=await request('details',undefined,p.id);
    if(!dlg.open||dlg.dataset.id!==result.id)return;
    const info=result.doctor,peers=result.sessions;
    $('diagnosis').innerHTML='<h2>'+esc(p.name)+'</h2><p>'+esc(info.project)+'</p>'+
      '<div class="diag-grid">'+[['项目登记',info.project_authorized?'已授权':'仅当前目录'],['收件箱',info.initialized?'已初始化':'未初始化'],['Codex',routeLabel(info.codex_route)],['AGY',routeLabel(info.agy_route)]].map(([a,b])=>'<div><span>'+a+'</span><b>'+esc(b)+'</b></div>').join('')+
      '</div><h2>原生会话 <span class="count">'+peers.length+'</span></h2><p>仅显示本项目登记过的外部会话。状态来自最近记录，实际在线情况和钩子信任请在宿主中确认。</p>'+
      peers.map((peer,i)=>'<div class="diag-peer"><div><b>'+esc(sessionState(peer))+'</b><span>'+esc(stamp(peer.touched_ms,true))+' · '+Number(peer.unread)+' 未读'+
        (Number.isSafeInteger(peer.silent_unread)&&peer.silent_unread>0?' · '+peer.silent_unread+' 静默未读':'')+'</span>'+
        (peer.role?'<span class="at">@'+esc(peer.role)+'</span>':'')+
        (peer.eligible||peer.role?'<button data-assign-peer="'+i+'" class="link">'+(peer.role?'管理绑定':'分配角色')+'</button>':'')+
        '</div><code>'+esc(peer.address)+'</code><button data-peer="'+i+'" class="icon" title="复制地址" aria-label="复制地址">'+icon('copy')+'</button></div>').join('');
    all('[data-peer]').forEach(el=>el.onclick=()=>copyText(peers[+el.dataset.peer].address));
    all('[data-assign-peer]').forEach(el=>el.onclick=async()=>{
      const peer=peers[+el.dataset.assignPeer];
      dlg.close();await openProject(p.id);
      if(activeProject===p.id&&shownTab==='team')showBinding(peer)
    });
  }catch(e){$('diagnosis').textContent=e.message}
}
async function detach(p){
  try{
    await request('project',{op:'detach',id:p.id});
    await loadLibrary();toast('已取消登记，保留项目文件和消息')
  }catch(e){message(e.message)}
}
$('projectRows').onclick=e=>{
  const open=e.target.closest('[data-open]');
  if(open)return openProject(open.dataset.open);
  const entry=e.target.closest('[data-id]');if(!entry)return;
  const id=entry.dataset.id;
  highlight=id;
  for(const el of all('.select-project')){
    const chosen=el.dataset.id===id;
    el.setAttribute('aria-pressed',chosen);el.parentElement.classList.toggle('chosen',chosen)
  }
  const p=rowFor(id);
  all('nav [data-tab="team"],nav [data-tab="log"]').forEach(el=>el.disabled=!enabled(p)||!streamReady);
  renderInspector(p);
  if(matchMedia('(max-width:900px)').matches)$('inspector').scrollIntoView({block:'start'});
};
$('projectRows').ondblclick=e=>{
  const id=e.target.closest('[data-id]')?.dataset.id;
  if(enabled(rowFor(id)))openProject(id)
};
$('inspector').onclick=async e=>{
  const p=rowFor($('inspector').dataset.id),cmd=e.target.closest('[data-cmd]')?.dataset.cmd;
  if(!p||!cmd)return;
  if(cmd==='copy')return copyText(p.path);
  if(cmd==='stats')return CommsStats.open(p.id);
  if(cmd==='tasks')return TaskDesk.open(p.id);
  if(cmd==='collab')return Collab.open(p.id);
  if(cmd==='coord')return Coord.open(p.id);
  if(cmd==='usage')return CommsStats.open(p.id,true);
  if(cmd==='workload')return CommsStats.open(p.id,'workload');
  if(cmd==='details')return diagnosis(p);
  if(cmd==='attach')return showProjectForm('attach',p.path);
  if(cmd==='detach')return ask('取消登记「'+p.name+'」？',p.path+'\n将移除这条登记并停止对应的全局路由。项目文件、消息和本地钩子保留。以后可重新接入。',()=>detach(p));
  if(cmd==='folder'){
    try{await request('project',{op:'open_folder',id:p.id})}catch(err){message(err.message)}
    return;
  }
  openProject(p.id,'team',cmd)
};
function formError(text){$('projectError').textContent=text;$('projectError').hidden=!text}
function updatePreview(){
  const dir=$('projectPath').value.trim(), name=$('projectName').value.trim();
  $('targetPreview').textContent=projectMode==='create'&&dir&&name?'将创建 '+newPath(dir,name):'';
}
function formLock(locked){
  formBusy=locked;
  for(const el of all('#projectDialog input, #projectDialog button,#projectDialog select'))el.disabled=locked;
  $('projectName').disabled=locked||projectMode!=='create'
}
function showProjectForm(mode,path=''){
  if(!streamReady||formBusy)return;
  projectMode=mode;const create=mode==='create';
  $('projectForm').reset();formError('');
  $('projectDialogTitle').textContent=create?'新建项目':'接入已有项目';
  $('pathLabel').textContent=create?'存放位置':'项目根目录';
  $('projectNameBox').hidden=$('presetBox').hidden=!create;
  beginProjectModes(create);
  $('pickFolder').hidden=!catalog?.picker;
  $('projectPath').value=path;
  $('projectConsent').textContent=(create?'只创建新目录，不覆盖已有文件夹。':'保留目录里的文件和现有 team.toml。')+
    '请只选择可信目录。确认后会登记并授权全局钩子在此项目运行，启动团队前不会调用模型。';
  $('submitProject').textContent=create?'创建并进入':'接入并进入';
  formLock(false);updatePreview();
  $('projectDialog').showModal();
  $(create?'projectName':'projectPath').focus()
}
$('pickFolder').onclick=async()=>{
  formLock(true);formError('');$('pickFolder').textContent='选择中…';
  try{
    const picked=await request('project',{op:'pick'});
    if(picked.path){$('projectPath').value=picked.path;updatePreview()}
  }catch(e){formError(e.message)}
  finally{formLock(false);$('pickFolder').innerHTML=icon('folder')+'浏览'}
};
$('projectForm').onsubmit=async e=>{
  e.preventDefault();
  if(formBusy||!streamReady)return;
  const path=$('projectPath').value.trim(), name=$('projectName').value.trim(),create=projectMode==='create';
  if(!path||(create&&!name))return formError('请填写项目名称和目录');
  const params=create?{op:'create',parent:path,name,template:$('projectForm').elements.preset.value,modes:newProjectModes()}:{op:'attach',path};
  formLock(true);formError('');
  try{
    const result=await request('project',params);
    $('projectDialog').close();highlight=result.id;scope='all';$('searchProject').value='';
    await loadLibrary();
    await openProject(result.id);toast(create?'已创建项目，尚未启动团队':'已接入项目，保留原配置')
  }catch(e){formError(e.message)}
  finally{formLock(false)}
};
$('projectDialog').oncancel=e=>{if(formBusy)e.preventDefault()};
$('projectName').oninput=$('projectPath').oninput=updatePreview;
$('cancelProject').onclick=()=>$('projectDialog').close();
$('newProject').onclick=()=>showProjectForm('create');
$('attachProject').onclick=()=>showProjectForm('attach');
$('refreshProjects').onclick=async()=>{message('');await loadLibrary()};
$('searchProject').oninput=renderLibrary;
$('projectSort').onchange=renderLibrary;
all('[data-scope]').forEach(el=>el.onclick=()=>{scope=el.dataset.scope;renderLibrary()});
$('switchProject').onclick=()=>showLibrary();
if(token)events();
else{connection(false);message('请从 hiai ui 输出的本地完整网址打开工作台。')}
