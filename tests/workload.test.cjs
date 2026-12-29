'use strict';
// node --test tests/workload.test.cjs. The real desktop reader, no network or host files.
const test=require('node:test');
const assert=require('node:assert/strict');
const vm=require('node:vm');
const {readFileSync}=require('node:fs');
const {join}=require('node:path');
const sample=require('./ui/workload-fixture.cjs');
const source=['usage','workload'].map(file=>readFileSync(join(__dirname,'../ui/'+file+'.js'),'utf8')).join('\n');
function fixture(){
  const nodes=new Map(),requests=[],projects=[];
  function $(id){
    if(!nodes.has(id))nodes.set(id,{
      value:'',textContent:'',innerHTML:'',dataset:{},querySelector:()=>$(id),querySelectorAll:()=>[],
      setAttribute(k,v){this[k]=v},removeAttribute(k){delete this[k]},replaceChildren(){this.innerHTML=''}
    });
    return nodes.get(id)
  }
  for(const id of ['a','b','c','d'])projects.push({id,name:'样本'+id,state:'ready',registered:true});
  $('usageRange').value='168';$('workScope').value='window';$('commsStats').open=true;
  $('statsProject').value='a';$('workloadPanel').hidden=false;
  const env={$,document:{},AbortController,setTimeout,clearTimeout,headers:{Authorization:'synthetic'},
    esc:s=>String(s).replaceAll('&','&amp;').replaceAll('<','&lt;').replaceAll('>','&gt;').replaceAll('"','&quot;'),
    icon:()=>'',streamReady:true,enabled:Boolean,rows:()=>projects,rowFor:id=>projects.find(p=>p.id===id),
    async fetch(url,options){
      const id=options.headers['X-HIAI-Project'];
      requests.push({url,id,...options});
      const payload=env.read(id);
      return {ok:true,json:async()=>payload}
    }
  };
  const view=vm.runInNewContext(source+'\nWorkload',env);
  const load=(data,id='a')=>{env.read=()=>data;return view.load(id,()=>true)};
  const choose=which=>{$('workScope').value=which;$('workScope').onchange()};
  return {env,$,load,view,requests,projects,choose,html:()=>$('workReport').innerHTML}
}

test('binding windows share one authenticated response and keep different denominators',async()=>{
  const f=fixture();
  await f.load(sample());
  assert.match(f.html(),/模型调用<\/span><b>48%/);
  assert.match(f.html(),/96 \/ 200/);
  assert.match(f.html(),/每轮调用<\/dt><dd>3\.56/);
  assert.match(f.html(),/横向协作<\/span><b>30/);
  assert.match(f.html(),/多根项目 · 绑定原会话/);
  f.choose('common');
  assert.match(f.html(),/24 \/ 76/);assert.match(f.html(),/31\.6%/);
  assert.equal(f.requests.length,1);
  const req=f.requests[0];
  assert.equal(req.url,'/api/usage');assert.equal(req.method,'GET');
  assert.equal(req.headers['X-HIAI-Hours'],'168');assert.equal(req.headers.Authorization,'synthetic');
  assert.equal(req.id,'a');assert.equal(req.body,undefined)
});

test('only an exact lead is eligible, zero is meaningful, and turns and hours stay unknown',async()=>{
  const f=fixture(),data=sample(168,'noLead');
  data.workload.window.roles[0].role='Lead';
  await f.load(data);
  assert.doesNotMatch(f.html(),/负责人占比/);assert.match(f.html(),/没有唯一的 @lead/);
  await f.load(sample(168,'zero'));
  assert.match(f.html(),/模型调用<\/span><b>0%/);
  assert.match(f.html(),/非静默发起<\/span><b>无记录/);
  assert.match(f.html(),/每轮调用<\/dt><dd>未知/);
  assert.match(f.html(),/活跃小时段<\/dt><dd>未知/);
  assert.doesNotMatch(f.html(),/NaN|Infinity/)
});

test('partial or absent coverage never yields whole-team percentages or opaque error details',async()=>{
  const f=fixture(),data=sample(168,'partial');
  data.workload.window.roles[1].note='excluded';
  await f.load(data);
  assert.doesNotMatch(f.html(),/%|excluded|membership_unverified|binding_conflict/);
  assert.match(f.html(),/项目归属未核实/);assert.match(f.html(),/多项目冲突/);
  assert.match(f.html(),/不可用/);
  const older=sample();
  delete older.workload.window.roles[0].coverage;
  older.workload.window.roles[1].title='<b>sample</b>';
  await f.load(older);
  assert.doesNotMatch(f.html(),/%|<b>sample<\/b>/);assert.match(f.html(),/&lt;b&gt;sample/);
  await f.load(sample(168,'legacy'));assert.match(f.html(),/未提供此口径/);
  await f.load(sample(168,'empty'));assert.match(f.html(),/暂无绑定/)
});

test('changing project ignores a stale response, even for a reader that cannot abort',async()=>{
  const f=fixture();let release;
  const older=f.load(new Promise(resolve=>{release=resolve}));
  await f.load(sample(168,'noLead'),'b');
  release(sample());await older;
  assert.ok(f.requests[0].signal.aborted);
  assert.doesNotMatch(f.html(),/负责人占比/);
  await f.load({...sample(),project_id:'b'},'a');
  assert.equal(f.html(),'');assert.equal(f.$('usageRetry').hidden,false)
});

test('comparison drops revoked projects immediately and never enrolls newcomers in a running batch',async()=>{
  const f=fixture();await f.load(sample());
  let release;
  const waiting=new Promise(resolve=>{release=resolve});
  f.env.read=()=>waiting;
  const click=()=>f.$('workCompare').onclick({isTrusted:true,detail:1});
  click();assert.equal(f.requests.length,3);
  f.projects[0].registered=false;
  f.projects[2].state='draft';
  f.projects.push({id:'e',name:'新增',state:'ready',registered:true});
  f.view.reconcile();
  assert.equal(f.requests[1].signal.aborted,true);
  assert.doesNotMatch(f.$('workProjects').innerHTML,/样本a|样本c|新增/);
  release(sample());await new Promise(resolve=>setImmediate(resolve));
  assert.deepEqual(f.requests.slice(1).map(r=>r.id),['a','b','d']);
  assert.match(f.$('workProgress').textContent,/已结束/);
  click();assert.equal(f.view.comparing(),false);assert.equal(f.$('workProjects').innerHTML,'')
});

test('comparison shows real start times and independently measured lead shares, with no fabricated zeros',async()=>{
  const f=fixture();await f.load(sample());
  const none=sample();
  for(const w of Object.values(none.workload)){
    for(const r of w.roles)Object.assign(r,{calls:0,total_tokens:0,output_tokens:0})
  }
  const response={a:sample(168,'short'),b:sample(168,'noLead'),c:sample(168,'partial'),d:none};
  f.env.read=id=>response[id];
  f.$('workCompare').onclick({isTrusted:true,detail:1});
  await new Promise(resolve=>setImmediate(resolve));
  assert.match(f.$('workProjects').innerHTML,/统计起点/);
  f.choose('common');
  const panels=f.$('workProjects').innerHTML.split('</article>');
  assert.match(panels[0],/共同起点.*30 分钟/);
  assert.match(panels[0],/20%.*共 20 次.*75%.*共 800,000.*10%.*共 4,000/);
  assert.match(panels[0],/协作消息 <b>48.*横向协作 <b>15/);
  assert.match(panels[1],/48 小时.*无 @lead/);
  assert.match(panels[2],/覆盖不足/);
  assert.match(panels[3],/无记录/);
  for(const text of panels.slice(1))assert.doesNotMatch(text,/%/);
  assert.equal(f.requests.length,5)
});
