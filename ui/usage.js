"use strict";

// Only project-scoped aggregate fields enter this view. Never infer model
// calls from messages or reconstruct total_tokens from overlapping counters.
const DesktopUsage=(()=>{
  const report=$('usageReport'),overview=$('usageOverview'),analysis=$('usageAnalysis');
  const feedback=$('usageFeedback'),trend=$('usageTrend'),rows=$('usageRows'),metric=$('usageMetric');
  const units=['credits','USD','CNY'];
  const components=[['input_amount','非缓存输入'],['cached_amount','缓存输入'],['output_amount','输出']];
  const tokens=[['input_tokens','非缓存输入'],['cached_tokens','缓存输入'],['output_tokens','输出'],['reasoning_tokens','其中推理']];
  const counts=new Intl.NumberFormat('zh-CN');
  const prices=new Intl.NumberFormat('zh-CN',{maximumSignificantDigits:10});
  const averages=new Intl.NumberFormat('zh-CN',{maximumFractionDigits:2});
  const short=new Intl.NumberFormat('zh-CN',{notation:'compact',maximumSignificantDigits:3});
  const local=new Intl.DateTimeFormat('zh-CN',{month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit',hourCycle:'h23'});
  const day=new Intl.DateTimeFormat('zh-CN',{month:'2-digit',day:'2-digit'});
  const clock=new Intl.DateTimeFormat('zh-CN',{hour:'2-digit',minute:'2-digit',hourCycle:'h23'});
  const valid=n=>Number.isSafeInteger(n)&&n>=0;
  const count=n=>valid(n)?counts.format(n):'未知';
  function partial(s){
    if(s.status==='partial'||s.status==='unavailable')return true;
    if(valid(s.calls)&&valid(s.reported_total)&&s.reported_total<s.calls)return true;
    // Reasoning is included in output. Missing detail for this subset
    // doesn't make a fully measured token total incomplete.
    const onlyReasoning=valid(s.calls)&&s.calls>0&&s.reported_total===s.calls&&
      valid(s.reported_reasoning)&&s.reported_reasoning<s.calls&&
      [s.total_tokens,s.input_tokens,s.cached_tokens,s.output_tokens].every(valid);
    return s.partial===true&&!onlyReasoning
  }
  const host=h=>h==='agy'?'AGY':h==='codex'?'Codex':'未知宿主';
  function source(r){
    if(r.coverage==='bound_session')return ['多根项目 · 绑定原会话','包括该原会话绑定后在其他目录中的活动，不能全部归因于本项目。'];
    if(r.status!=='unavailable')return ['',''];
    switch(r.coverage){
      case 'membership_unverified':return ['项目归属未核实','暂未核实该原会话在多根项目中的归属。'];
      case 'binding_conflict':return ['多项目冲突','该原会话存在多项目绑定冲突，请核对项目绑定。'];
      default:return ['不可用','当前无法读取该角色的用量。']
    }
  }
  const unitValue=(s,unit,field='amount')=>{
    const value=s.costs?.find(c=>c.unit===unit)?.[field];
    return Number.isFinite(value)&&value>=0?value:null
  };
  const number=(s,key)=>units.includes(key)?unitValue(s,key):valid(s[key])?s[key]:null;
  const label=key=>key==='calls'?'调用次数':key==='total_tokens'?'总 Token':'估算费用 · '+key;
  const dimension=()=>$('usageGroup').querySelector(':checked').value;
  let snapshot=null,pending=null,preferredMetric='total_tokens',pinnedTime=null;

  function coverage(s){
    if(!valid(s.priced_calls))return '计价覆盖未知';
    if(!valid(s.calls))return '已计价 '+count(s.priced_calls)+' 次 · 总次数未知';
    if(!s.calls)return '无调用';
    return '已计价 '+count(s.priced_calls)+' / '+count(s.calls)+' 次'
  }
  function reporting(s,key,name){
    return valid(s[key])&&valid(s.calls)&&s.calls>0?name+' '+count(s[key])+' / '+count(s.calls)+' 次':''
  }
  function context(s){
    const parts=[reporting(s,'reported_total','总量上报'),reporting(s,'reported_reasoning','推理上报')];
    if(Number.isFinite(s.cache_share)&&s.cache_share>=0&&s.cache_share<=1)
      parts.push('缓存占输入 '+(100*s.cache_share).toFixed(1)+'%');
    return parts.filter(Boolean).join(' · ')
  }
  function rateText(rate){
    if(!rate||!units.includes(rate.unit)||!valid(rate.per_tokens)||rate.per_tokens===0||
      ![rate.input,rate.cached,rate.output].every(n=>Number.isFinite(n)&&n>=0))return '';
    const name=rate.source==='local'?'本机费率':rate.source==='codex_standard'?'Codex 标准参考价':'参考费率';
    return name+'（'+rate.unit+' / '+count(rate.per_tokens)+' Token）非缓存输入 '+prices.format(rate.input)+
      ' · 缓存输入 '+prices.format(rate.cached)+' · 输出 '+prices.format(rate.output)
  }
  function costs(s,plain=false){
    const values=units.filter(unit=>unitValue(s,unit)!==null);
    if(!values.length)return s.calls===0?'无调用':s.priced_calls===0&&valid(s.calls)?'无定价':'未知';
    if(plain)return values.map(unit=>prices.format(unitValue(s,unit))+' '+unit).join('、');
    return values.map(unit=>'<span data-unit="'+unit+'">'+prices.format(unitValue(s,unit))+' <small>'+unit+'</small></span>').join('')
  }
  function expenseTable(s){
    const priced=units.filter(unit=>unitValue(s,unit)!==null);
    if(!priced.some(unit=>components.some(([key])=>unitValue(s,unit,key)!==null)))return '';
    return '<table class="usage-expenses" aria-label="估算费用构成"><thead><tr><th scope="col">单位</th>'+
      components.map(([,name])=>'<th scope="col">'+name+'</th>').join('')+'</tr></thead><tbody>'+
      priced.map(unit=>'<tr><th scope="row">'+unit+'</th>'+components.map(([key])=>{
        const n=unitValue(s,unit,key);
        return '<td>'+(n===null?'未知':prices.format(n))+'</td>'
      }).join('')+'</tr>').join('')+'</tbody></table>'
  }
  function perCall(s){
    const observed=valid(s.reported_total)?s.reported_total:partial(s)?null:s.calls;
    const measured=valid(observed)&&observed>0&&valid(s.total_tokens)&&(!valid(s.calls)||observed<=s.calls);
    const average=measured?averages.format(s.total_tokens/observed):'未知';
    const limited=measured&&observed!==s.calls?'（按 '+count(observed)+' 次已上报调用）':'';
    return '<div class="usage-average"><span>每次调用平均 Token <b>'+average+'</b>'+limited+'</span>'+
      (valid(s.observed_turns)?'<span>可确认轮次 <b>'+count(s.observed_turns)+'</b></span>':'')+'</div>'
  }
  function tokenBreakdown(s){
    return '<div class="usage-tokens">'+tokens.map(([key,name])=>
      '<span>'+name+'<b>'+count(s[key])+'</b></span>').join('')+'</div>'
  }

  // Roles form one partition. Never add model totals to the role totals or
  // combine credits with currency. A missing host remains unknown.
  function byHost(roles){
    return [...new Set(roles.map(r=>r.host))].map(name=>{
      const group=roles.filter(r=>r.host===name);
      const available=group.filter(r=>r.status!=='unavailable');
      const summary={host:name,partial:group.some(partial),costs:[]};
      for(const key of ['calls','total_tokens','priced_calls',...tokens.map(([k])=>k)]){
        const known=available.map(r=>r[key]).filter(valid);
        summary[key]=known.length?known.reduce((a,b)=>a+b,0):null;
        if(key!=='reasoning_tokens'&&known.length<available.length)summary.partial=true
      }
      for(const key of ['reported_total','reported_reasoning']){
        if(available.length&&available.every(r=>valid(r[key])))summary[key]=available.reduce((n,r)=>n+r[key],0)
      }
      for(const unit of units){
        const priced=available.filter(r=>unitValue(r,unit)!==null);
        if(!priced.length)continue;
        const cost={unit};
        for(const key of ['amount',...components.map(([k])=>k)]){
          const values=priced.map(r=>unitValue(r,unit,key));
          if(values.every(n=>n!==null))cost[key]=values.reduce((a,b)=>a+b,0)
        }
        summary.costs.push(cost)
      }
      if(!available.length)summary.status='unavailable';
      else if(group.every(r=>r.status==='empty'))summary.status='empty';
      return summary
    })
  }

  function drawOverview({totals:t,roles,pricing_error}){
    const unavailable=roles.filter(r=>r.status==='unavailable').length;
    const limited=partial(t)||roles.some(partial);
    const readable=roles.length-unavailable;
    const field=(key,name,value,detail)=>'<div data-usage="'+key+'"><span>'+name+'</span><b>'+value+'</b><small>'+detail+'</small></div>';
    const info=context(t),expenses=expenseTable(t);
    const expanded=overview.querySelector('details')?.open,focused=document.activeElement?.id==='usageCostTitle';
    overview.innerHTML='<section aria-label="桌面用量概览" class="usage-summary"><div class="usage-kpis">'+
      field('calls','模型调用',count(t.calls),'可读取 '+readable+' / '+roles.length+' 个角色')+
      field('total_tokens','总 Token',count(t.total_tokens),limited?'仅含已知数据':'按原会话统计')+
      field('costs','估算费用',costs(t),coverage(t))+'</div>'+tokenBreakdown(t)+
      (info?'<div class="usage-coverage">'+info+'</div>':'')+
      (expenses?'<details class="usage-costs"'+(expanded?' open':'')+'><summary id="usageCostTitle">'+icon('right')+'估算费用构成</summary>'+expenses+'</details>':'')+'</section>'+
      (limited?'<p class="usage-limit">部分数据缺失'+(unavailable?'，'+unavailable+' 个角色不可用':'')+'。未知项未按零计入。</p>':'')+
      (roles.some(r=>r.coverage==='bound_session')?'<p class="usage-limit">多根项目 · 绑定原会话。'+source({coverage:'bound_session'})[1]+'</p>':'')+
      (pricing_error===true?'<p class="usage-limit">本机 usage-rates.toml 不可用，已暂停估价。调用和 Token 仍正常统计。</p>':'');
    if(expenses&&focused)$('usageCostTitle').focus({preventScroll:true})
  }

  function compare(){
    const group=dimension(),key=metric.value;
    const items=group==='hosts'?byHost(snapshot.roles):snapshot[group].slice();
    const heading={roles:'角色与宿主',models:'模型与宿主',hosts:'宿主'}[group];
    const value=r=>r.status==='unavailable'?null:number(r,key);
    items.sort((a,b)=>(value(b)??-1)-(value(a)??-1));
    const max=items.reduce((n,r)=>Math.max(n,value(r)??0),0);
    const detail=items.map(r=>{
      const unknownCodex=r.host==='codex'&&r.model==='codex-unrecognized';
      const model=unknownCodex?'未识别的 Codex 型号':r.model;
      const name=group==='roles'?r.title||r.role:group==='models'?model||'未知模型':host(r.host);
      const meta=group==='hosts'?'':host(r.host)+(group==='roles'?' · @'+r.role:'');
      const [badge,hint]=group==='roles'?source(r):['',''];
      const status=[badge,r.status==='unavailable'?(badge?'':'不可用'):partial(r)?'部分数据':r.status==='empty'?'无记录':''].filter(Boolean).join(' · ');
      const width=max>0&&value(r)!==null?100*value(r)/max:0;
      const s=r.status==='unavailable'?{}:r;
      const description=[name,meta,status,'调用 '+count(s.calls),'总 Token '+count(s.total_tokens),'估算费用 '+costs(s,true)].filter(Boolean).join('，');
      const identity=esc(JSON.stringify([group,r.host,r.role,r.model]));
      const detailNote=[coverage(s),context(s),group==='models'?rateText(s.rate):''].filter(Boolean).join(' · ');
      let config=hint?'<small>'+hint+'</small>':'';
      if(group==='models'&&!s.rate&&s.priced_calls===0&&s.calls>0){
        config=unknownCodex?'<small>此分组包含未识别的型号，仅统计用量，暂不支持估价。</small>':
          '<small>可在用户目录 <code>.hiai-user/usage-rates.toml</code> 配置参考费率。</small>'
      }
      return '<details data-usage-key="'+identity+'"><summary class="usage-row" aria-label="'+esc(description)+'"><span class="usage-name">'+icon('right')+'<span><strong>'+esc(name)+'</strong>'+
        (meta?'<small>'+esc(meta)+'</small>':'')+(status?'<small class="usage-warning">'+status+'</small>':'')+
        '<svg class="usage-rank" viewBox="0 0 100 3" preserveAspectRatio="none" aria-hidden="true"><rect width="'+width+'" height="3"/></svg></span></span>'+
        '<span data-label="调用">'+count(s.calls)+'</span><span data-label="总 Token">'+count(s.total_tokens)+'</span>'+
        '<span class="usage-cost" data-label="估算费用">'+costs(s)+'</span></summary>'+
        '<div class="usage-expanded">'+perCall(s)+tokenBreakdown(s)+'<small>'+detailNote+'</small>'+expenseTable(s)+config+'</div></details>'
    }).join('');
    rows.innerHTML='<p class="usage-sort">按'+esc(label(key))+'降序排列，展开可查看 Token 明细与计价覆盖。</p>'+
      (detail?'<div class="usage-row usage-columns" aria-hidden="true"><span>'+heading+'</span><span>调用</span><span>总 Token</span><span>估算费用</span></div>'+detail:
      '<p class="usage-empty">此时段没有可对比的'+heading+'记录。</p>')
  }

  function drawTrend(){
    const series=snapshot.trend.slice().sort((a,b)=>a.start_ms-b.start_ms);
    const key=metric.value,bucket=snapshot.bucket_ms;
    const known=series.map(s=>number(s,key)).filter(n=>n!==null);
    if(!known.length){
      trend.innerHTML='<p class="usage-empty">此时段没有可绘制的'+esc(label(key))+'数据。</p>';return
    }
    // Preserve gaps on the time axis. An unknown value gets a short dash
    // below the baseline, never a zero-height bar.
    const first=series[0].start_ms,last=series.at(-1).start_ms;
    const span=last-first+bucket,step=1000*bucket/span;
    const width=Math.min(68,step*.72),max=known.reduce((a,b)=>Math.max(a,b),0);
    const center=s=>1000*(s.start_ms-first)/span+step/2;
    const bars=series.map(s=>{
      const n=number(s,key),height=max&&n?Math.max(1,100*n/max):0;
      const x=center(s)-width/2;
      return '<g><rect class="usage-band" x="'+x+'" width="'+width+'" height="104" rx="3"/>'+
        '<rect class="'+(n===null?'usage-missing':'usage-bar')+'" x="'+x+'" width="'+width+
        '" y="'+(n===null?107:104-height)+'" height="'+(n===null?3:height)+'" rx="'+Math.min(3,width/3)+'"/></g>'
    }).join('');
    const fullYear=new Date(first).getFullYear()!==new Date(last).getFullYear()||snapshot.hours===null;
    const tick=fullYear?new Intl.DateTimeFormat('zh-CN',{year:'numeric',month:'2-digit',day:'2-digit'}):span<=86400000?clock:day;
    const instant=ms=>(fullYear?new Date(ms).getFullYear()+'/':'')+local.format(ms);
    const gap=known.length<series.length?' · 橙线为未知值':'';
    trend.innerHTML='<div class="usage-plot"><div class="usage-axis"><span>'+(max?short.format(max):'')+'</span><span>0</span></div>'+
      '<div id="usageCursor" role="slider" aria-label="'+esc(label(key))+'，选择趋势时段" aria-valuemin="1" aria-valuemax="'+series.length+'" tabindex="0">'+
      '<svg viewBox="0 0 1000 112" preserveAspectRatio="none" aria-hidden="true">'+
      '<path d="M0 4H1000 M0 54H1000 M0 104H1000"/>'+bars+'</svg></div>'+
      '<div class="usage-dates"><span>'+tick.format(first)+'</span>'+
      (series.length>1?'<span>'+tick.format(last)+'</span>':'')+'</div></div>'+
      '<div class="usage-readout"><span id="usagePoint"></span><small>点选或按左右键查看'+gap+'</small></div>';
    const cursor=$('usageCursor'),groups=cursor.querySelectorAll('g');
    let selected=-1;
    function select(i){
      const index=Math.max(0,Math.min(i,series.length-1));
      if(index===selected)return;
      groups[selected]?.classList.remove('chosen');
      groups[index].classList.add('chosen');selected=index;
      const s=series[index],n=number(s,key);
      pinnedTime=index===series.length-1?null:s.start_ms;
      const begin=Math.max(s.start_ms,snapshot.hours?snapshot.as_of_ms-snapshot.hours*3600000:0);
      const end=Math.min(s.start_ms+bucket,snapshot.as_of_ms);
      const endTime=new Date(end).toDateString()===new Date(begin).toDateString()?clock.format(end):instant(end);
      const value=n===null?'未知':units.includes(key)?prices.format(n)+' '+key:count(n)+(key==='calls'?' 次':' Token');
      const text=instant(begin)+' – '+endTime+'  ·  '+value+(partial(s)?'（部分）':'');
      $('usagePoint').textContent=text;
      cursor.setAttribute('aria-valuenow',index+1);cursor.setAttribute('aria-valuetext',text)
    }
    function point(e){
      const rect=cursor.getBoundingClientRect(),x=1000*(e.clientX-rect.left)/rect.width;
      let nearest=0;
      for(let i=1;i<series.length;i++)if(Math.abs(center(series[i])-x)<Math.abs(center(series[nearest])-x))nearest=i;
      select(nearest)
    }
    cursor.onpointermove=e=>{if(e.pointerType==='mouse')point(e)};
    cursor.onclick=point;
    cursor.onkeydown=e=>{
      const positions={Home:0,End:series.length-1,ArrowLeft:selected-1,ArrowDown:selected-1,ArrowRight:selected+1,ArrowUp:selected+1};
      if(Object.hasOwn(positions,e.key)){e.preventDefault();select(positions[e.key])}
    };
    const pinned=series.findIndex(s=>s.start_ms===pinnedTime);
    select(pinned<0?series.length-1:pinned)
  }

  function draw(data){
    const {roles,totals,models,trend:points}=data;
    if(!totals||!Array.isArray(roles)||!Array.isArray(models)||!Array.isArray(points)||
       !valid(data.as_of_ms)||points.length&&(!valid(data.bucket_ms)||data.bucket_ms===0||points.some(p=>!valid(p.start_ms))))throw Error();
    const time='截至 '+local.format(data.as_of_ms)+' · 本机时间';
    if(feedback.textContent!==time)feedback.textContent=time;
    if(!roles.length||roles.every(r=>r.status==='empty'&&!partial(r))){
      snapshot=null;analysis.hidden=true;trend.replaceChildren();rows.replaceChildren();metric.replaceChildren();
      overview.innerHTML='<div class="usage-empty">'+icon('monitor')+(roles.length?'此时段没有桌面调用记录，可切换时段查看。':'本项目暂无绑定的 Codex 或 AGY 桌面原会话。')+'</div>';
      return
    }
    const opened=new Set([...rows.querySelectorAll('details[open]')].map(el=>el.dataset.usageKey));
    const focused=document.activeElement;
    const focusedKey=focused?.closest?.('[data-usage-key]')?.dataset.usageKey;
    const scroll=$('commsStats').scrollTop;
    snapshot=data;
    drawOverview(data);
    const available=['total_tokens','calls',...units.filter(u=>unitValue(totals,u)!==null)];
    metric.replaceChildren(...available.map(k=>new Option(label(k),k)));
    metric.value=available.includes(preferredMetric)&&number(totals,preferredMetric)!==null?
      preferredMetric:valid(totals.total_tokens)?'total_tokens':'calls';
    drawTrend();compare();analysis.hidden=false;
    for(const item of rows.querySelectorAll('details')){
      item.open=opened.has(item.dataset.usageKey);
      if(item.dataset.usageKey===focusedKey)item.querySelector('summary').focus({preventScroll:true})
    }
    if(focused?.id==='usageCursor')$('usageCursor')?.focus({preventScroll:true});
    $('commsStats').scrollTop=scroll
  }

  function clear(message=''){
    pending?.abort();pending=null;snapshot=null;pinnedTime=null;
    for(const node of [overview,trend,rows,metric])node.replaceChildren();
    analysis.hidden=true;report.removeAttribute('aria-busy');
    feedback.textContent=message;$('usageRetry').hidden=true
  }
  const period=()=>Number($('usageRange').querySelector(':checked').value)||null;
  async function read(id,hours,signal){
    const h={...headers,'X-HIAI-Project':id};
    if(hours!==null){
      if(![24,168,720].includes(hours))throw Error();
      h['X-HIAI-Hours']=String(hours)
    }
    const res=await fetch('/api/usage',{method:'GET',headers:h,cache:'no-store',signal});
    if(!res.ok)throw Error();
    const value=await res.json();
    if(value.version!==1||value.hours!==hours||('project_id' in value&&value.project_id!==id))throw Error();
    return value
  }
  async function load(id,current,background=false){
    const hours=period();
    if(!background||!snapshot){
      clear('正在读取桌面用量…');
      report.setAttribute('aria-busy','true')
    }
    const controller=pending=new AbortController();
    const active=()=>pending===controller&&current();
    try{
      const value=await read(id,hours,controller.signal);
      if(!active())return;
      draw(value)
    }catch{
      if(active()){
        clear('无法读取本项目的桌面用量。');$('usageRetry').hidden=false
      }
    }finally{
      if(pending===controller){pending=null;report.removeAttribute('aria-busy')}
    }
  }
  metric.onchange=()=>{if(snapshot){preferredMetric=metric.value;drawTrend();compare()}};
  $('usageGroup').onchange=()=>{if(snapshot)compare()};
  return {load,clear,read,period,source}
})();
