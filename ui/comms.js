"use strict";

// A relay is an active instruction. Preserve the direct-message choices
// when the user temporarily switches to relay mode, but never send them.
const Comms=(()=>{
  const kinds={task:'任务',question:'提问',alert:'告警',info:'知会',progress:'进度',ack:'确认',result:'结果'};
  const passive=new Set(['info','progress','ack','result']);
  const kind=$('messageKind'),notify=$('notifyResult'),send=$('send');
  for(const quiet of [false,true]){
    const group=document.createElement('optgroup');
    group.label=quiet?'默认静默':'主动通知';
    for(const [id,name] of Object.entries(kinds)){
      if(passive.has(id)===quiet)group.append(new Option(name,id))
    }
    kind.append(group)
  }
  kind.onchange=()=>{notify.checked=false;controls()};
  notify.onchange=()=>controls();
  function draft(){
    return {kind:kind.value,notify:kind.value==='result'&&notify.checked}
  }
  function restore(saved){
    kind.value=saved?.kind||'task';
    notify.checked=kind.value==='result'&&saved?.notify===true
  }
  function intent(){
    const choice=draft();
    return choice.notify?choice:{kind:choice.kind}
  }
  function same(a,b){
    if(!a||!b||a.body.trim()!==b.body.trim()||(a.to||'')!==(b.to||''))return false;
    return !!a.to||((a.kind||'task')===(b.kind||'task')&&!!a.notify===!!b.notify)
  }
  function controlsFor(enabled,relay){
    const quiet=!relay&&passive.has(kind.value)&&!draft().notify;
    $('relayNotice').hidden=!relay;
    $('kindLabel').hidden=!!relay;
    $('notifyLabel').hidden=!!relay||kind.value!=='result';
    kind.disabled=!enabled||!!relay;
    notify.disabled=!enabled||$('notifyLabel').hidden;
    send.querySelector('span').hidden=!quiet;
    send.classList.toggle('quiet-send',quiet);
    send.title=quiet?'静默发送，不唤醒对方':'发送';
    send.setAttribute('aria-label',quiet?'静默发送':'发送消息');
    if($('intro'))$('intro').hidden=quiet||!!relay;
    return quiet
  }
  const silent=m=>m.silent===true||Delivery.get(m.route).phase==='silent';
  const read=m=>Number.isSafeInteger(m.read_at)&&m.read_at>0&&m.read_at<=8640000000000000;
  const replied=(m,answer)=>answer||Delivery.get(m.route).phase==='replied';
  function outcome(m,answered){
    if(m.parent)return null;
    if(replied(m,answered))return Delivery.get('replied');
    if(read(m))return Delivery.get('read');
    if(silent(m))return Delivery.get('silent');
    const status=Delivery.get(m.route);
    // Only read_at proves receipt in a mailbox row. A legacy route alone
    // cannot add a receipt to the conversation or its history.
    if(status.phase==='read')return {...Delivery.get('unknown'),label:'签收待确认'};
    return status
  }
  // The sender knows what was prepared. Receipt belongs to one message,
  // independently of the transport route and of every other batch member.
  const modes={
    direct:['正文直达','已为本条准备消息正文'],
    prefetch:['上下文预取','已按收件权限准备相关上下文'],
    reference:['引用降级','仅准备了引用，收件人可按原消息编号补读']
  };
  function delivery(m,answered=false){
    const d=m.delivery;
    if(!d||silent(m)||typeof d.mode!=='string'||!Object.hasOwn(modes,d.mode)||
       !Number.isSafeInteger(d.batch_size)||d.batch_size<1||d.batch_size>16||typeof d.truncated!=='boolean')return '';
    const [name,hint]=modes[d.mode],signed=read(m);
    const status=signed?Delivery.get('read').label:'未签收';
    const time=signed?stamp(m.read_at,new Date(m.read_at).toDateString()!==new Date(m.time).toDateString()):'';
    const title=hint+'。准备状态不代表已送达，合并消息逐条签收。'+(time?'签收时间 '+stamp(m.read_at,true):'');
    return '<span class="delivery-meta" data-delivery="'+d.mode+'" title="'+esc(title)+'">'+
      '<span class="delivery-shape">准备 · '+name+'</span>'+
      (d.batch_size>1?'<span>合并 '+d.batch_size+' 条</span>':'')+
      (d.truncated?'<span class="delivery-cut">已截断</span>':'')+
      '<span class="delivery-receipt'+(signed?' signed':'')+'">'+status+(time?' '+esc(time):'')+'</span>'+
      (replied(m,answered)?'<span class="signed">'+esc(Delivery.get('replied').label)+'</span>':'')+'</span>'
  }
  function presentation(m,answered=false){
    const meta=delivery(m,answered),status=outcome(m,answered);
    if(!status||meta&&(read(m)||replied(m,answered)||Delivery.get(m.route).phase==='read'))return meta;
    const explain=['failed','unknown','stale'].includes(status.phase)||status.deferred||status.health==='retry';
    const text=explain?Delivery.describe(status):status.label;
    return meta+'<span class="native-status" data-phase="'+status.phase+'" title="'+esc(status.detail)+'">'+esc(text)+'</span>'
  }
  function badge(x){
    const name=Object.hasOwn(kinds,x.kind)?kinds[x.kind]:'';
    const quiet=silent(x);
    if(!name&&!quiet)return '';
    return '<span class="message-kind'+(quiet?' silent':'')+'">'+name+
      (quiet?(name?' · ':'')+'静默':x.kind==='result'&&!x.parent?' · 主动':'')+'</span>'
  }
  return {kinds,draft,restore,intent,same,controlsFor,silent,outcome,presentation,badge}
})();

// Only the project-scoped aggregate projection enters this dialog.
// No message objects, native addresses, or role instructions are used.
const CommsStats=(()=>{
  const dialog=$('commsStats'),picker=$('statsProject'),report=$('statsReport'),note=$('statsFeedback');
  const number=new Intl.NumberFormat('zh-CN');
  const when=new Intl.DateTimeFormat('zh-CN',{year:'numeric',month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit'});
  const valid=n=>Number.isSafeInteger(n)&&n>=0;
  const count=n=>valid(n)?number.format(n):'未知';
  const coverage=(s,key)=>valid(s.requests)&&valid(s[key])?count(s[key])+'/'+count(s.requests):'未知';
  const partial=(s,key)=>valid(s.requests)&&valid(s[key])&&s[key]<s.requests;
  const colors=['#9da9ff','#74c8fb','#ff9d91','#6fdfc0','#bf9cf8','#a2b4ca','#efbd73'];
  const views=['stats','usage','workload'];
  let chosen='',sequence=0,refreshTimer=0,view='stats';
  const desktop=()=>view==='workload'?Workload:DesktopUsage;
  let reading=null,dirty=false;

  function metric(key,name,value,foot=''){
    return '<div data-stat="'+key+'"><span>'+name+'</span><b>'+count(value)+'</b>'+(foot?'<small>'+foot+'</small>':'')+'</div>'
  }
  function breakdown(kinds){
    const cells=Object.entries(Comms.kinds).map(([id,name])=>({name,n:kinds?.[id]}));
    const total=cells.every(c=>valid(c.n))&&cells.reduce((sum,c)=>sum+c.n,0);
    let x=0;
    const bars=total?cells.map(({n},i)=>{
      const width=1000*n/total;
      const part='<rect x="'+x+'" width="'+width+'" height="6" fill="'+colors[i]+'"/>';
      x+=width;return part
    }).join(''):'';
    return '<div class="kind-mix" aria-label="消息分类"><svg aria-hidden="true" viewBox="0 0 1000 6" preserveAspectRatio="none">'+bars+'</svg>'+
      '<div>'+cells.map(({name,n},i)=>'<span><svg aria-hidden="true" viewBox="0 0 8 8"><circle cx="4" cy="4" r="4" fill="'+colors[i]+'"/></svg>'+name+' <b>'+count(n)+'</b></span>').join('')+'</div></div>'
  }
  function detail(s){
    const line=(name,key,summary=s)=>'<span>'+name+' <b>'+count(summary[key])+'</b></span>';
    const token=(key,label,coverageKey='reported_tokens')=>metric(key,label+' Token',s[key],
      s.requests>0?'上报 '+coverage(s,coverageKey):'');
    const purpose=s.by_purpose;
    return '<div class="usage-detail"><div class="request-status">'+
      line('已完成','completed')+line('失败','failed')+line('待结算','pending')+line('调用次数未知','unknown')+
      line('未确认提交','preflight_failed')+line('原生通知','native_notifications')+line('唤醒排队','wakes')+
      '</div>'+(purpose?'<div class="purpose-counts">'+line('托管任务','message',purpose)+
      line('握手','handshake',purpose)+line('建会','desktop',purpose)+'</div>':'')+
      '<div class="token-metrics">'+token('input_tokens','输入')+token('output_tokens','输出')+
      token('cached_tokens','缓存','reported_cached')+token('reasoning_tokens','推理','reported_reasoning')+'</div>'+
      (s.requests>0?'<p>模型调用次数已上报 '+coverage(s,'reported_calls')+' 个请求</p>':'')+'</div>'
  }
  function roleRow(row){
    const name=esc(row.title||row.role),role=esc(row.role);
    const calls=count(row.model_calls)+(valid(row.model_calls)&&partial(row,'reported_calls')?' <small>部分</small>':'');
    return '<details data-role="'+role+'"><summary class="role-usage"><span>'+icon('right')+
      '<span><strong>'+name+'</strong><small>@'+role+'</small></span></span>'+
      '<span>'+count(row.messages)+'</span><span>'+count(row.silent)+'</span><span>'+count(row.requests)+'</span><span>'+calls+'</span></summary>'+
      detail(row)+'</details>'
  }
  function draw(v){
    const t=v.totals;
    if(!t||!Array.isArray(v.roles))throw Error();
    if(!valid(v.since_ms)||v.since_ms===0){
      report.replaceChildren();note.textContent='本项目尚未采集通信统计。';return
    }
    const openRoles=new Set([...report.querySelectorAll('details[open]')].map(el=>el.dataset.role));
    const focused=report.contains(document.activeElement)?document.activeElement.closest('details')?.dataset.role:null;
    const scroll=dialog.scrollTop;
    note.textContent='自 '+when.format(v.since_ms)+' 起 · 本机时间';
    const some=valid(t.model_calls)&&partial(t,'reported_calls');
    report.innerHTML='<section aria-label="项目汇总"><div class="stats-strip">'+
      metric('messages','消息总数',t.messages)+metric('silent','静默消息',t.silent)+
      metric('requests','HIAI 发起请求',t.requests)+metric('model_calls','模型调用',t.model_calls,some?'部分上报':'')+
      '</div>'+breakdown(v.by_kind)+detail(t)+'</section>'+
      '<section class="role-stats"><h3>角色明细</h3><div class="role-usage role-head"><span>收件角色</span><span>消息</span><span>静默</span><span>请求</span><span>模型调用</span></div>'+
      (v.roles.length?v.roles.map(roleRow).join(''):'<p>暂无角色记录</p>')+'</section>'+
      '<p class="stats-note">从 0.8 版起统计。消息含回复，按收件角色计，重试通知不增加消息数。原生通知与唤醒单列，签收状态请查看对话。宿主请求按调用角色计。一次请求可能包含多次模型调用，调用与 Token 只统计上报值。上报比例按请求数计算，输入和输出需同时上报。</p>';
    for(const row of report.querySelectorAll('details')){
      row.open=openRoles.has(row.dataset.role);
      if(row.dataset.role===focused)row.querySelector('summary').focus({preventScroll:true})
    }
    dialog.scrollTop=scroll
  }
  function updatePicker(){
    const projects=rows().filter(enabled);
    if(projects.length!==picker.length||projects.some((p,i)=>p.id!==picker[i].value||p.name!==picker[i].text)){
      picker.replaceChildren(...projects.map(p=>new Option(p.name,p.id)))
    }
    picker.value=chosen
  }
  async function sync(id=chosen,background=false){
    clearTimeout(refreshTimer);refreshTimer=0;dirty=false;
    if(!dialog.open)return;
    const ticket=++sequence;
    const changed=id!==chosen;
    chosen=id;updatePicker();
    const requested=view;
    const current=()=>dialog.open&&ticket===sequence&&id===chosen&&view===requested;
    if(changed){report.replaceChildren();dialog.scrollTop=0}
    if(!streamReady||!id||!enabled(rowFor(id))){
      const text='这个项目暂不可用，请选择其他项目。';
      if(view!=='stats')return desktop().clear(text);
      report.replaceChildren();note.textContent=text;
      report.removeAttribute('aria-busy');return
    }
    if(view!=='stats'){
      const job=reading=desktop().load(id,()=>current()&&streamReady&&enabled(rowFor(id)),background);
      try{await job}finally{
        if(reading===job){
          reading=null;
          if(dirty&&view!=='stats')invalidate()
        }
      }
      return
    }
    if(!report.childElementCount)note.textContent='正在读取项目统计…';
    report.setAttribute('aria-busy','true');
    try{
      const value=await request('stats',undefined,id);
      if(!current())return;
      if(value.version!==1||value.project_id!==id||!enabled(rowFor(id)))throw Error();
      draw(value)
    }catch{
      if(current()){report.replaceChildren();note.textContent='无法读取本项目统计，请稍后刷新。'}
    }finally{
      if(current())report.removeAttribute('aria-busy')
    }
  }
  function open(id,usage=false){
    if(!streamReady||!enabled(rowFor(id)))return;
    selectTab(usage==='workload'?'workload':usage?'usage':'stats');
    dialog.showModal();sync(id)
  }
  function selectTab(next){
    if(next===view)return;
    if(view!=='stats')desktop().clear();
    view=next;
    $('usageTools').hidden=view==='stats';
    for(const name of views){
      const selected=name===view;
      const tab=$(name+'Tab');
      tab.setAttribute('aria-selected',selected);tab.tabIndex=selected?0:-1;
      $(name+'Panel').hidden=!selected
    }
    dialog.scrollTop=0;
    report.replaceChildren();note.textContent='';report.removeAttribute('aria-busy');
    if(dialog.open)sync()
  }
  for(const name of views){
    const tab=$(name+'Tab');
    tab.onclick=()=>selectTab(name);
    tab.onkeydown=e=>{
      if(!['ArrowRight','ArrowLeft','Home','End'].includes(e.key))return;
      e.preventDefault();
      const i=views.indexOf(name)+(e.key==='ArrowRight'?1:-1);
      const next=e.key==='Home'?views[0]:e.key==='End'?views.at(-1):views[(i+views.length)%views.length];
      selectTab(next);$(next+'Tab').focus()
    }
  }
  // Only an actual invalidation can schedule a read. Coalesce bursts of
  // job, receipt and traffic events, but clear revoked data immediately.
  function invalidate(){
    if(!dialog.open)return;
    if(!streamReady||!enabled(rowFor(chosen))){sync();return}
    if(view==='workload'&&Workload.comparing()){
      updatePicker();Workload.reconcile();return
    }
    // Usage pulses share the workbench stream. Coalesce bursts and let an
    // outstanding read finish before scheduling one trailing refresh.
    if(view!=='stats'&&reading){dirty=true;return}
    if(!refreshTimer)refreshTimer=setTimeout(()=>sync(chosen,true),view==='stats'?200:800);
  }
  function close(){if(dialog.open)dialog.close()}
  dialog.onclose=()=>{
    if(dialog.open)return;
    clearTimeout(refreshTimer);refreshTimer=0;
    ++sequence;chosen='';report.replaceChildren();note.textContent='';report.removeAttribute('aria-busy');
    selectTab('stats')
  };
  picker.onchange=()=>sync(picker.value);
  $('statsRefresh').onclick=()=>sync();
  $('usageRange').onchange=$('usageRetry').onclick=()=>sync();
  $('statsClose').onclick=close;
  $('teamStats').onclick=$('logStats').onclick=()=>open(activeProject);
  return {open,close,invalidate,usageChanged(){if(view!=='stats'&&dialog.open)invalidate()}}
})();
