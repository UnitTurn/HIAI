"use strict";

// This view only describes the selected project's server snapshot. Opening
// it never performs a scan, advances a round or sends a notification.
const OpsDesk=(()=>{
  const codes={
    registry:'项目登记异常',project:'收件箱或授权异常',team:'团队配置或握手异常',
    codex_hooks:'Codex 钩子异常',agy_hooks:'AGY 钩子异常',offline:'原会话离线',
    delivery:'投递异常',backlog:'消息积压超过一小时',blocker:'任务阻塞尚未答复',
    stuck:'投递任务未结束',duplicate:'重复请求或回复',workbench:'工作台无响应',
    board:'配套看板无响应',wallpaper:'独立看板无响应'
  };
  const stages={watching:'观察中',pending:'等待升级',blocked:'升级受阻',escalated:'已发起升级',closed:'已关闭'};
  const receipts={read:'已签收',replied:'已答复',unread:'未签收',unknown:'签收状态未知'};
  const reasons={persistent:'持续未解决',new_failure:'新增投递异常',critical:'关键阻塞',worsened:'异常加重'};
  const blocks={
    local_busy:['本机暂忙','其他操作正在占用本机资源。'],
    local_unavailable:['本机暂不可用','暂时无法读取核验所需的记录。'],
    missing_target:['缺少升级目标','未能锁定本项目的 @lead 原会话。'],
    target_invalid:['原目标已失效','请核对原绑定和项目授权，旧事件不会改派。'],
    evidence_unavailable:['原始依据不足','无法确认原问题仍需跟进，暂不发送。'],
    ticket_conflict:['升级记录冲突','请核对原记录，系统不会重复发送。'],
    outcome_unknown:['提交结果待确认','通知可能已提交，仅核对原记录，请勿重发。']
  };
  const label=(map,key,fallback)=>typeof key==='string'&&Object.hasOwn(map,key)?map[key]:fallback;
  const count=n=>Number.isSafeInteger(n)&&n>=0?n:'—';
  const time=ms=>Number.isSafeInteger(ms)&&ms>0&&ms<=8640000000000000?stamp(ms,true):'—';
  const eventTag=id=>typeof id==='string'&&/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(id)?
    '<code>#'+id.replaceAll('-','').slice(0,12)+'</code>':'';
  let project=null,snapshot=null,sequence=0;

  // Rechecks are neither hourly observations nor additional deliveries.
  // The server owns the schedule. Do not infer an attempt from wall time.
  function recovery(item){
    const cause=item.blocked_reason??(item.target_pinned===false?'missing_target':null);
    const [title,detail]=label(blocks,cause,['受阻原因待核对','当前记录未提供可确认的原因。']);
    const retries=count(item.retry_count),at=time(item.retry_at_ms);
    const scheduled=at!=='—';
    const history=retries!=='—'&&(retries>0||scheduled)?'<span>本轮核验重试 '+retries+' 次</span>':'';
    const next=scheduled?'<span>'+icon('retry')+'计划核验 <time>'+at+'</time></span>':
      (cause==='local_busy'||cause==='local_unavailable'||cause==='evidence_unavailable'?'<span>暂无下次核验时间</span>':'');
    return '<div class="ops-block"><strong>'+title+'</strong>'+detail+
      (next||history?'<div class="ops-recheck">'+next+history+'</div>':'')+'</div>'
  }

  function notification(item,receipt,confirmed){
    const original=Delivery.get(item.route);
    const route=item.delivery_state!=null&&item.delivery_state!==original.phase?
      Delivery.get('unknown'):original;
    // The original signal still matters for diagnosis. Its old instructions
    // must not ask someone to collect or retry an already answered message.
    const path=original.code==='unknown'?'':'<span class="ops-path">原始路径 <code>'+esc(original.code)+'</code></span>';
    const detail=confirmed||['read','replied'].includes(route.phase)?'':
      (receipt==='unread'?Delivery.describe(route):route.label);
    return '<div class="ops-route" data-phase="'+route.phase+'">'+
      '<div class="ops-receipt">升级通知 <b data-receipt="'+receipt+'">'+receipts[receipt]+'</b>'+path+'</div>'+
      (detail?'<span>'+esc(detail)+'</span>':'')+'</div>'
  }

  function incident(item){
    const closed=item.state==='closed',blocked=item.state==='blocked';
    const phase=typeof item.state==='string'&&Object.hasOwn(stages,item.state)?item.state:'unknown';
    const reason=item.reason?label(reasons,item.reason,'原因待核对'):'';
    const receipt=typeof item.receipt_state==='string'&&Object.hasOwn(receipts,item.receipt_state)?item.receipt_state:'unknown';
    const confirmed=receipt==='read'||receipt==='replied';
    const hasNotice=!!item.route||receipt!=='unknown'||phase==='escalated';
    const hint=hasNotice?'':item.state==='pending'?'正在等待确认升级结果。':item.state==='watching'?
        (item.target_pinned===false?'尚未确定本项目的 @lead 原会话。':'尚未触发升级。'):'';
    const attempts=count(item.retry_count);
    const outcome=hasNotice?notification(item,receipt,confirmed):'';
    return '<li data-stage="'+phase+'"><div class="ops-name"><b>'+label(codes,item.code,'其他巡检异常')+
      '</b><span>'+label(stages,item.state,'状态待核对')+'</span></div>'+
      '<div class="ops-line"><strong>'+count(item.rounds)+' 轮</strong><span>'+
      (closed?'关闭前 ':'')+count(item.count)+' 项</span>'+(reason?'<span>'+reason+'</span>':'')+
      ((closed||hasNotice)&&attempts>0?'<span>核验重试 '+attempts+' 次</span>':'')+'</div>'+
      (blocked&&!hasNotice?recovery(item):'')+(hint?'<div class="ops-hint">'+hint+'</div>':'')+outcome+
      '<div class="ops-times"><span>首次 '+time(item.first_ms)+'</span><span>'+
      (closed?'关闭 '+time(item.closed_ms):'最近 '+time(item.last_ms))+'</span>'+eventTag(item.id)+'</div></li>'
  }
  function render(){
    const s=snapshot,button=$('opsOpen'),dlg=$('opsDesk');
    if(!s||!button)return;
    const summary=s.active===0?(s.last_hour_ms?'当前无未结事件':'等待首轮巡检'):
      '未结 '+count(s.active)+' · 最长连续 '+count(s.max_rounds)+' 轮';
    const badge=s.blocked?'受阻 '+count(s.blocked):s.escalated?'已发起 '+count(s.escalated):
      s.active?(s.incidents.some(i=>i?.state==='pending')?'等待升级':'观察中'):s.closed?'已关闭 '+count(s.closed):'';
    button.dataset.tone=s.blocked?'blocked':s.active?'active':'quiet';
    button.innerHTML=icon('pulse')+'<span><b>巡检与升级</b><small>'+summary+'</small></span>'+
      (badge?'<strong>'+badge+'</strong>':'')+icon('arrow');
    button.hidden=false;
    button.onclick=()=>{dlg.showModal();render();$('opsList').scrollTop=0};
    dlg.onclose=()=>{if(snapshot&&shownTab==='library')$('opsOpen')?.focus({preventScroll:true})};
    if(!dlg.open)return;
    $('opsHour').textContent=s.last_hour_ms?'上次小时巡检 '+time(s.last_hour_ms):'尚无小时巡检记录';
    $('opsTotals').innerHTML=[['未结事件',s.active],['已发起升级',s.escalated],['升级受阻',s.blocked],['近期关闭',s.closed]]
      .map(([name,n])=>'<div><span>'+name+'</span><b>'+count(n)+'</b></div>').join('');
    const group=(title,list)=>list.length?'<h3>'+title+'</h3><ul>'+list.map(incident).join('')+'</ul>':'';
    const incidents=s.incidents.filter(item=>item&&typeof item==='object');
    const active=incidents.filter(item=>item.state!=='closed'),closed=incidents.filter(item=>item.state==='closed');
    const html=group('跟进中',active)+group('近期关闭',closed);
    $('opsList').innerHTML=(html||'<p class="ops-empty">'+summary+'</p>')+
      (s.omitted>0?'<p>另有 '+count(s.omitted)+' 个事件未展开，汇总已计入。</p>':'')
  }
  function clear(){project=null;hide()}
  function hide(){
    ++sequence;snapshot=null;
    const button=$('opsOpen'),dialog=$('opsDesk');
    if(button){button.hidden=true;button.textContent='';button.onclick=null}
    if(dialog.open)dialog.close();
    for(const id of ['opsHour','opsTotals','opsList'])$(id).textContent=''
  }
  async function refresh(){
    if(!project||shownTab!=='library'||!streamReady)return;
    const n=++sequence,id=project.id;
    try{
      const result=await request('escalation',undefined,id);
      if(n!==sequence||!streamReady||shownTab!=='library'||highlight!==id)return;
      if(result?.project_id!==id||!Array.isArray(result.escalation?.incidents)){
        hide();return
      }
      snapshot=result.escalation;render()
    }catch{
      if(n===sequence)hide()
    }
  }
  function select(next,focus){
    if(!next||project?.id!==next.id)clear();
    if(!next)return;
    const changed=next!==project;
    project=next;
    if(snapshot)render();
    if(focus&&snapshot)$('opsOpen').focus({preventScroll:true});
    if(changed)refresh()
  }
  return {select,refresh,clear}
})();
