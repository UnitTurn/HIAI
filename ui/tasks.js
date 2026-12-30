"use strict";

// Project-scoped operator surface. Membership and every action are decided by the task core.
const TaskDesk=(()=>{
  const desk=$('taskDesk'),picker=$('taskProject'),tree=$('taskTree'),detail=$('taskDetail');
  const actions=$('taskActions'),editor=$('taskEditor'),form=$('taskForm'),commit=$('taskCommit');
  const stateNames={blocked:'待依赖',ready:'待开始',working:'进行中',review:'待验收',done:'已完成',cancelled:'已取消'};
  const names={create:'新建任务',approve:'验收通过',rework:'退回返工',cancel:'取消任务',takeover:'接管重派'};
  const history={...names,start:'开始执行',submit:'提交验收',delegate:'委派子任务',plan:'拆分任务',handoff:'发起移交',accept:'确认接手',decline:'拒绝接手',withdraw:'撤回移交',expired:'移交已过期',ready:'依赖已解除',reviewer_changed:'验收人变更',children_ready:'子任务已结束'};
  const managed={pending:'等待后台处理',running:'执行中',applied:'已执行本步',failed:'处理失败',stale:'执行许可已失效',unknown:'执行结果待确认'};
  const filters={all:'全部',review:'待验收',handoff:'移交中',stale:'需恢复',done:'已完成'};
  const filterBox=$('taskFilters'),search=$('taskSearch'),formError=$('taskFormError');
  const writing=new Set(),keys=new Map();
  let match=null;
  let project='',session=0,version=0,reader=null,timer=0,expiry=0,again=false;
  let list=[],members=[],selected='',view=null,filter='all',dialog=null,notice='',valid=false;
  const text=(el,s)=>{el.hidden=!s;el.textContent=s};
  const role=r=>!r?'未指定':r==='operator'?'本机操作员':r==='system'?'系统':'@'+r;
  const member=r=>members.find(m=>m.role===r);
  const task=id=>list.find(t=>t.id===id);
  const canUse=p=>enabled(p)&&p.registered===true&&p.state==='ready';
  const live=()=>desk.open&&streamReady&&canUse(rowFor(project));
  const eligible=()=>members.filter(m=>m.eligible===true);
  const roster=()=>JSON.stringify(members.map(m=>[m.role,m.title,m.host,m.mode,m.eligible]));
  const permitted=t=>Array.isArray(t?.allowed)?['approve','rework','takeover','cancel'].filter(op=>t.allowed.includes(op)):[];
  const invitation=t=>t.handoff&&t.handoff.expires_ms>Date.now()?t.handoff:null;
  const matches=(t,k)=>k==='all'||(k==='handoff'?!!invitation(t):k==='stale'?t.stale===true:t.state===k);
  const when=ms=>Number.isSafeInteger(ms)&&ms>0?stamp(ms,true):'时间未知';
  const badge=t=>'<span class="task-tag" data-state="'+esc(t.state)+'">'+esc(stateNames[t.state]||'未知')+'</span>';
  const empty=(title,guide)=>'<div class="task-empty">'+icon('list')+'<strong>'+esc(title)+'</strong><p>'+esc(guide)+'</p></div>';
  const feedback=(msg='',error=false)=>{
    const el=$('taskFeedback');el.classList.toggle('task-error',error);text(el,msg)
  };
  function keepFocus(node,markup){
    const prev=node.scrollTop,focused=document.activeElement;
    const mark=node.contains(focused)?focused.dataset.focus:null;
    if(node.innerHTML!==markup)node.innerHTML=markup;
    if(mark)[...node.querySelectorAll('[data-focus]')].find(el=>el.dataset.focus===mark)?.focus({preventScroll:true});
    node.scrollTop=prev
  }
  function syncProjects(){
    const projects=rows().filter(enabled);
    if(projects.length!==picker.length||projects.some((p,i)=>p.id!==picker[i].value||p.name!==picker[i].text)){
      picker.replaceChildren(...projects.map(p=>new Option(p.name,p.id)))
    }
    picker.value=project
  }
  function controls(){
    const busy=writing.has(project),ready=valid&&live()&&!busy;
    $('taskNew').disabled=!ready||!eligible().length;
    $('taskNew').title=eligible().length?'创建并指派给团队成员':'需要至少一位可接收任务的成员';
    $('taskRefresh').disabled=busy||!streamReady||!project;
    for(const el of actions.querySelectorAll('button'))el.disabled=!ready||!view;
    if(dialog){
      const changed=dialog.project!==project||dialog.session!==session||dialog.roster!==roster()||
        (dialog.op!=='create'&&(!view||dialog.version!==view.version||dialog.id!==view.id||!permitted(view).includes(dialog.op)));
      const invalidTarget=dialog.auto?!match?.choice:dialog.target&&!eligible().some(m=>m.role===$('taskOwner').value);
      commit.disabled=!ready||changed||invalidTarget;
      if(!busy&&(changed||!dialog.auto&&invalidTarget&&$('taskOwner').value||!ready))text(formError,'项目、成员或任务状态已变化，请返回后重新确认。')
    }
  }
  function flatten(){
    const children=new Map(),ids=new Set(list.map(t=>t.id)),seen=new Set(),result=[];
    for(const t of list){
      if(!children.has(t.parent_id))children.set(t.parent_id,[]);
      children.get(t.parent_id).push(t)
    }
    function visit(t,depth){
      if(seen.has(t.id))return;
      seen.add(t.id);result.push({t,depth});
      for(const child of children.get(t.id)||[])visit(child,depth+1)
    }
    for(const t of list)if(!ids.has(t.parent_id))visit(t,0);
    for(const t of list)visit(t,0);
    return result
  }
  function visibleTask(t){
    const q=search.value.trim().toLowerCase();
    return matches(t,filter)&&(!q||[t.title,role(t.owner),member(t.owner)?.title].join(' ').toLowerCase().includes(q))
  }
  function drawTree(){
    keepFocus(filterBox,Object.entries(filters).map(([k,v])=>
      '<button type="button" data-filter-task="'+k+'" data-focus="'+k+'" aria-pressed="'+(filter===k)+'">'+v+
      '<b>'+list.filter(t=>matches(t,k)).length+'</b></button>').join(''));
    const items=flatten().filter(({t})=>visibleTask(t));
    const html=items.map(({t,depth})=>{
      const pending=invitation(t),id=esc(t.id);
      const flag=t.stale?'需恢复':pending?'等待 '+role(pending.to)+' 接手':t.state==='blocked'?'等待依赖':'';
      return '<button class="task-row depth-'+Math.min(4,depth)+'" data-task="'+id+'" data-focus="'+id+'" aria-pressed="'+(selected===t.id)+'">'+
        '<span class="task-row-main">'+(depth?'<span class="task-branch" aria-label="子任务">↳</span>':'')+'<strong>'+esc(t.title)+'</strong>'+badge(t)+'</span>'+
        '<span class="task-row-meta">'+esc(role(t.owner))+(flag?'<span>'+esc(flag)+'</span>':'<time>'+esc(when(t.updated_ms))+'</time>')+'</span></button>'
    }).join('');
    keepFocus(tree,html||empty(list.length?'没有匹配任务':'暂无任务',list.length?'换个筛选条件或关键词。':'从右上角新建任务，明确负责人和验收标准。'))
  }
  function nextStep(t){
    const h=invitation(t);
    if(t.stale)return '原绑定已失效，任务不能由新绑定自动继承。请按可用权限接管重派或取消。';
    if(h)return '仅受邀角色 '+role(h.to)+' 可确认接手或拒绝。确认前由 '+role(t.owner)+' 继续持有。接手后可由新负责人再移交。';
    switch(t.state){
      case 'blocked':return '等待依赖项验收通过，解除阻塞后由 '+role(t.owner)+' 开始。';
      case 'ready':return '由 '+role(t.owner)+' 开始执行或发起移交。';
      case 'working':return list.some(c=>c.parent_id===t.id&&!['cancelled','done'].includes(c.state))?
        '等待子任务完成。由 '+role(t.owner)+' 验收子任务并汇总结果。':'由 '+role(t.owner)+' 自主拆分、委派、发起移交或提交验收。';
      case 'review':return '等待 '+role(t.reviewer||t.creator)+' 验收。请核对交付结果和证据。';
      case 'done':return '已通过验收。';
      case 'cancelled':return '任务已取消。';
      default:return '请刷新核对任务状态。'
    }
  }
  const block=(label,content)=>'<section class="task-block"><h4>'+label+'</h4><div>'+esc(content||'未提供')+'</div></section>';
  function related(label,ids){
    if(!ids?.length)return '';
    return '<section class="task-related"><h4>'+label+'</h4>'+ids.map(id=>{
      const row=task(id);
      if(!row)return '<span>关联任务暂不可见</span>';
      return '<button data-task="'+esc(id)+'" data-focus="'+label+esc(id)+'">'+badge(row)+'<span>'+esc(row.title)+'</span><small>'+esc(role(row.owner))+'</small>'+icon('right')+'</button>'
    }).join('')+'</section>'
  }
  function drawDetail(t,events=[]){
    view=t;
    if(!t){
      detail.innerHTML=empty('选择一项任务','这里显示任务责任、依赖、验收证据和变更记录。');
      actions.replaceChildren();controls();return
    }
    const h=invitation(t),job=t.managed;
    const steps=list.filter(c=>c.parent_id===t.id).map(c=>c.id);
    const trail=events.filter(e=>e.task_id===t.id).sort((a,b)=>b.at_ms-a.at_ms);
    const historyOpen=detail.querySelector('.task-history')?.open;
    const html='<div class="task-kicker">'+badge(t)+'<small>版本 '+esc(t.version)+' · '+esc(when(t.updated_ms))+' 更新</small></div>'+
      '<h3>'+esc(t.title)+'</h3><div class="task-people">'+[['负责人',t.owner],['创建人',t.creator],['验收人',t.reviewer]].map(([k,v])=>'<span>'+k+' <b>'+esc(role(v))+'</b></span>').join('')+'</div>'+
      (!t.parent_id||t.reviewer==='operator'?'<div class="task-coord">'+
        (t.stale?'':'<button class="link" data-open-coord="context" data-focus="context">'+icon('list')+'分层上下文</button>')+
        '<button class="link" data-open-coord="reports" data-focus="reports">'+icon('pulse')+'直属汇报</button></div>':'')+
      '<section class="task-next'+(t.stale?' task-error':h?' pending-handoff':'')+'">'+
      (t.stale?'<strong>需要恢复责任</strong>':h?'<strong>等待接手 · '+esc(role(t.owner))+' → '+esc(role(h.to))+'</strong>':'')+
      '<p>'+esc(nextStep(t))+'</p>'+
      (h?'<p>移交理由　'+esc(h.reason)+'</p>'+(h.context?'<p>交接背景　'+esc(h.context)+'</p>':'')+'<small>有效至 '+esc(when(h.expires_ms))+'</small>':'')+'</section>'+
      (job?'<section class="task-job"><strong>托管 · '+esc(role(job.role))+' · '+esc(managed[job.status]||'状态待确认')+'</strong> · 版本 '+esc(job.version)+
        '<p>'+esc(job.detail)+'</p></section>':'')+
      (job||member(t.owner)?.mode==='managed'?'<p class="task-fee">托管工作仅由独立后台处理，实际调用可能产生模型费用。</p>':'')+
      (t.feedback?block(t.feedback_kind==='decline'?'拒绝移交理由':'返工意见',t.feedback):'')+
      (t.selection?block('按技能指派依据',(t.selection.skills||[]).join('、')+'\n'+(t.selection.reason||'')):'')+
      block('验收标准',t.criteria)+(t.context?block('执行背景',t.context):'')+
      (t.result||t.evidence||t.state==='review'?'<div class="task-proof">'+block('交付结果',t.result)+block('验收证据',t.evidence)+'</div>':'')+
      (t.parent_id?related('父任务',[t.parent_id]):'')+related('依赖项',t.depends_on)+related('子任务',steps)+
      '<details class="task-history"'+(historyOpen?' open':'')+'><summary data-focus="history">变更记录 · '+trail.length+'</summary>'+
      '<p>任务编号 <code>'+esc(t.id)+'</code></p>'+
      (trail.map(e=>'<div><time>'+esc(when(e.at_ms))+'</time><b>'+esc(role(e.actor))+' · '+esc(history[e.kind]||'状态变更')+'</b><p>'+esc(e.detail)+'</p></div>').join('')||'<p>暂无变更记录</p>')+'</details>';
    keepFocus(detail,html);
    const ops=permitted(t);
    keepFocus(actions,ops.map(op=>'<button class="action '+(op==='approve'?'primary':'')+'" data-focus="'+op+'" data-task-op="'+op+'">'+names[op]+'</button>').join('')||
      '<small>当前没有可由本机操作员执行的变更</small>');
    controls()
  }

  async function api(id,query='',payload=null,signal){
    const h={...headers,'X-HIAI-Project':id};
    if(payload)h['Content-Type']='application/json';
    const res=await fetch('/api/tasks'+query,{method:payload?'POST':'GET',headers:h,cache:'no-store',
      body:payload?JSON.stringify(payload):undefined,signal});
    const data=await res.json().catch(()=>null);
    if(!res.ok)throw Error(typeof data?.error==='string'?data.error:'无法完成任务请求，请核对项目和连接。');
    if(data?.actor!=='operator'||data.project_id!==id||!Array.isArray(data.members)||!Array.isArray(data.tasks))
      throw Error('未能确认本项目的操作员视图，请重新读取。');
    return data
  }
  function stopReading(){
    ++version;reader?.abort();reader=null;again=false;
    clearTimeout(timer);clearTimeout(expiry);
    desk.removeAttribute('aria-busy')
  }
  function armExpiry(){
    clearTimeout(expiry);
    const deadlines=list.filter(invitation).map(t=>t.handoff.expires_ms);
    if(deadlines.length)expiry=setTimeout(()=>{drawTree();invalidate()},Math.max(1,Math.min(...deadlines)-Date.now()+30))
  }
  function reset(){
    stopReading();valid=false;view=null;notice='';members=[];list=[];selected='';filter='all';search.value='';
    desk.dataset.detail='';filterBox.replaceChildren();detail.replaceChildren();tree.replaceChildren();actions.replaceChildren();
    tree.scrollTop=detail.scrollTop=0;
    feedback();controls()
  }
  function unavailable(){
    if(editor.open)editor.close();
    reset();
    const p=rowFor(project);
    const guide=!enabled(p)?'项目登记已变化，请切换项目。':!p.registered?'请先在项目库登记此项目。':'请先在协作台启动团队。';
    tree.innerHTML=empty('暂时无法管理任务',guide);feedback(guide,true)
  }
  async function refresh(background=false,onlyDetail=false,linked=false){
    if(!live())return unavailable();
    if(writing.has(project)||background&&reader){again=true;return}
    stopReading();
    const id=project,ticket=version,c=reader=new AbortController();
    const current=()=>ticket===version&&project===id&&live();
    desk.setAttribute('aria-busy','true');
    if(!background){
      valid=false;controls();feedback('正在读取任务…');
      if(onlyDetail){detail.replaceChildren();actions.replaceChildren()}
    }
    try{
      if(!onlyDetail){
        const data=await api(id,'',null,c.signal);
        if(!current())return;
        members=data.members;list=data.tasks;
        if(!task(selected)){
          if(linked)throw Error('关联任务已不可见，请返回讨论核对。');
          const shown=list.filter(visibleTask);
          selected=shown.find(t=>t.state==='review')?.id||shown.find(t=>!['done','cancelled'].includes(t.state))?.id||shown[0]?.id||'';
          detail.scrollTop=0
        }
        drawTree()
      }
      if(selected){
        const wanted=selected;
        const data=await api(id,'?id='+encodeURIComponent(wanted),null,c.signal);
        if(!current())return;
        if(data.task?.id!==wanted)throw Error('任务已变化，请刷新列表。');
        const latest=new Map(data.tasks.map(t=>[t.id,t]));
        latest.set(wanted,data.task);
        const merged=new Map(list.map(t=>[t.id,t]));
        for(const [key,row] of latest)merged.set(key,row);
        list=[...merged.values()];
        members=data.members;
        if(!editor.open&&!visibleTask(data.task)){selected='';desk.dataset.detail=''}
        drawTree();valid=true;drawDetail(selected===wanted?data.task:null,data.events||[])
      }else{
        valid=true;desk.dataset.detail='';drawDetail(null)
      }
      armExpiry();
      feedback(notice||(!eligible().length?'尚无可接收任务的成员，请核对绑定和团队状态。':''));
    }catch(e){
      if(current()){
        reset();feedback(e.name==='TypeError'?'连接失败，请点击刷新重试。':e.message,true);
        tree.innerHTML=empty('无法读取任务','请检查团队状态，或点击右上角刷新。')
      }
    }finally{
      if(ticket===version){
        reader=null;desk.removeAttribute('aria-busy');controls();
        if(again)invalidate()
      }
    }
  }
  function invalidate(){
    if(!desk.open)return;
    syncProjects();
    if(!live())return unavailable();
    if(writing.has(project)||reader){again=true;return}
    clearTimeout(timer);timer=setTimeout(()=>refresh(true),140)
  }
  function select(id){
    if(!task(id)||writing.has(project))return;
    if(!visibleTask(task(id))){filter='all';search.value=''}
    notice='';selected=id;desk.dataset.detail='true';detail.scrollTop=0;view=null;drawTree();
    refresh(false,true).then(()=>{
      if(desk.open&&selected===id&&desk.dataset.detail&&!editor.open)detail.focus({preventScroll:true})
    })
  }
  function switchProject(id,linked=''){
    ++session;project=id;
    if(editor.open)editor.close();
    reset();syncProjects();
    if(linked){selected=linked;desk.dataset.detail='true'}
    if(writing.has(id))feedback('该项目仍有一次提交在处理中。');
    else refresh(false,false,!!linked)
  }
  function open(id,linked=''){
    if(!streamReady||!enabled(rowFor(id)))return;
    desk.showModal();switchProject(id,linked)
  }
  function close(){
    if(editor.open)editor.close();
    if(desk.open)desk.close();
    ++session;project='';reset();picker.replaceChildren()
  }
  function ownerNote(){
    if(dialog?.auto){text($('taskManaged'),'');return}
    const m=member($('taskOwner').value);
    const affected=dialog?.target?m:member(view?.owner);
    const cost=dialog?.op==='approve'&&members.some(r=>r.mode==='managed');
    text($('taskManaged'),affected?.mode==='managed'||cost?
      '托管工作仅在独立后台运行时处理。'+(catalog?.daemon?.state==='stopped'?'当前后台已停止。':'')+'实际调用可能产生模型费用。':'')
  }
  function assignment(auto){
    if(!dialog||dialog.op!=='create'||writing.has(project))return;
    dialog.auto=auto;
    for(const b of $('taskAssign').querySelectorAll('button'))b.setAttribute('aria-pressed',auto===(b.dataset.assign==='auto'));
    $('taskOwnerBox').hidden=$('taskOwner').disabled=auto;
    $('taskOwner').required=!auto;
    $('taskMatch').hidden=!auto;
    match?.clear();match=auto?Collab.matcher($('taskMatch'),project,{change:controls}):null;
    $('taskEffect').textContent=auto?'仅自动指派给桌面原会话。最终负责人以提交时的技能和容量匹配结果为准。':
      '任务将指派给所选成员，只有角色本人可以开始、拆分和提交结果。';
    ownerNote();controls()
  }
  $('taskAssign').onclick=e=>{
    const b=e.target.closest('[data-assign]');if(b)assignment(b.dataset.assign==='auto')
  };
  function edit(op){
    const create=op==='create',target=create||op==='takeover';
    if(!live()||!valid||writing.has(project)||editor.open||(!create&&!permitted(view).includes(op)))return;
    dialog={op,target,project,session,roster:roster(),id:create?null:view.id,version:create?null:view.version};
    form.reset();text(formError,'');
    $('taskEditorTitle').textContent=names[op];
    $('taskSubject').textContent=rowFor(project).name+' · 本机操作员'+(create?'':' · '+view.title+' · 版本 '+view.version);
    for(const [field,show] of Object.entries({Title:create,Criteria:create,Context:create,Owner:target,Reason:['cancel','takeover','rework'].includes(op)})){
      $('task'+field+'Box').hidden=!show;
      $('task'+field).required=show&&field!=='Context';
      $('task'+field).disabled=!show
    }
    const people=eligible();
    $('taskOwner').replaceChildren(new Option('请选择接收成员',''),...people.map(m=>new Option(m.title+' · @'+m.role+' · '+(m.mode==='managed'?'托管':'原会话'),m.role)));
    $('taskReason').placeholder=op==='takeover'?'说明需要由操作员重新指定负责人的原因':op==='cancel'?'说明取消原因':'说明尚未满足的验收条件';
    $('taskEffect').textContent={
      create:'任务将指派给所选成员，提交后按任务状态通知负责人。只有角色本人可以开始、拆分和提交结果。',
      approve:'确认交付结果和证据符合验收标准。通过后任务完成，符合条件的依赖项可以开始。',
      rework:'将任务退回 '+role(view?.owner)+' 继续处理，保留原有成果和证据。',
      cancel:'取消后无法恢复，所有尚未结束的子任务也会被取消。理由将记入历史。',
      takeover:'由本机操作员直接指定新负责人，关联子任务的验收人会随之变更，待验收任务将回到进行中。理由将记入历史。此操作不代表接收角色已确认移交。'
    }[op];
    commit.textContent=create?'创建并指派':'确认'+names[op];commit.classList.toggle('task-danger',op==='cancel'||op==='takeover');
    $('taskAssign').hidden=!create;
    if(create)assignment(false);
    controls();ownerNote();
    if(target&&!people.length)text(formError,'没有可接收任务的成员，请先核对绑定。');
    editor.showModal();
    $(create?'taskTitle':target?'taskOwner':op==='approve'?'taskDismiss':'taskReason').focus()
  }
  function noticeText(data){
    const notes=[data.duplicate?'该操作已处理，没有重复创建或执行。':'任务已更新。'];
    const delivery={pending:'等待投递',stale:'已失效',hook_pending:'等待原会话接收',agentapi_accepted:'已通知',codex_queued:'已入队',
      retry_pending:'自动恢复中',push_failed:'通知失败',delivery_unknown:'结果待确认',read:'已签收',team_failed:'托管处理失败'};
    const messages=(data.notifications||[]).map(n=>role(n.role)+' '+(delivery[n.status]||'已登记通知'));
    if(messages.length)notes.push(messages.join('、')+'。');
    if(data.notification_warning)notes.push(data.notification_warning);
    return notes.join(' ')
  }
  async function submit(e){
    e.preventDefault();
    if(!dialog||!editor.open||!live()||!valid||writing.has(project)||commit.disabled)return;
    const {op,id,version:expected,target,project:pid,session:origin}=dialog;
    if(pid!==project||session!==origin||dialog.roster!==roster())return controls();
    if(op!=='create'&&(!permitted(view).includes(op)||view.id!==id||view.version!==expected))return controls();
    const payload=op==='create'?{op,title:$('taskTitle').value.trim(),criteria:$('taskCriteria').value.trim()}:{op,id,version:expected};
    if(dialog.auto){
      if(!match?.choice)return;
      payload.to='auto';payload.skills=match.choice.skills
    }else if(target){
      if(!eligible().some(m=>m.role===$('taskOwner').value))return controls();
      payload.to='@'+$('taskOwner').value
    }
    if(op==='create'&&$('taskContext').value.trim())payload.context=$('taskContext').value.trim();
    if($('taskReason').required)payload.reason=$('taskReason').value.trim();
    if(Object.values(payload).some(v=>v===''))return text(formError,'请填写必填内容，不能只包含空格。');
    const identity=JSON.stringify([pid,payload]);
    payload.key=keys.get(identity)||crypto.randomUUID();keys.set(identity,payload.key);
    stopReading();writing.add(pid);text(formError,'');controls();
    const label=commit.textContent;commit.textContent='正在提交…';
    const enabledInputs=[...form.querySelectorAll('input:enabled,textarea:enabled,select:enabled,[data-assign],.c-preview')];
    enabledInputs.forEach(el=>el.disabled=true);
    try{
      const data=await api(pid,'',payload);
      keys.delete(identity);
      if(session!==origin||!live())return;
      if(editor.open)editor.close();
      valid=false;selected=data.task?.id||id||'';notice=noticeText(data);filter='all';search.value='';
      feedback(notice);
      desk.dataset.detail=selected?'true':'';
      detail.scrollTop=0
    }catch(err){
      if(session!==origin||!live())return;
      const msg=err.name==='TypeError'?'未收到操作回执。可用相同内容安全重试，或先刷新核对。':err.message;
      if(editor.open)text(formError,msg);else feedback(msg,true)
    }finally{
      writing.delete(pid);
      if(project===pid&&desk.open){
        if(session===origin){
          commit.textContent=label;
          enabledInputs.forEach(el=>el.disabled=false)
        }
        controls();
        if(!editor.open||again)refresh(true)
      }
    }
  }
  picker.onchange=()=>switchProject(picker.value);
  tree.onclick=detail.onclick=e=>{const b=e.target.closest('[data-task]');if(b)select(b.dataset.task)};
  detail.addEventListener('click',e=>{
    const next=e.target.closest('[data-open-coord]')?.dataset.openCoord;
    if(next&&view&&live()&&valid)Coord.open(project,next,view.id)
  });
  function applyFilter(){
    if(view&&!visibleTask(view)){
      selected='';drawDetail(null)
    }
    drawTree()
  }
  filterBox.onclick=e=>{
    const button=e.target.closest('[data-filter-task]');
    if(button){filter=button.dataset.filterTask;applyFilter()}
  };
  actions.onclick=e=>{const op=e.target.closest('[data-task-op]')?.dataset.taskOp;if(op)edit(op)};
  search.oninput=applyFilter;
  $('taskBack').onclick=()=>{
    desk.dataset.detail='';
    (tree.querySelector('[aria-pressed=true]')||search).focus()
  };
  $('taskNew').onclick=()=>edit('create');
  $('taskOwner').onchange=()=>{ownerNote();controls()};
  $('taskDismiss').onclick=()=>editor.close();
  form.onsubmit=submit;
  editor.onclose=()=>{
    if(editor.open)return;
    dialog=null;form.reset();text(formError,'');text($('taskManaged'),'');
    match?.clear();match=null;$('taskMatch').hidden=true;
    $('taskSubject').textContent=$('taskEffect').textContent='';$('taskOwner').replaceChildren()
  };
  $('taskRefresh').onclick=()=>{notice='';refresh()};
  $('taskClose').onclick=close;
  desk.oncancel=e=>{e.preventDefault();close()};
  desk.onclose=()=>{if(!desk.open&&project)close()};
  $('teamTasks').onclick=()=>open(activeProject);
  return {open,close,invalidate}
})();
