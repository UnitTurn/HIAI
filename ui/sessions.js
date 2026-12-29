"use strict";

// A portable manifest contains only the startup preference. An actual peer
// selection is scoped to the open project and saved only in the local mailbox.
const provisionTypes=[['managed','托管','network'],['desktop','新建桌面版会话','desktop'],['existing','绑定已有会话','linkSession']];
Object.assign(paths,{
  desktop:'M4 4h16a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1ZM12 16v4M8 20h8',
  linkSession:'M9 14l6-6M7 11l-2 2a4.2 4.2 0 1 0 6 6l2-2M17 13l2-2a4.2 4.2 0 1 0-6-6l-2 2'
});
Object.assign(statusNames,{needs_binding:'待绑定',pending_desktop:'待新建'});
function modeButtons(choice,name){
  return '<div class="mode-toggle" role="group" aria-label="'+esc(name)+'的会话方式">'+provisionTypes.map(([value,label,symbol])=>
    '<button type="button" data-provision="'+value+'" aria-pressed="'+(choice===value)+'" title="'+label+'">'+icon(symbol)+'<span>'+label+'</span></button>'
  ).join('')+'</div>'
}
function chooseMode(row,value){
  for(const el of row.querySelectorAll('[data-provision]'))el.setAttribute('aria-pressed',el.dataset.provision===value)
}
function summaryFor(list){
  return provisionTypes.map(([key,label])=>{
    const n=list.filter(m=>(m.provision||'managed')===key).length;
    return n?n+' '+({managed:'托管',desktop:'桌面',existing:'已有'})[key]:''
  }).filter(Boolean).join('  ·  ')
}
let presetsDraft={};
function beginProjectModes(create){
  presetsDraft={};$('projectModes').hidden=!create;
  if(create)renderProjectModes()
}
function renderProjectModes(){
  const preset=$('projectForm').elements.preset.value;
  const spec=catalog?.presets?.[preset];
  $('projectModes').hidden=!spec;
  if(!spec)return;
  const rows=presetsDraft[preset]??=spec.members.map(m=>({...m,provision:'managed'}));
  $('newModeRows').innerHTML=rows.map((m,i)=>'<div class="new-mode" data-slot="'+i+'"><div class="new-identity">'+avatar(i)+
    '<div><b>'+esc(m.title)+'</b><small>'+(m.harness==='codex'?'Codex':'AGY')+' · @'+esc(m.role)+'</small></div></div>'+
    modeButtons(m.provision,m.title)+'</div>').join('');
  function note(){
    $('newModeSummary').textContent=summaryFor(rows);
    const tip=[];
    if(rows.some(m=>m.provision==='managed'))tip.push('托管角色在后台运行。');
    if(rows.some(m=>m.provision==='desktop'))tip.push('启动团队时，在对应桌面端创建或复用同名、同目录的项目，新会话归入该项目。');
    if(rows.some(m=>m.provision==='existing'))tip.push('新目录暂无登记。创建后打开原会话并在本项目登记，再选择地址。');
    $('newModeNote').textContent=tip.join('')
  }
  $('newModeRows').onclick=e=>{
    const button=e.target.closest('[data-provision]');if(!button)return;
    const row=button.closest('[data-slot]');rows[+row.dataset.slot].provision=button.dataset.provision;
    chooseMode(row,button.dataset.provision);note()
  };
  note()
}
function newProjectModes(){
  const rows=presetsDraft[$('projectForm').elements.preset.value]||[];
  return Object.fromEntries(rows.map(m=>[m.role,m.provision]))
}
$('presetBox').onchange=renderProjectModes;

let editorPlan=null,editorFetch=0;
function beginEditorPlan(){
  editorPlan={id:activeProject,revision:data.team.revision,original:members().map(m=>({...m})),sessions:[],loading:false,error:'',ticket:++editorFetch};
  refreshEditorSessions()
}
function planMember(m,keep=false){
  const original=editorPlan?.original.find(old=>old.role===m.role&&old.harness===m.harness);
  const prev=keep&&draft?.members.find(old=>old.role===m.role&&old.harness===m.harness);
  const saved=original?.mode==='native'?original.address:'';
  const provision=m.provision || (m.mode==='native'?'existing':(keep&&prev?.provision)||'managed');
  const address=provision==='existing'?(prev?.address||saved):'';
  return {role:m.role,title:m.title,harness:m.harness,instructions:m.instructions,provision,address,declaration:m.declaration}
}
function originOf(m){return editorPlan?.original.find(x=>x.role===m.role&&x.harness===m.harness)}
function showSessionControl(el,m){
  el.innerHTML=modeButtons(m.provision,m.title)+'<div class="local-choice"></div>';
  el.querySelector('.mode-toggle').onclick=e=>{
    const btn=e.target.closest('[data-provision]');if(!btn)return;
    if(btn.dataset.provision===m.provision)return;
    m.provision=btn.dataset.provision;
    const old=originOf(m);
    if(m.provision==='existing'&&!m.address&&old?.mode==='native')m.address=old.address;
    chooseMode(el,m.provision);
    markDraft();drawOptions()
  };
}
function drawOptions(){
  if(!draft||!editorPlan)return;
  $('modeSummary').textContent=summaryFor(draft.members);
  all('#members .local-choice').forEach((el,i)=>{
    const m=draft.members[i], prev=originOf(m);
    if(!m)return;
    const wasPin=prev?.mode==='native';
    if(m.provision==='managed'){
      el.textContent=wasPin?'保存将解除当前绑定。启动时由 HIAI 管理独立会话。':'由 HIAI 在后台创建或复用，不占用桌面窗口。';
    }else if(m.provision==='desktop'){
      if(prev?.provision==='desktop'&&wasPin)el.textContent='已创建并绑定。再次启动将复用此桌面会话。';
      else if(prev?.desktop_pending)el.textContent='上次创建尚未确认，请先在角色信息中处理原请求。';
      else el.textContent=(wasPin?'保存将解除当前绑定。':'')+'启动时归入 '+(m.harness==='codex'?'Codex':'AGY')+' 桌面项目「'+data.project+'」。'+(m.harness==='codex'?'':'请提前打开 AGY 并登录。');
    }else{
      const matches=editorPlan.sessions.filter(p=>fitsRole(m,p)&&p.eligible);
      el.innerHTML='<select aria-label="'+esc(m.title)+'的已有会话" class="pick-existing"></select><small></small>';
      const select=el.querySelector('select');
      select.add(new Option(editorPlan.loading?'正在读取会话…':matches.length?'请选择本项目已登记的会话':'暂无可选原会话，可保存后再绑定',''));
      for(const p of matches){
        const other=draft.members.find(x=>x!==m&&x.provision==='existing'&&x.address===p.address);
        const hint=(p.current?'本次工作台来源 · ':'')+(p.role?'@'+p.role+' · ':'');
        const item=new Option(hint+p.address+' · '+stamp(p.touched_ms,true),p.address);
        item.disabled=!!other;select.add(item)
      }
      if(m.address&&!matches.some(x=>x.address===m.address)){
        const bound=editorPlan.sessions.find(p=>p.address===m.address);
        select.add(new Option('当前绑定 · '+(bound?sessionState(bound)+' · ':'')+m.address,m.address))
      }
      select.value=m.address||'';select.disabled=editorPlan.loading;
      select.onchange=()=>{m.address=select.value;markDraft();drawOptions()};
      el.querySelector('small').textContent=editorPlan.error||(m.address?'保留原会话上下文与权限，地址只存本机。':'若暂不选地址，启动前需完成绑定。')
    }
  })
}
async function refreshEditorSessions(){
  const view=editorPlan;if(!view)return;
  const ticket=++editorFetch;view.loading=true;view.error='';$('refreshEditorSessions').disabled=true;
  try{
    const info=await request('details',undefined,view.id);
    if(view!==editorPlan||ticket!==editorFetch||info.id!==view.id)return;
    view.sessions=info.sessions;
  }catch(e){view.error=e.message}
  finally{
    if(view===editorPlan&&ticket===editorFetch){
      view.loading=false;$('refreshEditorSessions').disabled=false;drawOptions()
    }
  }
}
$('refreshEditorSessions').onclick=refreshEditorSessions;
function planSelections(list){
  const selections=[],seen=new Set();
  for(const m of list){
    const prior=editorPlan.original.find(p=>p.role===m.role&&p.binding_token);
    const keepDesktop=prior?.provision==='desktop'&&m.provision==='desktop'&&prior.harness===m.harness;
    const address=keepDesktop?prior.address:(m.provision==='existing'&&m.address?m.address:null);
    if(address){
      if(seen.has(address))throw Error('同一个会话不能同时绑定多个角色。');
      seen.add(address)
    }
    if((prior?.address||null)!==address || (prior&&!prior.address&&!address))selections.push({role:m.role,address,token:prior?.binding_token??null})
  }
  for(const prior of editorPlan.original){
    if(prior.binding_token&&!list.some(m=>m.role===prior.role))selections.push({role:prior.role,address:null,token:prior.binding_token})
  }
  return selections
}
async function saveSessionPlan(){
  const view=editorPlan;
  if(!view||view.id!==activeProject||busy())return;
  const text=printDraft();
  try{
    let list=draft?.members||[];
    if($('builder').hidden){
      const result=await request('action',{action:'validate',text},view.id);
      if(editorPlan!==view||!$('editor').open||$('toml').value!==text)return;
      list=result.spec.members.map(m=>planMember(m,true))
    }
    const changes=planSelections(list);
    const args={action:'save',before:originalText,text,revision:view.revision,selections:changes};
    const save=()=>action(args,()=>{
      $('editor').close();message('');
      toast(list.some(m=>m.provision==='existing'&&!m.address)?'已保存，请在启动前绑定剩余角色':'已保存团队配置，未启动模型')
    });
    const replacing=changes.filter(c=>c.token).map(c=>'@'+c.role);
    if(replacing.length)ask('确认修改会话绑定？','保存将更换或解除 '+replacing.join('、')+' 的本地绑定，原会话和消息会保留。新桌面会话将在启动团队时创建。',save);
    else save()
  }catch(e){$('validation').textContent=e.message;$('validation').className='fail'}
}
$('editor').addEventListener('close',()=>{editorPlan=null;++editorFetch});
function startSummary(){
  const unbound=members().filter(m=>m.phase==='needs_binding');
  const desktop=members().filter(m=>m.provision==='desktop'&&!m.address);
  const newDesktop=desktop.filter(m=>!m.desktop_pending);
  const blocked=desktop.find(m=>m.desktop_pending&&!m.desktop_pending.recoverable);
  return {unbound,desktop,newDesktop,blocked}
}
function planLabel(m){
  if(m.provision==='desktop')return m.address?'桌面会话':'新建桌面版会话';
  if(m.mode==='native'||m.provision==='existing')return m.address?'原会话':'绑定已有会话';
  return '托管角色'
}
function desktopCheckMessage(result){
  const side=result.sidebar;
  if(!side)return ['confirmed','已核对桌面项目、目录和会话 ID'];
  if(!side.compatibility)return ['','后台归属已确认。此版本未识别到可核对的独立侧栏。'];
  if(side.registered){
    const scope=side.read_only?' · '+side.root_count+' 个目录（只读）':'';
    return ['confirmed',(side.inserted?'已备份并补齐登记。':'')+'后台和侧栏归属一致，已核对项目、排序和会话 ID'+scope];
  }
  if(side.read_only)return ['failed','多目录项目只做核对。请在 Codex 桌面端确认原会话所属项目。'];
  if(side.state==='unassigned')return ['failed','Codex 将这条会话标为项目外对话。请在桌面端将原会话移入目标项目，再核对归属。'];
  const notice=side.desktop_running?'检测到 Codex 正在运行，未写入。':'';
  if(side.state==='missing_project')return ['failed',notice+'后台已登记，侧栏缺少项目。保存工作并完全退出 Codex，再点「同步 Codex 侧栏」。'];
  return ['failed',notice+'侧栏已有项目，原会话尚未归入。可在桌面端将原会话移入项目，或完全退出 Codex 后同步。']
}
function showRecovery(m){
  const box=$('desktopRecovery'),p=m.desktop_pending;
  box.replaceChildren();
  if(m.desktop_project){
    const project=m.desktop_project;
    const detail=document.createElement('section');
    detail.className='desktop-project';
    detail.innerHTML='<div>'+icon('folder')+'<b>'+esc(project.name)+'</b><span class="project-role">@'+esc(m.role)+'</span></div>'+
      '<code>'+esc(project.path)+'</code><small>'+esc(m.harness==='codex'?'Codex':'AGY')+' 项目 ID</small><code>'+esc(project.id)+'</code>'+
      '<small>原会话 ID</small><code>'+esc(m.address.split(':').at(-1))+'</code>'+
      '<small>后台登记于 '+esc(stamp(project.verified_ms,true))+'</small>';
    const buttons=document.createElement('div'),status=document.createElement('small');
    const sidebarId=document.createElement('code');
    sidebarId.hidden=true;
    status.setAttribute('role','status');
    const projectKey=activeProject;
    async function verify(sync){
      if(activeProject!==projectKey||!detail.isConnected)return;
      for(const b of buttons.querySelectorAll('button'))b.disabled=true;
      status.className='';status.textContent='正在核对本机桌面记录…';
      sidebarId.hidden=true;
      try{
        const result=await request('action',{action:'check_desktop_project',role:m.role,address:m.address,sync_sidebar:sync},projectKey);
        if(activeProject!==projectKey||!detail.isConnected)return;
        const [tone,label]=desktopCheckMessage(result);
        status.className=tone;
        status.textContent=label;
        status.title='核对时间 '+stamp(result.checked_ms,true);
        const side=result.sidebar;
        if(side?.sidebar_id){
          sidebarId.textContent='侧栏 ID  '+side.sidebar_id;sidebarId.hidden=false
        }
        const fix=buttons.querySelector('#syncSidebar');
        if(fix)fix.hidden=!!side?.read_only||side?.registered===true||side?.state==='unassigned'||!side?.compatibility;
      }catch(e){status.className='failed';status.textContent=e.message}
      finally{for(const b of buttons.querySelectorAll('button'))b.disabled=false}
    }
    const check=document.createElement('button');check.id='checkDesktopProject';check.className='link';
    check.textContent='核对桌面归属';check.onclick=()=>verify(false);buttons.append(check);
    if(m.harness==='codex'){
      const sync=document.createElement('button');sync.id='syncSidebar';sync.className='link';
      sync.textContent='同步 Codex 侧栏';
      sync.onclick=()=>ask('核对并补齐侧栏登记？','桌面运行时只核对。完全退出 Codex 后，HIAI 会先备份再补齐此项目和原会话的缺失登记。同名冲突、多目录或已移至其他项目的会话不会改动。',()=>verify(true));
      buttons.append(sync)
    }
    detail.append(buttons,status,sidebarId);
    box.append(detail)
  }
  const address=p?.address||m.address;
  if(p){
    const note=document.createElement('p');note.className='mode-help';
    note.textContent=(p.recoverable?'再次启动只会核对本次请求或重新打开同一会话。':'上次创建未完整确认。请检查桌面应用，优先绑定已创建的会话。')+(p.address?' '+p.address:'');
    box.append(note)
  }
  if(address?.startsWith('codex:')&&(p||m.mode==='native')){
    const open=document.createElement('button');open.className='action';open.textContent='在 Codex 桌面打开';
    open.onclick=()=>{$('profile').close();action({action:'open_desktop',role:m.role,address},()=>toast('已请求打开原会话'))};box.append(open)
  }
  if(p){
    if(p.phase==='opened'&&p.address?.startsWith('codex:')&&m.provision==='desktop'){
      const use=document.createElement('button');use.className='action primary';use.textContent='核验并沿用此会话';
      use.onclick=()=>{
        $('profile').close();
        ask('已确认桌面会话属于这个角色？','将按会话编号、来源和目录核验这条已创建的会话。不会发送第二次报到请求。',()=>action({action:'confirm_desktop',role:m.role,token:p.token},()=>toast('已恢复桌面会话，点击启动团队继续。')))
      };
      box.append(use)
    }
    const reset=document.createElement('button');reset.className='action';reset.textContent='清除待确认记录';
    reset.onclick=()=>{
      $('profile').close();
      ask('确定已检查过桌面应用？','这只会清除创建请求，不会删除已有会话。清除后再次启动可能创建第二条会话。',()=>action({action:'reset_desktop',role:m.role,token:p.token},()=>toast('已清除请求，原会话保留')))
    };
    box.append(reset)
  }
}
