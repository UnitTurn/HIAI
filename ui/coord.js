"use strict";

// Project-scoped, operator-only coordination. The dialog reads on demand,
// then reconciles the visible page on the existing workbench event stream.
const Coord=(()=>{
  const desk=$('coordDesk'),editor=$('coordEditor'),form=$('coForm'),fields=$('coFields'),commit=$('coSubmit');
  const picker=$('coordProject'),tabs=$('coordTabs'),scope=$('coScope'),query=$('coQuery'),task=$('coTask');
  const budget=$('coBudget'),notice=$('coNotice'),body=$('coContent'),pager=$('coPager');
  const scopes={project:'项目',role:'角色',task:'任务'};
  const states={active:'有效',revoked:'已撤销',stale:'已失效',superseded:'旧版',open:'待答复',answered:'已答复',posted:'已记录',
    blocked:'待依赖',ready:'待开始',working:'进行中',review:'待验收',done:'已完成',cancelled:'已取消'};
  const kinds={progress:'进度',decision:'决策请求',blocker:'阻塞',rollup:'汇总',answer:'答复'};
  const labels={remember:'新增记忆',revise:'修订',revoke:'撤销',answer:'答复',history:'修订记录'};
  const valid=n=>Number.isSafeInteger(n)&&n>=0;
  const num=n=>valid(n)?n.toLocaleString('zh-CN'):'未知';
  const person=r=>!r?'未知':r==='operator'?'本机操作员':r==='system'?'系统':'@'+r;
  const when=ms=>valid(ms)&&ms>0?stamp(ms,true):'时间未知';
  const tag=(s,tone='')=>'<span class="co-pill '+tone+'">'+esc(s)+'</span>';
  const empty=(title,description='')=>'<div class="co-empty">'+icon('list')+'<b>'+esc(title)+'</b><p>'+esc(description)+'</p></div>';
  const button=(id,label,style='link')=>'<button type="button" data-co="'+id+'" class="'+style+'">'+label+'</button>';
  const timed=(row)=>'<small>版本 '+num(row.version)+' · '+esc(when(row.updated_ms||row.created_ms))+'</small>';
  const visible=m=>m?.state==='active'||m?.state==='superseded';
  const allows=(m,op)=>Array.isArray(m?.allowed)&&m.allowed.includes(op);
  const answerable=r=>r?.state==='open'&&r.to==='operator'&&allows(r,'answer');
  const ready=id=>streamReady&&enabled(rowFor(id))&&rowFor(id).registered===true&&rowFor(id).state==='ready';
  const edits=new Set(),uncertain=new Map();
  let project='',view='memories',selected='',taskId='',generation=0,loading=null,changed=false,timer=0;
  let snapshot=null,history=null,historyRead=null,draft=null,after=0,previous=[],term='',size=2400;
  let tasks=[];
  function say(text='',error=false){
    notice.textContent=text;notice.hidden=!text;notice.classList.toggle('co-error',error)
  }
  async function request(id,params,signal,write=false){
    const h={...headers,'X-HIAI-Project':id};
    const path=params===null?'tasks?view=coord':write?'coord':'coord?'+new URLSearchParams(params);
    if(write)h['Content-Type']='application/json';
    const res=await fetch('/api/'+path,{headers:h,method:write?'POST':'GET',body:write?JSON.stringify(params):undefined,signal,cache:'no-store',redirect:'error'});
    const data=await res.json().catch(()=>null);
    if(!res.ok)throw Object.assign(Error(typeof data?.error==='string'?data.error:'当前项目不可用，请检查登记和连接。'),{status:res.status});
    if(data?.actor!=='operator'||data.project_id!==id)throw Error('项目或身份已变化，请重新选择。');
    return data
  }
  function setProjectOptions(){
    const options=rows().filter(enabled);
    if(options.length!==picker.length||options.some((p,i)=>picker[i].value!==p.id||picker[i].text!==p.name))
      picker.replaceChildren(...options.map(p=>new Option(p.name,p.id)));
    picker.value=project
  }
  function taskOptions(){
    // Task titles are navigation hints. Never use /api/tasks bodies to
    // construct a context, derive answer rights or fill a memory.
    const options=tasks.map(t=>new Option(t.title+' · '+person(t.owner),t.id));
    if(view==='reports')options.unshift(new Option('我的待决事项',''));
    else if(!options.length)options.push(new Option('暂无可选任务',''));
    task.replaceChildren(...options);task.value=taskId;
    task.disabled=!tasks.length
  }
  function stop(){
    clearTimeout(timer);timer=0;changed=false;
    loading?.abort();loading=null;historyRead?.abort();historyRead=null;
    body.removeAttribute('aria-busy')
  }
  function forget(){
    draft=null;fields.replaceChildren();$('coSubject').textContent='';$('coError').textContent='';
    if(editor.open)editor.close()
  }
  function discard(){
    stop();forget();snapshot=null;history=null;tasks=[];uncertain.clear();task.replaceChildren();
    body.replaceChildren();pager.replaceChildren();$('coNew').disabled=true
  }
  function clearPage(){
    after=0;previous=[];history=null;selected='';body.scrollTop=0;desk.dataset.item=''
  }
  function invalidateAccess(){
    ++generation;discard();clearPage();query.value=term='';scope.value='';
    body.innerHTML=empty('当前项目不可用','请选择已登记并启动团队的项目。');
    say('无法继续查看此项目的协作资料。',true)
  }
  function showTools(){
    const memories=view==='memories',context=view==='context';
    for(const id of ['coScope','coFind','coSearch','coNew'])$(id).hidden=!memories;
    task.hidden=!context&&view!=='reports';
    $('coBudgetBox').hidden=$('coApply').hidden=budget.disabled=!context;
    $('coToolsHint').hidden=memories||context;
    $('coToolsHint').textContent=view==='events'?'仅展示授权范围内的变更元数据。':'操作员仅答复本人收到的待决事项。';
    for(const tab of tabs.children){
      const active=tab.dataset.coView===view;
      tab.setAttribute('aria-selected',active);tab.tabIndex=active?0:-1;
      if(active)$('coPanel').setAttribute('aria-labelledby',tab.id)
    }
    desk.dataset.view=view
  }
  function item(){
    return snapshot?.memories?.find(m=>m.id===selected)
  }
  function findReport(id){
    return snapshot?.reports?.find(r=>r.id===id)||snapshot?.children?.map(c=>c.latest).find(r=>r?.id===id)
  }
  function syncControls(){
    const busy=edits.has(project),live=ready(project)&&desk.open;
    $('coNew').disabled=busy||!live||!snapshot;
    $('coordRefresh').disabled=!live||busy;
    for(const b of body.querySelectorAll('button[data-co],button[data-answer]'))b.disabled=busy||!live;
    commit.disabled=busy||!live||!draft;
    if(!draft||busy)return;
    const prior=draft.op==='answer'?findReport(draft.id):item();
    if(draft.id&&(!prior||prior.id!==draft.id||prior.version!==draft.version||
      (draft.op==='answer'?!answerable(prior):!allows(prior,draft.op)||prior.state!==draft.state))){
      forget();say('记录已更新或失效，已关闭旧版本。请核对后再操作。',true)
    }
  }

  function scopeLabel(m){
    if(m.scope==='role')return '角色 · '+person(m.role);
    if(m.scope==='task'){
      return '任务'+(m.task_id?' · '+m.task_id.slice(0,8):'')
    }
    return scopes[m.scope]||'未标明'
  }
  const pill=m=>tag(states[m.state]||'未知',m.state==='active'?'mint':m.state==='open'?'gold':'');
  const copy=(title,text)=>text?'<div class="co-block"><h4>'+title+'</h4><p>'+esc(text)+'</p></div>':'';
  function memoryDetail(m){
    if(!m)return empty('选择一条记忆','查看来源、版本与可用操作。');
    const action=op=>allows(m,op)?button(op,labels[op],op==='revoke'?'link co-danger':'link'):'';
    const meta='<div class="co-heading">'+pill(m)+timed(m)+'</div>';
    return meta+(visible(m)?'<h2>'+esc(m.title)+'</h2><p class="co-meta">'+esc(scopeLabel(m))+' · '+esc(person(m.author))+' 记录</p>'+
      '<p class="co-body">'+esc(m.text)+'</p>'+copy('来源',m.source):
      empty(states[m.state]||'已失效','仅保留状态与版本信息。'))+
      '<div class="co-actions">'+action('history')+(visible(m)?action('revise'):'')+action('revoke')+'</div>'+
      '<div id="coVersions"></div>'
  }
  function drawHistory(){
    const target=$('coVersions');
    if(!history||!target)return;
    target.innerHTML='<h3>修订记录</h3>'+history.memories.map(m=>
      '<article><div class="co-heading">'+pill(m)+timed(m)+'</div>'+
      (visible(m)&&visible(item())?copy(esc(m.title),m.text)+copy('来源',m.source):'')+'</article>'
    ).join('')+(history.has_more?button('moreHistory','下一页修订'):'')
  }
  function drawMemory(){
    const data=snapshot.memories;
    if(!data.length)return empty(term||scope.value?'没有匹配的记忆':'暂无可见记忆','仅展示当前项目和身份有权读取的记录。');
    if(!item())selected=data[0].id;
    const rows=data.map(m=>'<button class="co-record" data-memory="'+esc(m.id)+'" data-focus="'+esc(m.id)+'" aria-pressed="'+(m.id===selected)+'">'+
      '<span>'+tag(scopes[m.scope]||'记忆')+'<small>v'+num(m.version)+'</small></span>'+
      '<strong>'+esc(visible(m)?m.title:states[m.state]||'已失效')+'</strong>'+
      '<small>'+esc(visible(m)?person(m.author)+' · ':'')+esc(when(m.updated_ms||m.created_ms))+'</small></button>').join('');
    return '<div class="co-split"><div id="coList">'+rows+'</div><article id="coMemory">'+
      button('back','‹ 返回记忆列表')+memoryDetail(item())+'</article></div>'
  }
  function taskBanner(t){
    if(!t)return '';
    return '<div class="co-task"><div><h3>'+esc(t.title)+'</h3><small>负责人 '+esc(person(t.owner))+
      ' · 验收人 '+esc(person(t.reviewer))+' · 任务版本 '+num(t.version)+'</small></div>'+pill(t)+'</div>'
  }
  const layerNames={project:'项目',task:'任务',role:'角色',dependency:'依赖',dependencies:'依赖',memory:'记忆',report:'汇报',
    reports:'汇报',handoff:'交接',pending:'待决',child:'直属子项',children:'直属子项',delivery:'交付',current:'当前任务',
    brief:'任务摘要',criteria:'验收条件',context:'背景',requirements:'任务要求',progress:'进度',decision:'决策',blocker:'阻塞',result:'交付结果',evidence:'证据',
    stale:'已失效',revoked:'已撤销',rollup:'汇总',rework:'返工意见',decline:'移交反馈'};
  const incomplete=s=>s.partial===true||s.omitted>0||s.sections?.some(part=>part.truncated);
  function drawContext(){
    const s=snapshot;
    const title=after?'增量 · 自 #'+num(after):'当前上下文';
    const cap=s.budget,used=s.used;
    return '<div class="co-section">'+taskBanner(s.task)+
      '<div class="co-budget"><div class="co-heading"><b>'+title+'</b><span>已用 '+num(used)+' / '+num(cap)+' 字符 · 省略 '+num(s.omitted)+' 项</span></div>'+
      '<meter min="0" max="'+cap+'" value="'+used+'" aria-label="上下文预算使用量"></meter>'+
      '<small>标题、来源与正文共用预算。增量保留静态任务要求。</small>'+
      (incomplete(s)?'<p class="co-limit">内容未完整展示，已保留原增量位置。请提高预算或在记忆、汇报中分页查阅。</p>':'')+'</div>'+
      (s.sections.length?s.sections.map((part,i)=>{
        const layer=layerNames[part.layer]||part.layer||'资料',kind=layerNames[part.kind]||part.kind;
        if(['revoked','stale'].includes(part.kind))return '<article class="co-layer">'+tag(layer+' · '+kind)+' <small>仅保留失效标志</small></article>';
        return '<article class="co-layer"><div class="co-heading"><div><small>'+String(i+1).padStart(2,'0')+'</small>'+
          tag(layer+(kind&&kind!==layer?' · '+kind:''),'iris')+(part.truncated?tag('已截断','gold'):'')+'</div>'+
          (valid(part.seq)?'<small>#'+num(part.seq)+'</small>':'')+'</div>'+
          (part.title?'<h3>'+esc(part.title)+'</h3>':'')+
          (part.text?'<p class="co-body">'+esc(part.text)+'</p>':'')+
          (part.source?'<small>来源 · '+esc(part.source==='operator'&&part.kind!=='memory'?'本机操作员':part.source)+'</small>':'')+'</article>'
      }).join(''):empty('预算内暂无可展示的内容','可调整预算或返回完整视图。'))+'</div>'
  }
  function showReport(r){
    if(!r)return '<small>尚无可见汇报</small>';
    if(r.state==='stale')return '<div class="co-heading">'+pill(r)+timed(r)+'</div>';
    const answer=answerable(r)?'<button class="action" data-answer="'+esc(r.id)+'" data-focus="answer-'+esc(r.id)+'">答复</button>':'';
    return '<div class="co-heading"><div>'+tag(kinds[r.kind]||'汇报',r.state==='open'?'gold':'iris')+pill(r)+
      '<small>'+esc(person(r.author))+' → '+esc(person(r.to))+'</small></div>'+answer+'</div>'+
      (r.task_title?'<h4>'+esc(r.task_title)+'</h4>':'')+'<p class="co-body">'+esc(r.summary||'')+'</p>'+
      copy('证据',r.evidence)+(r.answer?'<div class="co-answer">'+copy('答复',r.answer)+'</div>':'')+
      '<footer>'+timed(r)+'<small>#'+num(r.seq)+'</small></footer>'
  }
  function drawReports(){
    const s=snapshot,children=s.children||[];
    const latest=new Set(children.map(c=>c.latest?.id).filter(Boolean));
    const records=s.reports.filter(r=>taskId?!latest.has(r.id):answerable(r));
    return '<div class="co-section">'+taskBanner(s.task)+
      (taskId&&children.length?'<h3 class="co-caption">直属子项 <span>'+children.length+'</span></h3>'+
        children.map(c=>'<article class="co-report"><div class="co-task"><div><b>'+esc(c.title)+'</b><small> · '+esc(person(c.owner))+'</small></div>'+pill(c)+'</div>'+
          showReport(c.latest)+'</article>').join(''):'')+
      '<h3 class="co-caption">'+(taskId?'直属汇报':'我的待决事项')+' <span>'+records.length+'</span></h3>'+
      (records.map(r=>'<article class="co-report">'+showReport(r)+'</article>').join('')||
        empty(taskId?'本页没有其他汇报':'暂无待答复事项',taskId?'仅展示当前任务和直属子项的授权摘要。':'本页仅列出本机操作员可答复的阻塞和决策请求。'))+
      '<p class="co-footnote">普通进度和显式汇总保持静默。答复不改变任务验收状态，成员汇报由其本人提交。</p></div>'
  }
  const eventNames={remember:'新增记忆',revise:'修订记忆',revoke:'撤销记忆',memory:'记忆变更',report:'新增汇报',task:'任务变更',
    answer:'答复',rollup:'汇总',progress:'进度',decision:'决策请求',blocker:'阻塞',create:'创建任务',start:'开始执行',submit:'提交验收',
    approve:'验收通过',rework:'退回返工',cancel:'取消任务',handoff:'移交',accept:'接手',takeover:'接管重派',ready:'任务就绪'};
  function drawEvents(){
    if(!snapshot.events.length)return empty('当前没有可见事件','项目变化时自动更新。');
    return '<div class="co-section"><ol class="co-events">'+snapshot.events.map(e=>
      '<li><small>#'+num(e.seq)+'</small><div><strong>'+esc(eventNames[e.kind.split('.').at(-1)]||e.kind)+'</strong>'+
      (e.action?tag('需要行动','gold'):'')+'<small>'+esc(person(e.actor))+' · '+esc(when(e.at_ms))+'</small></div>'+
      (e.action?(e.kind.startsWith('task.')&&e.task_id?'<button class="link" data-event-task="'+esc(e.task_id)+'">查看任务</button>':button('pending','查看待决')):'')+'</li>').join('')+'</ol></div>'
  }
  function draw(){
    const scroll=body.scrollTop,listPos=$('coList')?.scrollTop,detailPos=$('coMemory')?.scrollTop;
    const focus=body.contains(document.activeElement)?document.activeElement.dataset.focus:null;
    body.innerHTML=({memories:drawMemory,context:drawContext,reports:drawReports,events:drawEvents})[view]();
    body.scrollTop=scroll;
    if($('coList'))$('coList').scrollTop=listPos||0;
    if($('coMemory'))$('coMemory').scrollTop=detailPos||0;
    if(focus)[...body.querySelectorAll('[data-focus]')].find(b=>b.dataset.focus===focus)?.focus({preventScroll:true});
    const next=view==='context'&&incomplete(snapshot)?after:snapshot.next_after;
    const forward=valid(next)&&next>after&&(snapshot.has_more||view==='context'||view==='events');
    const back=previous.length?(view==='context'?button('full','完整视图'):button('prev','上一页')):'';
    const increment=view==='context'||view==='events'&&!snapshot.has_more;
    pager.innerHTML='<small>增量位置 #'+num(next)+'</small>'+back+(forward?button('next',increment?'从此读取增量':'下一页'):'');
    syncControls()
  }


  async function read(background=false){
    if(!desk.open)return;
    if(!ready(project))return invalidateAccess();
    if(edits.has(project)||background&&loading){changed=true;return}
    stop();
    const id=project,token=generation,reader=loading=new AbortController();
    const get=params=>request(id,params,reader.signal);
    const current=()=>desk.open&&token===generation&&id===project&&reader===loading&&ready(id);
    body.setAttribute('aria-busy','true');
    if(!background){
      snapshot=null;body.innerHTML=empty('正在读取…');pager.replaceChildren();syncControls()
    }
    try{
      let params={op:view,after,limit:30};
      if(view==='memories'){
        if(scope.value)params.scope=scope.value;
        if(term)params.query=term
      }
      if(view==='context'||view==='reports'){
        const index=await get(null);
        if(!current())return;
        tasks=directTasks(index);
        if(!taskId&&view==='context')taskId=tasks.find(t=>!t.stale)?.id||'';
        taskOptions();
        if(view==='context'&&!taskId){
          body.innerHTML=empty('暂无可读取的任务','请选择本人有直接职责且绑定有效的任务。');
          snapshot=null;pager.replaceChildren();return
        }
        if(taskId&&!tasks.some(t=>t.id===taskId))throw Error('该任务不在本人的直属范围内，请重新选择。');
        if(view==='context')params={op:view,task_id:taskId,after,budget:size};
        else if(taskId)params.task_id=taskId;
        else params.pending=true
      }
      const data=await get(params);
      if(!current()||changed)return;
      if(!Array.isArray(data[view==='context'?'sections':view])||!valid(data.next_after)||data.next_after<after||
         params.task_id&&data.task?.id!==taskId)throw Error('返回内容不完整，请重新读取。');
      if(view==='context'&&(!valid(data.used)||data.used>size||data.budget!==size))throw Error('上下文预算与请求不一致，请重新读取。');
      history=null;snapshot=data;
      draw()
    }catch(e){
      if(!current())return;
      forget();snapshot=null;history=null;body.innerHTML=empty('暂时无法显示','核对当前范围和权限后，可使用顶部刷新按钮重试。');
      pager.replaceChildren();syncControls();
      tasks=[];task.replaceChildren();uncertain.clear();
      say(e.name==='TypeError'?'读取失败，请检查工作台连接。':e.message,true)
    }finally{
      if(loading===reader){
        loading=null;body.removeAttribute('aria-busy');
        if(changed)invalidate()
      }
    }
  }
  function directTasks(index){
    return index.tasks.filter(t=>!t.parent_id||t.reviewer==='operator'||t.owner==='operator')
      .map(({id,title,owner,state,stale,pending_handoff})=>({id,title,owner,state,stale,handoff:!!pending_handoff}))
  }
  async function revisions(m,next){
    if(!m||!allows(m,'history')||!ready(project))return;
    const target=$('coVersions');
    if(!next&&history){history=null;target.replaceChildren();return}
    const id=project,start=next?history?.next_after||0:0;
    historyRead?.abort();
    const c=historyRead=new AbortController();
    target.textContent='正在读取修订记录…';
    try{
      const data=await request(id,{op:'history',id:m.id,after:start,limit:15},c.signal);
      if(c!==historyRead||!ready(id)||item()!==m)return;
      if(!Array.isArray(data.memories)||data.memories.some(r=>r.id!==m.id))throw Error();
      if(visible(m)&&data.memories.some(r=>!visible(r)||r.version>m.version)){
        discard();say('记忆已变更，正在重新核对。');return read()
      }
      history=data;drawHistory()
    }catch{
      if(c===historyRead){discard();say('无法确认当前版本的访问权，请重新读取。',true)}
    }finally{if(historyRead===c)historyRead=null}
  }
  function changeProject(id,next='memories',target=''){
    ++generation;discard();clearPage();say();
    project=id;view=next;taskId=target;
    scope.value='';query.value=term='';size=2400;budget.value=size;
    setProjectOptions();showTools();
    if(edits.has(id))say('仍在确认此项目的操作…');
    else read()
  }
  function switchTab(next,target=''){
    if(!desk.open||!ready(project))return;
    ++generation;discard();clearPage();say();
    view=next;taskId=target;showTools();read()
  }
  function invalidate(){
    if(!desk.open)return;
    setProjectOptions();
    if(!ready(project))return invalidateAccess();
    if(edits.has(project)||loading){changed=true;return}
    // Never carry old history into a different revision or permission state.
    historyRead?.abort();historyRead=null;history=null;$('coVersions')?.replaceChildren();
    if(!timer)timer=setTimeout(()=>read(true),160)
  }
  function close(){
    ++generation;discard();clearPage();say();project='';taskId='';scope.value='';query.value=term='';
    picker.replaceChildren();if(desk.open)desk.close()
  }
  function open(id,next='memories',target=''){
    if(!streamReady||!enabled(rowFor(id)))return;
    desk.showModal();changeProject(id,next,target)
  }


  const error=s=>{$('coError').textContent=s;$('coError').hidden=!s};
  async function targets(){
    const active=draft,kind=form.elements.scope.value,target=form.elements.target;
    active.read?.abort();
    const c=active.read=new AbortController();
    target.closest('label').hidden=target.disabled=kind==='project';
    target.required=kind!=='project';
    target.replaceChildren();error('');
    $('coPolicy').textContent={
      project:'对本项目获准的成员共享。不要填写私有任务、角色记录或凭据。',
      role:'仅当前接收角色和记录者可见，换绑后不会交给新持有人。',
      task:'仅在该任务的直属权限内提供。不要将内容复制到更广范围。'
    }[kind];
    if(kind==='project')return;
    target.add(new Option('正在读取可用范围…',''));
    try{
      const index=await request(project,null,c.signal);
      if(active!==draft||active.read!==c||!ready(project))return;
      const options=kind==='task'?directTasks(index).filter(t=>!t.stale&&!t.handoff&&!['cancelled','done'].includes(t.state))
        .map(t=>new Option(t.title+' · '+person(t.owner),t.id)):
        index.members.filter(m=>m.eligible===true&&m.mode==='native'&&['codex','agy'].includes(m.host))
          .map(m=>new Option(m.title+' · '+person(m.role),'@'+m.role));
      target.replaceChildren(new Option(options.length?'请明确选择':'暂无可用对象',''),...options)
    }catch{
      if(active===draft&&active.read===c){target.replaceChildren();error('无法读取当前范围，请检查项目权限。')}
    }
  }
  function edit(op,row){
    if(!snapshot||!ready(project)||edits.has(project)||editor.open)return;
    const create=op==='remember',answer=op==='answer',revoke=op==='revoke';
    if(!create&&(answer?!answerable(row):!allows(row,op)||!revoke&&!visible(row)))return;
    draft={op,session:generation,id:row?.id,version:row?.version,state:row?.state,read:null};
    $('coEditorTitle').textContent=labels[op]+(revoke||op==='revise'?'记忆':'');
    $('coSubject').textContent=rowFor(project).name+' · 本机操作员'+(create?'':' · 版本 '+num(row.version));
    fields.innerHTML=(create?'<div class="co-pair"><label>范围<select name="scope"><option value="project">项目</option><option value="role">角色</option><option value="task">任务</option></select></label>'+
      '<label>可见对象<select name="target"></select></label></div><p id="coPolicy"></p>':'')+
      (answer?'<blockquote>'+esc(row.summary)+'</blockquote><label>答复<textarea name="answer" rows="5" maxlength="1600" required></textarea></label>'+
        '<p>答复将交给发起人，保留原任务状态。仅需继续处理时才会定向提示。</p>':
      revoke?'<blockquote>'+esc(visible(row)?row.title:'已失效记录 #'+num(row.seq))+'</blockquote><label>撤销理由<textarea name="reason" rows="3" maxlength="1000" required></textarea></label>'+
        '<p>撤销后各版本均不再展示原正文。此操作无法撤回。</p>':
      '<label>标题<input name="title" maxlength="120" required autocomplete="off" value="'+esc(row?.title||'')+'"></label>'+
      '<label>正文<textarea name="text" rows="6" maxlength="4000" required>'+esc(row?.text||'')+'</textarea></label>'+
      '<label>来源<input name="source" maxlength="320" required placeholder="例如，已确认的设计规范或审阅结论" autocomplete="off" value="'+esc(row?.source||'')+'"></label>'+
      '<p>仅记录明确提供的内容。记忆不改变权限，也不会主动唤醒成员。</p>');
    error('');commit.classList.toggle('co-danger',revoke);
    commit.textContent={remember:'保存记忆',revise:'保存新版本',revoke:'确认撤销',answer:'提交答复'}[op];
    syncControls();editor.showModal();
    if(create){form.elements.scope.value=scope.value||'project';form.elements.scope.onchange=targets;targets()}
  }
  function payload(){
    const {op,id,version}=draft,f=form.elements;
    const data=op==='remember'?{op,scope:f.scope.value}:{op,id,version};
    if(data.scope==='task')data.task_id=f.target.value;
    if(data.scope==='role')data.role=f.target.value;
    const names=op==='answer'?['answer']:op==='revoke'?['reason']:['title','text','source'];
    for(const k of names)data[k]=f[k].value.trim();
    return data
  }
  function confirmation(data,op){
    const delivery={delivery_unknown:'送达待确认，请勿重发',pending:'等待投递',stale:'通知已失效',retry_pending:'自动恢复中',
      push_failed:'通知失败，请在原记录中核对',codex_queued:'已入队',hook_pending:'等待原会话接收',read:'已签收'};
    const notes=(data.notifications||[]).map(n=>person(n.role)+' '+(delivery[n.status]||'已登记通知'));
    return [data.duplicate?'该操作已处理，未重复提交':({remember:'已保存记忆',revoke:'已撤销记忆',revise:'已保存新版本',answer:'答复已记录，任务状态不变'})[op],
      ...notes,data.notification_warning].filter(Boolean).join(' · ')
  }
  form.onsubmit=async e=>{
    e.preventDefault();
    if(!draft||!editor.open||!ready(project)||edits.has(project)||generation!==draft.session||commit.disabled)return;
    const data=payload(),id=project,active=draft;
    if(Object.values(data).some(v=>v===''))return error('请填写全部必填内容。');
    const prior=uncertain.get(id);
    const payloadText=JSON.stringify(data);
    const key=prior?.text===payloadText?prior.key:crypto.randomUUID();
    uncertain.set(id,{text:payloadText,key});
    stop();edits.add(id);error('');syncControls();
    const controls=[...form.querySelectorAll('input:enabled,select:enabled,textarea:enabled')];
    controls.forEach(el=>el.disabled=true);
    const label=commit.textContent;commit.textContent='正在提交…';
    let reconcile=false;
    try{
      const result=await request(id,{...data,key},undefined,true);
      uncertain.delete(id);
      if(!desk.open||generation!==active.session||!ready(id))return;
      forget();say(confirmation(result,data.op));reconcile=true;
      if(view==='memories'){
        if(data.op==='remember'){scope.value=data.scope;query.value=term=''}
        clearPage();selected=result.memory?.id||'';
        if(valid(result.memory?.seq)&&result.memory.seq>30){
          after=result.memory.seq-1;previous=[0]
        }
      }
    }catch(e){
      if(!desk.open||generation!==active.session||!ready(id))return;
      if(e.status===403){discard();say('当前项目访问已失效，请重新核对。',true);return}
      const msg=e.status&&e.status<500?e.message:'未能确认回执。请先核对记录，相同内容重试会复用操作键。';
      if(e.status===409){reconcile=true;forget();say(msg,true)}
      else if(active===draft)error(msg);
      else say(msg,true)
    }finally{
      edits.delete(id);
      if(desk.open&&project===id){
        if(active===draft){commit.textContent=label;controls.forEach(el=>el.disabled=false)}
        syncControls();
        if(reconcile||changed||generation!==active.session)read(!reconcile)
      }
    }
  };
  function page(step){
    if(!snapshot)return;
    if(step==='next'){
      if(!valid(snapshot.next_after)||snapshot.next_after<=after)return;
      if(view==='context')previous=[0];else previous.push(after);
      after=snapshot.next_after
    }else if(step==='prev')after=previous.pop()||0;
    else{after=0;previous=[]}
    selected='';desk.dataset.item='';body.scrollTop=0;say();read()
  }
  $('coTools').onsubmit=e=>{
    e.preventDefault();
    if(view==='context')size=budget.valueAsNumber;
    if(view==='memories')term=query.value.trim();
    if(view!=='context')clearPage();
    say();read()
  };
  scope.onchange=()=>$('coTools').requestSubmit();
  task.onchange=()=>{taskId=task.value;clearPage();say();read()};
  body.onclick=e=>{
    const b=e.target.closest('button');if(!b||!snapshot)return;
    if(b.dataset.memory){
      historyRead?.abort();historyRead=null;history=null;
      selected=b.dataset.memory;desk.dataset.item='open';draw();
      $('coMemory').scrollTop=0;$('coMemory').setAttribute('tabindex','-1');$('coMemory').focus({preventScroll:true});return
    }
    if(b.dataset.answer)return edit('answer',findReport(b.dataset.answer));
    if(b.dataset.eventTask){const id=project;close();TaskDesk.open(id,b.dataset.eventTask);return}
    switch(b.dataset.co){
      case 'back':desk.dataset.item='';$('coList')?.querySelector('[aria-pressed=true]')?.focus();break;
      case 'pending':switchTab('reports');break;
      case 'history':case 'moreHistory':revisions(item(),b.dataset.co==='moreHistory');break;
      case 'revise':case 'revoke':edit(b.dataset.co,item());break
    }
  };
  pager.onclick=e=>{const b=e.target.closest('[data-co]');if(b)page(b.dataset.co)};
  for(const tab of tabs.children){
    tab.onclick=()=>{if(view!==tab.dataset.coView)switchTab(tab.dataset.coView)};
    tab.onkeydown=e=>{
      if(!['ArrowRight','ArrowLeft','Home','End'].includes(e.key))return;
      e.preventDefault();
      const all=[...tabs.children],dir=e.key==='ArrowLeft'?-1:1;
      const next=e.key==='Home'?all[0]:e.key==='End'?all.at(-1):all[(all.indexOf(tab)+dir+all.length)%all.length];
      next.click();next.focus()
    }
  }
  $('coNew').onclick=()=>edit('remember');
  $('coCancel').onclick=forget;
  editor.onclose=()=>{if(!editor.open)forget()};
  picker.onchange=()=>changeProject(picker.value,view);
  $('coordRefresh').onclick=()=>{say();read()};
  $('coordClose').onclick=close;
  desk.oncancel=e=>{e.preventDefault();close()};
  desk.onclose=()=>{if(!desk.open&&project)close()};
  $('teamCoord').onclick=()=>open(activeProject);
  return {open,close,invalidate}
})();
