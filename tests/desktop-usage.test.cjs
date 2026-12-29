'use strict';
// node --test tests/desktop-usage.test.cjs. No server or desktop data.
const {test}=require('node:test');
const assert=require('node:assert/strict');
const vm=require('node:vm');
const {readFileSync}=require('node:fs');
const {join}=require('node:path');
const sample=require('./ui/usage-fixture.cjs');
const source=readFileSync(join(__dirname,'../ui/usage.js'),'utf8');
function fixture(){
  const nodes=new Map(),requests=[];
  function $(id){
    if(!nodes.has(id))nodes.set(id,{
      innerHTML:'',value:'',textContent:'',
      querySelector:()=>$(id),
      querySelectorAll:sel=>sel==='g'?Array.from({length:($('usageTrend').innerHTML.match(/<g>/g)||[]).length},()=>({classList:{add(){},remove(){}}})):[],
      setAttribute(k,v){this[k]=v},removeAttribute(k){delete this[k]},
      replaceChildren(...items){this.items=items;this.innerHTML=''}
    });
    return nodes.get(id)
  }
  $('usageGroup').value='roles';$('usageRange').value='168';
  const env={$,document:{},AbortController,headers:{Authorization:'synthetic'},icon:()=>'',Option:class{constructor(text,value){this.text=text;this.value=value}},
    esc:s=>String(s).replaceAll('<','&lt;').replaceAll('>','&gt;').replaceAll('"','&quot;'),
    async fetch(url,options){
      requests.push({url,...options});
      const data=env.reply();
      return {ok:true,json:async()=>data}
    }
  };
  const usage=vm.runInNewContext(source+'\nDesktopUsage',env);
  function load(data,project='sample'){
    env.reply=()=>data;
    return usage.load(project,()=>true)
  }
  function select(id,value){$(id).value=value;$(id).onchange()}
  return {$,load,select,requests,usage}
}

test('uses authenticated project GET and the exact optional period without local recalculation',async()=>{
  const {$,requests,load}=fixture();
  for(const hours of [24,168,720,null]){
    $('usageRange').value=hours===null?'':String(hours);
    await load(sample(hours));
    const r=requests.at(-1);
    assert.equal(r.url,'/api/usage');assert.equal(r.method,'GET');
    assert.equal(r.headers.Authorization,'synthetic');assert.equal(r.headers['X-HIAI-Project'],'sample');
    assert.equal(r.headers['X-HIAI-Hours'],hours===null?undefined:String(hours));
    assert.equal(r.body,undefined);
    assert.match($('usageOverview').innerHTML,/总 Token<\/span><b>1,160<\/b>/)
  }
  assert.match($('usageOverview').innerHTML,/已计价 6 \/ 9 次/);
  assert.match($('usageOverview').innerHTML,/1 个角色不可用/);
  assert.match($('usageOverview').innerHTML,/推理上报 6 \/ 9 次 · 缓存占输入 74\.7%/);
  assert.equal($('usageReport')['aria-busy'],undefined)
});

test('separate cost units, comparisons, and keyboard trend changes use one snapshot',async()=>{
  const {$,requests,load,select}=fixture();
  const data=sample();
  data.roles[0].title='<em>role</em>';data.models[0].model='<em>model</em>';
  data.roles[0].unrelated='excluded';
  await load(data);
  assert.match($('usageRows').innerHTML,/&lt;em&gt;role/);
  assert.doesNotMatch($('usageRows').innerHTML,/excluded/);
  select('usageGroup','models');assert.match($('usageRows').innerHTML,/&lt;em&gt;model/);
  assert.match($('usageRows').innerHTML,/本机费率（USD \/ 1,000,000 Token）/);
  select('usageGroup','hosts');select('usageMetric','USD');
  const host=$('usageRows').innerHTML;
  assert.equal((host.match(/<details /g)||[]).length,2);
  assert.match(host,/Codex.*data-label="调用">6<.*data-label="总 Token">700</);
  assert.match(host,/data-unit="USD">0\.025 /);
  assert.match(host,/data-unit="CNY">0\.1 /);
  assert.match(host,/data-unit="credits">1\.25 /);
  const cursor=$('usageCursor');
  cursor.onkeydown({key:'Home',preventDefault(){}});
  assert.match(cursor['aria-valuetext'],/0\.025 USD/);
  cursor.onkeydown({key:'ArrowRight',preventDefault(){}});
  assert.match(cursor['aria-valuetext'],/未知/);
  assert.equal(requests.length,1)
});

test('empty periods, missing coverage, unpriced calls, and failures stay distinct',async()=>{
  const {$,load}=fixture();
  await load(sample(168,'solo'));
  assert.match($('usageOverview').innerHTML,/无定价/);
  assert.doesNotMatch($('usageOverview').innerHTML,/data-unit/);
  await load(sample(168,'unavailable'));
  assert.match($('usageOverview').innerHTML,/模型调用<\/span><b>未知/);
  assert.match($('usageRows').innerHTML,/不可用/);
  await load(sample(168,'empty'));assert.match($('usageOverview').innerHTML,/没有桌面调用记录/);
  await load(sample(168,'unbound'));assert.match($('usageOverview').innerHTML,/暂无绑定/);
  await load(sample(24));
  assert.equal($('usageRetry').hidden,false);assert.equal($('usageOverview').innerHTML,'');
  await load(sample());assert.equal($('usageRetry').hidden,true)
});

test('multi-root sessions and unavailable roles have scoped labels, without exposing evidence',async()=>{
  const {$,load}=fixture(),sample085=require('./ui/workload-fixture.cjs');
  const report=sample085();
  report.roles[1].unrelated='excluded';
  await load(report);
  assert.match($('usageOverview').innerHTML,/多根项目 · 绑定原会话/);
  assert.match($('usageRows').innerHTML,/绑定后在其他目录中的活动/);
  assert.doesNotMatch($('usageRows').innerHTML,/excluded/);
  await load(sample085(168,'partial'));
  assert.match($('usageRows').innerHTML,/项目归属未核实/);
  assert.match($('usageRows').innerHTML,/多项目冲突/);
  assert.doesNotMatch($('usageRows').innerHTML,/membership_unverified|binding_conflict|授权/);
  const missing=sample(168,'empty');
  Object.assign(missing.roles[0],{partial:true,calls:null});
  Object.assign(missing.totals,{partial:true,calls:null});
  await load(missing);
  assert.match($('usageOverview').innerHTML,/部分数据缺失/);
  assert.doesNotMatch($('usageRows').innerHTML,/无记录/)
});

test('missing reasoning alone leaves the total intact and only observed turns are shown',async()=>{
  const {$,load,select}=fixture();
  await load(sample(168,'reasoning'));
  const summary=$('usageOverview').innerHTML;
  assert.doesNotMatch(summary,/部分数据缺失|仅含已知数据/);
  assert.match(summary,/总量上报 9 \/ 9 次 · 推理上报 6 \/ 9 次/);
  const details=$('usageRows').innerHTML;
  assert.match(details,/每次调用平均 Token <b>155<\/b>/);
  assert.match(details,/可确认轮次 <b>2<\/b>/);
  assert.equal((details.match(/可确认轮次/g)||[]).length,1);
  assert.match(details,/其中推理<b>未知/);
  select('usageGroup','hosts');
  assert.doesNotMatch($('usageRows').innerHTML,/部分数据|可确认轮次/);
  select('usageGroup','models');
  assert.match($('usageRows').innerHTML,/每次调用平均 Token <b>153\.33<\/b>/);
  assert.doesNotMatch($('usageRows').innerHTML,/可确认轮次/);
  const measured=sample(168,'reasoning');
  measured.totals.reported_total=7;
  measured.models[0].reported_total=2;
  measured.models[0].observed_turns=1;
  await load(measured);
  assert.match($('usageOverview').innerHTML,/部分数据缺失/);
  assert.match($('usageRows').innerHTML,/每次调用平均 Token <b>310<\/b>（按 2 次已上报调用）/);
  assert.match($('usageRows').innerHTML,/可确认轮次 <b>1<\/b>/)
});

test('each unit keeps its three cost amounts, including zeros and unknowns, without reconstruction',async()=>{
  const {$,load,select}=fixture();
  const data=sample();
  delete data.totals.costs[2].output_amount;
  await load(data);
  const summary=$('usageOverview').innerHTML;
  assert.match(summary,/USD<\/th><td>0\.008<\/td><td>0\.0075<\/td><td>0\.0095<\/td>/);
  assert.match(summary,/CNY<\/th><td>0\.04<\/td><td>0<\/td><td>0\.06<\/td>/);
  assert.match(summary,/credits<\/th><td>0\.2<\/td><td>0\.7<\/td><td>未知<\/td>/);
  for(const group of ['roles','models','hosts']){
    select('usageGroup',group);
    assert.match($('usageRows').innerHTML,/USD<\/th><td>0\.008/);
    assert.match($('usageRows').innerHTML,/CNY<\/th><td>0\.04/)
  }
  select('usageGroup','models');
  await load(sample(168,'solo'));
  assert.doesNotMatch($('usageRows').innerHTML,/usage-expenses/);
  assert.match($('usageRows').innerHTML,/\.hiai-user\/usage-rates\.toml/);
});

test('unrecognized Codex models never suggest a price override',async()=>{
  const {$,load,select}=fixture();
  const data=sample(168,'solo');
  Object.assign(data.models[0],{host:'codex',model:'codex-unrecognized'});
  await load(data);
  select('usageGroup','models');
  assert.match($('usageRows').innerHTML,/未识别的 Codex 型号/);
  assert.match($('usageRows').innerHTML,/暂不支持估价/);
  assert.doesNotMatch($('usageRows').innerHTML,/usage-rates\.toml/);
});

test('late responses cannot cross a project switch or restore a closed report',async()=>{
  const {$,load,usage,requests}=fixture();
  let finish;
  const delayed=()=>new Promise(resolve=>{finish=resolve});
  const first=load(delayed(),'first');
  assert.equal($('usageReport')['aria-busy'],'true');
  await load(sample(168,'solo'),'second');
  assert.equal(requests[0].signal.aborted,true);
  finish(sample());await first;
  assert.match($('usageRows').innerHTML,/独立样本/);
  assert.doesNotMatch($('usageRows').innerHTML,/alpha/);
  const last=load(delayed());
  usage.clear();finish(sample());await last;
  assert.equal($('usageOverview').innerHTML,'');assert.equal($('usageFeedback').textContent,'');
  assert.ok($('usageAnalysis').hidden)
});

test('the desktop shortcut coalesces invalidations during a slow read and stops on close',async()=>{
  const elements=new Map(),jobs=[],timers=new Set();
  function $(id){
    if(!elements.has(id))elements.set(id,{
      append(){},replaceChildren(){},setAttribute(){},removeAttribute(){},
      showModal(){this.open=true},close(){this.open=false;this.onclose()}
    });
    return elements.get(id)
  }
  const project={id:'sample',name:'合成项目'};
  const fixture={$,document:{createElement:$},Option:class{},rows:()=>[project],rowFor:()=>project,
    enabled:()=>true,streamReady:true,
    setTimeout(fn){timers.add(fn);return fn},clearTimeout(fn){timers.delete(fn)},
    DesktopUsage:{clear(){},load(id,current,background){
      return new Promise(resolve=>jobs.push({id,current,background,resolve}))
    }}
  };
  const comms=readFileSync(join(__dirname,'../ui/comms.js'),'utf8');
  const stats=vm.runInNewContext(comms+'\nCommsStats',fixture);
  stats.open(project.id,true);
  assert.equal(jobs.length,1);assert.equal(jobs[0].background,false);
  stats.invalidate();stats.invalidate();stats.invalidate();
  assert.equal(timers.size,0);
  jobs[0].resolve();await new Promise(resolve=>setImmediate(resolve));
  assert.equal(timers.size,1);
  stats.invalidate();assert.equal(timers.size,1);
  const [read]=timers;
  const finished=read();
  assert.equal(jobs.length,2);assert.equal(jobs[1].background,true);
  stats.invalidate();stats.close();
  assert.equal(jobs[1].current(),false);
  jobs[1].resolve();await finished;
  assert.equal(timers.size,0);assert.equal(jobs.length,2)
});
