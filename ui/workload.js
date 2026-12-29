"use strict";

// This view consumes only the aggregate desktop report. Never infer a
// coordinator from a title, array position, or a graph's visual leader.
const Workload=(()=>{
  const report=$('workReport'),period=$('workPeriod'),button=$('workCompare'),box=$('workComparison');
  const feedback=$('usageFeedback'),retry=$('usageRetry'),picker=$('statsProject');
  const scope=()=>$('workScope').querySelector(':checked').value;
  const count=new Intl.NumberFormat('zh-CN'),decimal=new Intl.NumberFormat('zh-CN',{maximumFractionDigits:2});
  const date=new Intl.DateTimeFormat('zh-CN',{year:'numeric',month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit',hourCycle:'h23'});
  const valid=n=>Number.isSafeInteger(n)&&n>=0;
  const show=n=>valid(n)?count.format(n):'未知';
  const time=n=>valid(n)&&n>0&&n<=8640000000000000?date.format(n):'未知';
  const ratio=(n,d)=>valid(n)&&valid(d)&&d>0?decimal.format(n/d):'未知';
  const measured=r=>['exact','bound_session'].includes(r.coverage)&&['ok','empty'].includes(r.status)&&r.partial===false;
  const unavailable=r=>r.status==='unavailable'||['unavailable','membership_unverified','binding_conflict'].includes(r.coverage);
  const modelKeys=['calls','total_tokens','output_tokens','input_tokens','cached_tokens','observed_turns','active_hours'];
  const value=(r,k)=>unavailable(r)&&modelKeys.includes(k)?null:r[k];
  const fields=[['calls','模型调用'],['total_tokens','总 Token'],['output_tokens','输出 Token'],['requests_sent','非静默发起']];
  const headings=['角色','模型调用','总 Token','输出 Token','发起','协作对象'];
  let snapshot=null,pending=null,comparison=null;

  function percent(n,d){
    if(!valid(n)||!valid(d)||!d||n>d)return null;
    const p=100*n/d;
    if(n>0&&p<.1)return '不足 0.1%';
    if(n<d&&p>99.9)return '超 99.9%';
    return decimal.format(Math.round(10*p)/10)+'%'
  }
  function measure(w){
    if(!w||!Array.isArray(w.roles))return null;
    const members=w.roles;
    if(members.some(r=>!r||typeof r.role!=='string'||!r.role))return null;
    const leads=members.filter(r=>r.role==='lead'),lead=leads.length===1?leads[0]:null;
    const complete=w.partial===false&&members.every(measured)&&new Set(members.map(r=>r.role)).size===members.length;
    const totals={};
    for(const [key] of fields){
      const list=members.map(r=>value(r,key));
      totals[key]=list.length&&list.every(valid)?list.reduce((a,b)=>a+b,0):null
    }
    const split=lead&&valid(w.messages)&&valid(w.lead_messages)&&valid(w.lateral_messages)&&
      w.lead_messages+w.lateral_messages===w.messages;
    return {w,members,lead,complete,totals,split,
      share:(r,key)=>complete&&r?percent(value(r,key),totals[key]):null}
  }
  const bar=(n,d)=>'<svg class="work-meter" viewBox="0 0 100 5" preserveAspectRatio="none" aria-hidden="true">'+
    '<rect width="'+(100*n/d)+'" height="5"/></svg>';
  const missing=text=>'<div class="usage-empty">'+icon('info')+text+'</div>';
  function summary(m){
    const {lead,w,totals,complete,split}=m;
    const metrics=fields.map(([key,name])=>{
      const part=m.share(lead,key),total=totals[key],n=lead&&value(lead,key);
      const label=part??(complete&&total===0?'无记录':'未知');
      return '<div><span>'+name+'</span><b>'+label+'</b>'+
        (part?bar(n,total):'<div class="work-dash"></div>')+'<small>'+show(n)+' / '+show(total)+'</small></div>'
    }).join('');
    const share=complete&&split?percent(w.lead_messages,w.messages):null;
    const msg='<div class="work-messages"><h3>协作消息 <b>'+show(w.messages)+'</b></h3>'+
      (share?bar(w.lead_messages,w.messages):'')+
      (lead?'<div><span>@lead 参与</span><b>'+show(w.lead_messages)+'</b></div>'+
        '<div><span>横向协作</span><b>'+show(w.lateral_messages)+'</b></div>':
        '<p>没有唯一的 @lead，无法区分负责人参与和横向协作。</p>')+'</div>';
    const left=lead?'<h3>负责人占比 <span>@lead</span></h3><div class="work-metrics">'+metrics+'</div>':
      '<h3>团队活动量</h3><div class="work-metrics">'+fields.map(([k,name])=>
        '<div><span>'+name+'</span><b>'+show(totals[k])+'</b></div>').join('')+'</div>';
    return '<div class="work-summary"><div>'+left+'</div>'+msg+'</div>'+
      (!complete?'<p class="work-warn">覆盖不足，仅列出已知记录，不计算全员占比。</p>':'')+
      (m.members.some(r=>r.coverage==='bound_session')?'<p class="work-bound">多根项目 · 绑定原会话。'+DesktopUsage.source({coverage:'bound_session'})[1]+'</p>':'')
  }
  function person(r,m){
    const [badge,hint]=DesktopUsage.source(r);
    const host=r.host==='agy'?'AGY':r.host==='codex'?'Codex':'未知宿主';
    const state=unavailable(r)?badge||'不可用':!measured(r)?'覆盖不足':r.status==='empty'?'无记录':'';
    const flag=[r.coverage==='bound_session'?badge:'',state].filter(Boolean).join(' · ');
    const title=esc(r.title||r.role),role=esc(r.role);
    const accessible=[title,'@'+role,host,flag];
    const values=fields.map(([k,label])=>{
      const part=m.share(r,k);
      accessible.push(label+' '+show(value(r,k))+(part?'，占 '+part:''));
      return '<span data-label="'+label+'"><b>'+show(value(r,k))+'</b>'+(part?'<small>'+part+'</small>':'')+'</span>'
    }).join('');
    accessible.push('协作对象 '+show(r.partners));
    const detail=[
      ['非缓存输入',show(value(r,'input_tokens'))],['缓存输入',show(value(r,'cached_tokens'))],
      ['每次调用 Token',measured(r)?ratio(r.total_tokens,r.calls):'未知'],
      ['活跃小时段',show(value(r,'active_hours'))],
      ['可确认轮次',show(value(r,'observed_turns'))],['每轮调用',measured(r)?ratio(r.calls,r.observed_turns):'未知'],
      ['发出 / 收到',show(r.sent)+' / '+show(r.received)],
      ['非静默发起 / 收到',show(r.requests_sent)+' / '+show(r.requests_received)]
    ];
    return '<details data-member="'+role+'"><summary class="work-row" aria-label="'+accessible.filter(Boolean).join('，')+'"><span>'+icon('right')+'<span><strong>'+title+
      '</strong><small>@'+role+' · '+host+'</small>'+(flag?'<small class="work-flag">'+flag+'</small>':'')+
      '</span></span>'+values+'<span data-label="协作对象"><b>'+show(r.partners)+'</b></span></summary>'+
      '<div class="work-detail"><dl>'+detail.map(([k,v])=>'<div><dt>'+k+'</dt><dd>'+v+'</dd></div>').join('')+'</dl>'+
      '<p>绑定 '+time(r.bound_ms)+'　首次计量 '+time(unavailable(r)?null:r.first_ms)+'　最近计量 '+time(unavailable(r)?null:r.last_ms)+'</p>'+
      (hint?'<p class="work-flag">'+hint+'</p>':'')+'</div></details>'
  }
  function draw(){
    if(!snapshot)return;
    const common=scope()==='common',m=measure(snapshot.workload?.[scope()]);
    const start=common?'从最后一位成员绑定后开始':'每位成员从各自绑定后开始';
    period.textContent=start+'，仅计所选时段。活动量不代表绩效或工时。';
    feedback.textContent='截至 '+time(snapshot.as_of_ms)+' · 本机时间';
    if(!m){report.innerHTML=missing('当前报告未提供此口径的角色参与数据。可切换至桌面用量。');return}
    if(!m.members.length){report.innerHTML=missing('当前项目暂无绑定的桌面角色。');return}
    const before=new Set([...report.querySelectorAll('details[open]')].map(el=>el.dataset.member));
    const focus=document.activeElement?.closest?.('[data-member]')?.dataset.member;
    const scroll=$('commsStats').scrollTop;
    const range=(m.w.from_ms===0?'全部记录':time(m.w.from_ms))+' – '+time(m.w.to_ms);
    const people=m.members.slice().sort((a,b)=>(value(b,'calls')??-1)-(value(a,'calls')??-1));
    report.innerHTML=summary(m)+'<div class="work-heading"><h3>角色明细 <span>'+m.members.length+'</span></h3><small>'+range+'</small></div>'+
      '<div class="work-row work-columns">'+headings.map(h=>'<span>'+h+'</span>').join('')+'</div>'+
      people.map(r=>person(r,m)).join('')+
      '<p class="work-caption">发起仅计非静默、非回复消息。活跃小时段按有记录的不同 UTC 小时计数。</p>';
    for(const row of report.querySelectorAll('[data-member]')){
      row.open=before.has(row.dataset.member);
      if(focus===row.dataset.member)row.querySelector('summary').focus({preventScroll:true})
    }
    $('commsStats').scrollTop=scroll
  }

  const eligible=p=>p?.registered===true&&p.state==='ready';
  function updateButton(){
    const open=!!comparison;
    box.hidden=!open;report.hidden=open;
    button.setAttribute('aria-expanded',open);
    button.disabled=!open&&(!snapshot||!rows().some(eligible));
    button.querySelector('span').textContent=open?(comparison.done?'返回当前项目':'取消比较'):'比较项目';
    button.title=open?'结束本次比较':'一次性读取已登记的就绪项目'
  }
  function end(){
    const task=comparison;comparison=null;
    if(task)for(const item of task.list)item.controller?.abort();
    $('workProjects').replaceChildren();$('workProgress').textContent='';
    updateButton()
  }
  function startLabel(m){
    const common=scope()==='common',bounds=m.members.map(r=>r.bound_ms);
    // The individual window can predate the earliest current binding.
    // The common window is already clipped by the server.
    let start=m.w.from_ms;
    if(!common&&valid(start)&&bounds.every(valid))start=Math.max(start,Math.min(...bounds));
    const end=m.w.to_ms;
    const known=valid(start)&&start>0&&time(start)!=='未知'&&(!valid(end)||start<=end);
    let duration='';
    if(known&&valid(end)){
      const minutes=Math.floor((end-start)/60000);
      duration=minutes<1?'不足 1 分钟':minutes<60?minutes+' 分钟':
        Math.floor(minutes/60)+' 小时'+(minutes%60?' '+minutes%60+' 分钟':'')
    }
    return '<div class="work-start">'+(common?'共同起点':'统计起点')+' '+(known?time(start):'未知')+'</div>'+
      (duration?'<div class="work-elapsed">时段跨度 '+duration+'</div>':'')
  }
  function comparisonRow(item){
    const m=item.result?.[scope()];
    const name='<h4>'+esc(item.name)+'</h4>';
    if(!m?.members.length){
      const state=item.state!=='完成'?item.state:!m?'未提供此口径':'暂无桌面角色';
      return '<article class="work-project work-inactive">'+name+'<span>'+state+'</span></article>'
    }
    const status=[m.members.length+' 个角色'];
    if(!m.complete)status.push('覆盖不足');
    if(!m.lead)status.push('无 @lead');
    if(m.members.some(r=>r.coverage==='bound_session'))status.push('多根项目 · 绑定原会话');
    const cells=fields.slice(0,3).map(([key,label])=>{
      const total=m.totals[key],n=m.lead&&value(m.lead,key);
      const share=m.share(m.lead,key);
      const base=valid(total)?(m.complete?'共 ':'已知 ')+show(total)+(key==='calls'?' 次':''):'总量未知';
      const text=share??(m.complete&&m.lead&&total===0?'无记录':'—');
      return '<div class="work-slice" data-metric="'+key+'"><span>'+label+'占比</span>'+
        '<b>'+text+'</b>'+(share?bar(n,total):'<div class="work-dash"></div>')+'<small>'+base+'</small></div>'
    }).join('');
    return '<article class="work-project"><div class="work-identity">'+name+startLabel(m)+
      '<div class="work-meta">'+status.join(' · ')+'</div></div>'+cells+
      '<div class="work-traffic"><div>协作消息 <b>'+show(m.w.messages)+'</b></div>'+
      '<div>横向协作 <b>'+(m.lead?show(m.w.lateral_messages):'—')+'</b></div></div></article>'
  }
  function showComparison(){
    const {list,done}=comparison;
    const settled=list.filter(r=>!['等待中','读取中'].includes(r.state)).length;
    feedback.textContent='一次性快照 · 本机时间';
    period.textContent=scope()==='common'?'各项目分别从全员绑定后开始，实际起点可能不同。':'每位成员从各自绑定后开始。统计起点取所选时段起点与最早绑定时间中的较晚者。';
    $('workProgress').textContent=(done?'已结束':'正在比较')+' · '+settled+' / '+list.length+' 个项目。三项占比均指 @lead，下方为全员总量。';
    $('workProjects').innerHTML=list.map(comparisonRow).join('');
    updateButton()
  }
  // Revoked rows cannot stay in a completed snapshot. Newly enrolled
  // projects are never added to a comparison already requested by the user.
  function reconcile(){
    if(!comparison)return;
    comparison.list=comparison.list.filter(item=>{
      if(eligible(rowFor(item.id)))return true;
      item.controller?.abort();return false
    });
    showComparison()
  }
  async function compare(){
    const task=comparison={list:rows().filter(eligible).map(({id,name})=>({id,name,state:'等待中'})),done:false};
    const queue=task.list.slice(),hours=DesktopUsage.period();
    async function worker(){
      while(comparison===task&&queue.length&&streamReady&&$('commsStats').open){
        const item=queue.shift();
        if(!task.list.includes(item)||!eligible(rowFor(item.id)))continue;
        const c=item.controller=new AbortController();
        const timeout=setTimeout(()=>c.abort(),20000);
        item.state='读取中';showComparison();
        try{
          const {workload}=await DesktopUsage.read(item.id,hours,c.signal);
          if(task!==comparison)return;
          if(c.signal.aborted||!eligible(rowFor(item.id)))throw Error();
          item.result={window:measure(workload?.window),common:measure(workload?.common)};
          item.state='完成'
        }catch{item.state='读取失败'}
        finally{clearTimeout(timeout);item.controller=null}
        if(task===comparison)reconcile()
      }
    }
    await Promise.all([worker(),worker()]);
    if(task===comparison){task.done=true;reconcile()}
  }
  function clear(text=''){
    pending?.abort();pending=null;snapshot=null;end();
    report.replaceChildren();report.removeAttribute('aria-busy');
    feedback.textContent=text;period.textContent='';retry.hidden=true
  }
  async function load(id,current,background=false){
    if(background&&comparison){reconcile();return}
    if(!background||!snapshot){clear('正在读取角色参与数据…');report.setAttribute('aria-busy','true')}
    const c=pending=new AbortController();
    const active=()=>pending===c&&current()&&!comparison;
    try{
      const result=await DesktopUsage.read(id,DesktopUsage.period(),c.signal);
      if(!active())return;
      snapshot={as_of_ms:result.as_of_ms,workload:result.workload};
      draw();updateButton()
    }catch{
      if(active()){clear('暂时无法读取本项目的角色参与数据。');retry.hidden=false}
    }finally{
      if(pending===c){pending=null;report.removeAttribute('aria-busy')}
    }
  }
  $('workScope').onchange=()=>comparison?showComparison():draw();
  button.onclick=e=>{
    if(!e.isTrusted||e.detail>1)return;
    if(comparison){end();draw();return}
    if(!snapshot||!streamReady||!$('commsStats').open||$('workloadPanel').hidden||!enabled(rowFor(picker.value)))return;
    pending?.abort();pending=null;
    compare()
  };
  updateButton();
  return {load,clear,comparing:()=>!!comparison,reconcile}
})();
