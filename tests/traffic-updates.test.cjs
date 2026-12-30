'use strict';
// node --test tests/traffic-updates.test.cjs. No browser, server or project.
const {test}=require('node:test');
const assert=require('node:assert/strict');
const {readFileSync}=require('node:fs');
const {join}=require('node:path');
const vm=require('node:vm');
const {states,script}=require('./ui/delivery-fixture.cjs');
const source=name=>readFileSync(join(__dirname,'../ui/'+name+'.js'),'utf8');
const at=1810000000000,hour=3600000;
const page=(cursor,messages=[],updates=[],extra={})=>({
  project_id:'p',generation:'g',members:[],cursor,messages,updates,...extra
});
const edge=(seq,fail=false)=>({seq,ts:at,from:'r0',to:'r1',fail});
const anon={status:m=>({fail:m.fail})};
const mass=s=>s.links.pair('r1','r0');

test('management notifications use exactly the public outcomes and never echo unknown codes',()=>{
  const d=vm.runInNewContext(script+'Delivery');
  const notices=Object.entries(states).filter(([,s])=>s.notification);
  assert.equal(notices.length,19);
  for(const [code,state] of notices){
    const text=d.notices([{role:'a',status:code},{role:'b',status:code}],r=>'@'+r);
    assert.equal(text,'@a、@b '+state.label+' · '+state.detail);
    assert.equal(d.get(code).failure===true,state.failure===true)
  }
  for(const status of ['unknown','constructor','__proto__','<b>untrusted</b>','team_replied',undefined,{}]){
    assert.equal(d.notices([{role:'a',status}],r=>r),'a '+states.unknown.label+' · '+states.unknown.detail)
  }
  assert.equal(d.notices(null,String),'');
  assert.equal(d.get('delivery_unknown').phase,'unknown');
  assert.equal(d.get('delivery_unknown').failure,true);
  assert.equal(d.get('codex_queued').phase,'host');
  assert.equal(d.get('agentapi_accepted').phase,'host')
});

test('same-cursor corrections adjust only the original decayed mass, once per flip',()=>{
  let now=at;
  const r=vm.runInNewContext(source('relations')+'\nRelations',{Date:{now:()=>now}});
  const initial=r.traffic('p',null,anon).accept(page(8,[edge(8)],[],{
    gravity:{at,pairs:[{from:'r1',to:'r0',mass:11}]}
  }));
  now+=hour;
  const pull=r.traffic('p',initial,anon);
  const failed=page(8,[],[{seq:8,fail:true},{seq:8,fail:true},{seq:7,fail:true}]);
  const corrected=pull.accept(failed);
  assert.equal(mass(corrected),5);
  assert.notEqual(corrected.revision,initial.revision);
  assert.equal(initial.latest[0].fail,false,'an aborted pull must leave the committed cache intact');
  const repeated=pull.accept(failed);
  assert.equal(mass(repeated),5);
  assert.equal(repeated.revision,corrected.revision);
  now+=hour;
  const restored=pull.accept(page(8,[],[{seq:8,fail:false}]));
  assert.equal(mass(restored),11*.25);
  assert.equal(pull.arrivals.length,0);
});

test('a mixed delta corrects before eviction and animates only fresh rows across pages',()=>{
  const r=vm.runInNewContext(source('relations')+'\nRelations',{Date:{now:()=>at}});
  const pull=r.traffic('p',null,anon);
  pull.accept(page(64,Array.from({length:64},(_,i)=>edge(i+1))));
  const middle=pull.accept(page(65,[edge(64),edge(65),edge(65)],[{seq:1,fail:true}],{more:true}));
  assert.equal(mass(middle),64);
  assert.equal(middle.latest[0].seq,2);
  const end=pull.accept(page(66,[edge(66)],[{seq:1,fail:false},{seq:65,fail:true},{seq:66,fail:true}]));
  assert.equal(mass(end),64);
  assert.equal(end.latest.length,64);
  assert.deepEqual(Array.from(pull.arrivals,m=>[m.seq,m.fail]),[[65,true],[66,false]]);
  const reset=pull.accept(page(65,[edge(65)],[{seq:65,fail:true}],{generation:'next'}));
  assert.equal(mass(reset),1);
  assert.equal(pull.arrivals.length,0);
});

test('anonymous board redraws on a fail flip, keeps the active flight and never replays it',async()=>{
  const pages=[
    page(1,[edge(1)]),
    page(1,[],[{seq:1,fail:true}]),
    page(1,[],[{seq:1,fail:true}]),
    page(2,[edge(2)],[{seq:1,fail:false}]),
    page(2,[],[{seq:2,fail:true}])
  ];
  const layouts=[],signals=[],after=[];
  const reader={read:async()=>pages.length?{value:Buffer.from('data: update\n\n')}:{done:true}};
  class Field{
    pulses=[];
    layout(scene){this.scene=scene;if(scene.teams.length)layouts.push(mass(scene.teams[0]))}
    signal(m){const pulse={...m};this.pulses.push(pulse);signals.push(pulse)}
    motion(){} visible(){}
  }
  vm.runInNewContext(source('relations')+'\n'+source('board'),{
    Particles:{Field,palettes:[[]],hash:()=>0},Date:{now:()=>at},TextDecoder,AbortController,
    document:{body:{clientWidth:800,clientHeight:600,dataset:{}},getElementById:()=>({dataset:{}}),addEventListener(){}},
    window:{addEventListener(){}},matchMedia:()=>({addEventListener(){}}),clearTimeout(){},setTimeout(){},
    location:{hash:''},sessionStorage:{getItem:()=>'a'.repeat(32),setItem(){}},
    fetch:async (url,{headers})=>{
      if(url==='/api/events')return {ok:true,body:{getReader:()=>reader}};
      if(url==='/api/board')return {ok:true,json:async()=>({teams:[{id:'p'}]})};
      if(url!=='/api/board/traffic')throw Error(url);
      after.push(headers['X-HIAI-After']);
      return {ok:true,json:async()=>pages.shift()}
    }
  });
  await new Promise(resolve=>setImmediate(resolve));
  assert.deepEqual(after,[undefined,'1','1','1','2']);
  assert.deepEqual(layouts,[1,0,2,1]);
  assert.deepEqual(signals.map(m=>[m.seq,m.fail]),[[2,true]]);
  assert.ok(!('route' in signals[0]))
});

test('workbench patches the same feed button without sending signals or losing reply and silent semantics',async()=>{
  const nodes=new Map(),events=[];
  function element(){
    const span={};
    return {dataset:{},children:[],clientWidth:0,clientHeight:0,style:{setProperty(k,v){this[k]=v}},
      classList:{toggle(){},add(){},remove(){}},addEventListener(){},querySelector:sel=>sel==='span'?span:null,
      setAttribute(k,v){this[k]=v},append(child){this.children.push(child)},replaceChildren(){this.children=[]}}
  }
  function get(id){if(!nodes.has(id))nodes.set(id,element());return nodes.get(id)}
  get('spaceFilter').value='all';
  const project={id:'p',name:'Team',members:2,state:'ready'};
  let response;
  const {Gravity,Comms}=vm.runInNewContext(
    script+['relations','app','bindings','gravity','comms'].map(source).join('\n')+'\n;({Gravity,Comms})',{
      document:{getElementById:get,createElement:element,querySelectorAll:()=>[],addEventListener(){},hidden:true},
      window:{addEventListener(){},dispatchEvent:e=>events.push(e.detail)},innerWidth:1000,
      ResizeObserver:class{observe(){}},CustomEvent:class{constructor(_,e){this.detail=e.detail}},Option:class{},
      location:{hash:''},sessionStorage:{getItem(){}},matchMedia:()=>({addEventListener(){}}),
      Particles:{palettes:[['','','','blue']]},rowFor:()=>project,configured:()=>true,enabled:()=>true,highlight:'p',
      fetch:async url=>{assert.equal(url,'/api/traffic');return {ok:true,json:async()=>response}}
    });
  async function apply(next){
    response=next;
    await Gravity.refresh({projects:[project]});
    return get('spaceFeed').children[0]
  }
  const line=await apply(page(1,[{...edge(1),route:'push_failed'}]));
  assert.equal(line.querySelector('span').textContent,states.push_failed.label);
  for(const [route,{label,failure:fail}] of [...Object.entries(states),['<opaque>',states.unknown]]){
    assert.equal(await apply(page(1,[],[{seq:1,route}])),line);
    assert.equal(line.querySelector('span').textContent,label);
    assert.ok(line['aria-label'].includes(label));
    assert.ok(!line['aria-label'].includes('<opaque>'));
    assert.equal(line.style['--ink'],fail?'#ff866c':'blue')
  }
  assert.equal(events.length,0);
  const reply=await apply(page(2,[{...edge(2),reply:true,route:'operator_inbox'}],[{seq:1,route:'replied'}]));
  assert.equal(reply.querySelector('span').textContent,'回复');
  assert.deepEqual(events.map(e=>[e.seq,e.replay]),[[2,false]]);
  const quiet={silent:true,kind:'info',route:'read',read_at:at};
  assert.match(Comms.badge(quiet),/知会 · 静默/);
  assert.equal(Comms.outcome(quiet,false).label,'已签收');
  assert.equal(Comms.outcome(quiet,true).label,'已回复');
  assert.equal(Comms.outcome({route:'read',read_at:null}).label,'签收待确认');
  assert.equal(Comms.outcome({parent:'m1',route:'read'}),null);
  for(const route of ['retry_pending','delivery_unknown','team_failed','stored_offline']){
    assert.ok(Comms.presentation({route}).includes(states[route].detail))
  }
  assert.ok(Comms.presentation({route:'<opaque>'}).includes(states.unknown.label));
  assert.doesNotMatch(Comms.presentation({route:'<opaque>'}),/opaque|已保存|已签收/)
});

test('delivery is a bounded preparation label independent of per-message receipt and route',()=>{
  const node={append(){}};
  const {presentation}=vm.runInNewContext(script+['bindings','comms'].map(source).join('\n')+'\nComms',{
    $:()=>node,document:{createElement:()=>node},Option:class{},esc:String,stamp:()=> '12:34'
  });
  const packet={mode:'prefetch',batch_size:4,truncated:true};
  const item={delivery:packet,route:'codex_queued',notice_at:at,read_at:null};
  const prepared=presentation(item);
  assert.match(prepared,/上下文预取.*合并 4 条.*已截断.*未签收.*Codex 已排队/);
  assert.doesNotMatch(prepared,/已签收|已回复/);
  const received=presentation({...item,read_at:at},true);
  assert.match(received,/已签收 12:34.*已回复/);
  assert.doesNotMatch(received,/等待接收/);
  assert.match(presentation({...item,parent:'parent',read_at:at}),/已签收/);
  assert.doesNotMatch(presentation({...item,route:'read'}),/已签收/);
  assert.doesNotMatch(presentation({...item,route:'silent'}),/合并|预取|签收/);
  for(const delivery of [undefined,null,{...packet,mode:'<i>'},{...packet,batch_size:0},
    {...packet,batch_size:17},{...packet,batch_size:2.5},{...packet,truncated:'true'}]){
    const legacy=presentation({...item,delivery});
    assert.doesNotMatch(legacy,/delivery-meta|预取|已签收/);
    assert.ok(legacy.includes(states.codex_queued.label))
  }
});
