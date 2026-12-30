'use strict';
// node tests/ui/gravity.cjs [--shots] [--case=escalation|delivery|coord|collab|tasks|workload|usage|daemon|focus|denseFocus|keyboard|touch|labels|touchLabels|proximity|signals|wake|kinds|stats|navigation|mobile|mobilePair|reduced|initial|empty|switch|fallback|layout|density] [--short|--wide-mobile]
// Real HTML, CSS, JS and SSE. Only the API is a deterministic in-memory fixture.
// No HIAI process, user profile, persistent browser, credentials or model required.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const os = require('node:os');
const crypto = require('node:crypto');
const { once } = require('node:events');
const { chromium } = require('playwright-core');
const usageSample = require('./usage-fixture.cjs');
const workloadSample = require('./workload-fixture.cjs');
const taskFixture = require('./task-fixture.cjs');
const collabFixture = require('./collab-fixture.cjs');
const deliveryFixture = require('./delivery-fixture.cjs');
const outcomes=deliveryFixture.states;
const ui = path.resolve(__dirname, '../../ui');
const shots = process.argv.includes('--shots');
const shotDir=process.env.HIAI_QA_SHOTS||path.join(__dirname,'../../target/ui-shots');
if(shots)fs.mkdirSync(shotDir,{recursive:true});
const mode = process.argv.find(x=>x.startsWith('--case='))?.slice(7);
const ids = { a:'qa-aurora', b:'qa-borealis', c:'qa-draft', d:'qa-empty', e:'qa-missing' };
const { a, b, c, d, e } = ids;
const byId = x => '#projectRows .select-project[data-id="'+x+'"]';
const cloud = x => '#spaceNodes [data-cloud-id="'+x+'"]:not([data-cloud-role],[data-cloud-hit])';
const role = (p,r) => '#spaceNodes [data-project-id="'+p+'"][data-cloud-role="'+r+'"]';
const nav = x => 'nav [data-tab="'+x+'"]';
const longName = '跨端交付与验收协作实验室';
const lead = ['lead','项目负责人','codex'];
const dev = ['dev','开发工程师','codex'];
const review = ['review','独立审查员','agy-cli'];
const member = ([role,title,harness],i) => ({
    role,title,harness,mode:'managed',provision:'managed',phase:'ready',instructions:'夹具职责 '+title,
    address:harness+':00000000-0000-4000-8000-'+String(i+1).padStart(12,'0'),verified_ms:Date.now()-25000
});
const fixtureMembers = [lead, dev, review].map(member);
const msgBody = '仅限对话区中的测试内容 <strong data-nonmarkup>文本</strong>';
const spec = members=>['version = 1','[team]','name = "离线测试"',...members.map(m=>
  '[[members]]\nrole = "' +m.role+ '"\ntitle = "' +m.title+ '"\nharness = "'+m.harness+'"\ninstructions = "通信验收"')].join('\n');
const types={'.html':'text/html','.js':'text/javascript','.css':'text/css','.svg':'image/svg+xml','.png':'image/png','.woff2':'font/woff2'};
function fixture(scenario) {
  const initial=scenario==='initial';
  const started=Date.now(), secret=crypto.randomBytes(24).toString('hex');
  const projects=[], states=new Map(), streams=new Set(), actions=[], requests=[], faults=[];
  const daemonReplies=[];
  const catalog={initial:initial?a:null,global_installed:true,version:'0.8.0-qa',picker:false,projects,
    presets:{development:{members:fixtureMembers},writing:{members:[['editor','主编','codex'],['writer','撰稿人','agy-cli']].map(member)}}};
  function insert(id,name,state,input){
    const members=input.map(m=>({...m,phase:state==='ready'?'ready':'idle'}));
    const team={name:name+'组',members,state,revision:state==='ready'?'rev-'+id:null,can_replace:state==='ready',native_count:0,offline:0};
    const row={id,name,team_name:team.name,state,path:'Q:\\测试夹具\\'+name,members:members.length,
      codex:members.filter(m=>m.harness==='codex').length, agy:members.filter(m=>m.harness==='agy-cli').length,
      registered:true, busy:false, native_count:0, offline:0, codex_route:'global', agy_route:'global'};
    projects.push(row);
    const snap={project_id:id,version:catalog.version,project:name,busy:false,team,template:spec(fixtureMembers),
      writing_template:spec(catalog.presets.writing.members),config:state==='empty'?null:spec(members),messages:[],
      events:[{time:started-1300,kind:'ready',text:'团队已经连接',role:null},{time:started-5100,kind:'verified',text:'登记完成',role:members[0]?.role||null}]};
    states.set(id,{snap,generation:'gen-'+id,traffic:[]});
  }
  insert(a,'极光', 'ready',fixtureMembers);
  const membersB=scenario==='proximity'?[dev,review,lead]:[lead,dev,review];
  insert(b,longName,'ready',[...membersB, ['ux','产品与交互设计','agy-cli'],['qa','测试','codex']].map(member));
  insert(c,'待办组','draft',fixtureMembers);
  insert(d,'新目录','empty',[]);
  insert(e,'已失效目录','unavailable',[]);
  if(scenario==='collab'){
    states.get(a).collab=collabFixture(a);
    states.get(b).collab=collabFixture(b,true);
    const snap=states.get(a).snap;
    snap.team.members.find(m=>m.role==='dev').declaration={skills:['File Skill','导出预览'],capacity:6};
    snap.config=snap.config.replace('role = "dev"','role = "dev"\nskills = ["File Skill","导出预览"]\ncapacity = 6')
  }
  if(scenario==='tasks'||scenario==='collab'||scenario==='coord'){
    states.get(a).desk=taskFixture(a);
    states.get(b).desk=taskFixture(b,true)
  }
  if(scenario==='coord'){
    const coordFixture=require('./coord-fixture.cjs');
    for(const id of [a,b])states.get(id).coord=coordFixture(id,states.get(id).desk)
  }
  if(scenario==='workload'){
    for(const [id,name] of [['limited','春山'],['broken','远航'],['local','未登记样本']])insert(id,name,'ready',fixtureMembers);
    projects.find(p=>p.id==='local').registered=false;
    states.get(b).variant='noLead';
    states.get('limited').variant='partial';
    states.get('broken').invalidUsage=true
  }
  const submitted=new Map();
  function nativePhase(role,phase,lifecycle){
    const {team}=states.get(a).snap;
    const m=team.members.find(member=>member.role===role);
    Object.assign(m,{phase,lifecycle,mode:'native',native_host:'codex',provision:'existing',binding_token:'token-'+role,
      bound_ms:started-5000,error:phase==='offline'?'无法确认项目归属':null});
    const counts={native_count:team.members.filter(m=>m.mode==='native').length};
    for(const p of ['sleeping','offline','ready'])counts[p]=team.members.filter(m=>m.phase===p).length;
    Object.assign(team,counts);Object.assign(projects.find(p=>p.id===a),counts)
  }
  if(scenario==='wake'||scenario==='kinds'){
    nativePhase('lead','sleeping','ended');
    nativePhase('dev','ready','idle')
  }
  if(scenario==='stats'||scenario==='usage'||scenario==='workload'){
    const metrics={messages:10,silent:3,requests:4,completed:3,failed:1,pending:1,unknown:2,preflight_failed:2,
      model_calls:7,reported_calls:2,input_tokens:12650,output_tokens:1730,reported_tokens:1,cached_tokens:920,
      reasoning_tokens:null,native_notifications:5,wakes:1,reported_cached:1,reported_reasoning:0,
      by_purpose:{message:2,handshake:1,desktop:1}};
    const unreported={...metrics,messages:6,silent:3,requests:2,completed:2,failed:0,unknown:2,
      model_calls:null,reported_calls:0,input_tokens:null,output_tokens:null,reported_tokens:0,cached_tokens:null,
      reported_cached:0,by_purpose:{message:0,handshake:1,desktop:1}};
    const counts={task:4,question:1,alert:1,info:1,progress:1,ack:1,result:1};
    states.get(a).stats={version:1,project_id:a,since_ms:started,totals:metrics,by_kind:counts,roles:[
      {role:'lead',title:'项目负责人',...unreported},
      {role:'review',title:'独立审查员',...metrics,messages:4,silent:0,requests:2,completed:1,pending:0,unknown:0,
        native_notifications:0,wakes:0,preflight_failed:0,by_purpose:{message:2,handshake:0,desktop:0}}
    ]};
    states.get(b).stats={version:1,project_id:b,since_ms:started,totals:{...unreported,messages:6},roles:[],
      by_kind:{...counts,task:0}};
    states.get(c).stats={version:1,project_id:c,since_ms:null,totals:{},roles:[],by_kind:{}};
    states.get(d).stats={version:1,project_id:d,since_ms:started,totals:{messages:1,silent:1,requests:0,model_calls:0},roles:[],
      by_kind:{task:0,question:0,alert:0,info:1,progress:0,ack:0,result:0}}
  }
  function append(id,from,to,body,opts={}){
    const s=states.get(id), seq=(s.traffic.at(-1)?.seq||100)+1, ts=opts.ts||Date.now();
    const route=opts.route||'answered';
    const mid=id+'-m'+seq;
    s.traffic.push({seq,ts,from,to,route,reply:!!opts.parent});
    s.snap.messages.push({id:mid,time:ts,from,to,body,route,parent:opts.parent||null,error:null,read_at:null,
      kind:opts.kind,silent:opts.silent});
    return {seq,mid};
  }
  const old=append(a,'operator','lead','历史问题',{ts:started-70000});
  append(a,'lead','operator',msgBody,{parent:old.mid,ts:started-65000});
  append(b,'operator','dev','另一个项目的内容',{ts:started-60000});
  append(b,'dev','operator','多成员反馈',{ts:started-55000,parent:b+'-m101'});
  if(scenario==='empty'){projects.length=0;states.clear()}
  if(['mobilePair','focus','touch','proximity'].includes(scenario)){projects.splice(2);for(const key of [c,d,e])states.delete(key)}
  let deferred,unblock;
  function hold(id,route='/api/state'){
    const waiting=new Promise(resolve=>{unblock=resolve});
    deferred={id,waiting,route};
    return unblock
  }
  const notify=()=>{for(const stream of streams)stream.write('data: update\n\n')};
  let origin;
  async function serve(req,res){
    const url=new URL(req.url,origin),route=url.pathname;
    const json=(v,status=200)=>{res.writeHead(status,{'Content-Type':'application/json; charset=utf-8'});res.end(JSON.stringify(v))};
    res.setHeader('Cache-Control','no-store');
    res.setHeader('Content-Security-Policy',"default-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'; connect-src 'self'; img-src 'self' data:");
    if(!route.startsWith('/api/')){
      if(route==='/favicon.ico'){res.writeHead(204);res.end();return}
      const asset=route==='/'?'index.html':route.slice(1),type=types[path.extname(asset)];
      assert.match(asset,/^[a-zA-Z0-9._-]+$/);
      assert.ok(type,'unexpected asset type '+asset);
      const f=path.join(ui,asset);
      assert.ok(fs.lstatSync(f).isFile(),'regular UI asset only');
      res.writeHead(200,{'Content-Type':type});res.end(asset==='delivery.js'?deliveryFixture.script:fs.readFileSync(f));return
    }
    assert.equal(req.headers.authorization,'Bearer '+secret,'unexpected authorization');
    const project=req.headers['x-hiai-project'],after=req.headers['x-hiai-after'],gen=req.headers['x-hiai-generation'];
    const s=states.get(project);
    let payload={};
    if(req.method==='POST'){
      assert.equal(req.headers.origin,origin);
      let body='';for await(const chunk of req)body+=chunk;
      payload=JSON.parse(body);actions.push({route,project,payload})
    }
    requests.push({route,project,after,gen});
    if(route==='/api/events'){
      res.writeHead(200,{'Content-Type':'text/event-stream'});streams.add(res);
      res.on('close',()=>streams.delete(res));res.write('data: ready\n\n');return
    }
    if(route==='/api/board-link')return json({url:'http://127.0.0.1:17472/#'+crypto.randomBytes(20).toString('hex')});
    if(route==='/api/projects')return json(catalog);
    if(route==='/api/daemon'){
      assert.equal(scenario,'daemon');
      assert.equal(req.method,'POST');
      assert.equal(project,undefined,'daemon must not inherit a project');
      assert.match(req.headers['content-type'],/^application\/json/);
      const reply=daemonReplies.shift();
      assert.ok(reply,'unexpected or duplicate daemon operation');
      assert.deepEqual(payload,{op:reply.op});
      if(deferred?.route===route){const wait=deferred.waiting;deferred=null;await wait}
      return json(reply.value)
    }
    if(route==='/api/project'){
      assert.ok(['create','attach','detach'].includes(payload.op),'unexpected project action '+payload.op);
      if(payload.op==='detach'){const row=projects.findIndex(x=>x.id===payload.id);assert.ok(row>=0);projects.splice(row,1);return json({})}
      const id='new-'+projects.length;
      insert(id,payload.name||'接入测试','draft',fixtureMembers);
      return json({id})
    }
    if(!s || s.snap.team.state==='unavailable')return json({error:'测试项目不可访问'},400);
    if(route==='/api/escalation'){
      assert.equal(req.method,'GET');
      assert.ok(project);
      const output={project_id:s.returnProject||project,escalation:s.escalation??null};
      if(deferred?.id===project&&deferred.route===route){const wait=deferred.waiting;deferred=null;await wait}
      return json(output)
    }
    if(route==='/api/tasks'||route==='/api/discuss'||route==='/api/capabilities'||route==='/api/coord'){
      const api=route==='/api/coord'?s.coord:route==='/api/tasks'?s.desk:s.collab;assert.ok(api);
      const output=api.handle(req.method,url,payload,s.collab);
      if(req.method==='POST'&&['rework','request','answer'].includes(payload.op)){
        output.notifications=[...output.notifications,...deliveryFixture.mixedNotices()]
      }
      if(deferred?.id===project&&deferred.route===route){const wait=deferred.waiting;deferred=null;await wait}
      return json(output)
    }
    if(route==='/api/usage'){
      assert.ok(['usage','workload'].includes(scenario));assert.equal(req.method,'GET');
      const range=req.headers['x-hiai-hours'];
      assert.ok([undefined,'24','168','720'].includes(range));
      if(scenario==='workload'){
        const data=workloadSample(range===undefined?null:Number(range),s.variant);
        if(s.waitUsage)await s.waitUsage;
        return json(s.invalidUsage?{version:0}:{...data,project_id:project})
      }
      const result=usageSample(range===undefined?null:Number(range),project===b?'solo':project===c?'empty':project===d?'unavailable':'mixed');
      if(deferred?.id===project&&deferred.route===route){const wait=deferred.waiting;deferred=null;await wait}
      return json(s.invalidUsage?{version:0}:result)
    }
    if(route==='/api/state'||route==='/api/stats'){
      if(deferred?.id===project&&deferred.route===route){const wait=deferred.waiting;deferred=null;await wait}
      if(route==='/api/state')return json(s.snap);
      assert.equal(req.method,'GET');assert.ok(s.stats,'unexpected stats request');return json(s.stats)
    }
    if(route==='/api/details'){
      const sessions=s.snap.team.members.filter(m=>m.mode==='native').map(m=>({
        role:m.role,host:m.native_host,address:m.address,lifecycle:m.lifecycle,
        eligible:m.phase==='ready',sleeping:m.phase==='sleeping',touched_ms:started,unread:0,silent_unread:m.role==='lead'?2:0
      }));
      return json({id:project,sessions,doctor:{project:s.snap.project,project_authorized:true,initialized:true,codex_route:'global',agy_route:'global'}})
    }
    if(route==='/api/traffic'){
      assert.ok((after===undefined)===(gen===undefined),'cursor/generation must travel together');
      const reset=after===undefined || gen!==s.generation;
      const visible=s.traffic.filter(m=>reset||m.seq>Number(after));
      const messages=reset?visible:visible.slice(0,scenario==='signals'?1:32);
      const updates=reset?[]:s.traffic.filter(m=>m.seq<=Number(after)).slice(-64).map(({seq,route})=>({seq,route}));
      const members=s.snap.team.members.map(({role,title,harness,phase,mode,lifecycle})=>({role,title,harness,phase,mode,lifecycle}));
      return json({project_id:project,state:s.snap.team.state,generation:s.generation,members,messages,updates,
        cursor:messages.at(-1)?.seq||s.traffic.at(-1)?.seq||0,more:messages.length<visible.length,reset})
    }
    if(route==='/api/action'){
      if(payload.action==='validate')return json({spec:s.snap.team});
      assert.ok(['send','relay'].includes(payload.action),'unexpected action '+payload.action);
      assert.equal(payload.revision,s.snap.team.revision,'stale or cross-project revision');
      assert.ok(payload.key&&payload.body);
      if(submitted.has(payload.key))return json({...submitted.get(payload.key),duplicate:true});
      const native=s.snap.team.members.find(m=>m.role===(payload.to||payload.role))?.mode==='native';
      const kind=payload.kind||'task';
      assert.ok(['task','question','alert','result','info','progress','ack'].includes(kind));
      assert.ok(!('notify' in payload)||kind==='result'&&payload.notify===true,'only results can request an active notification');
      if(payload.action==='relay')assert.ok(!('kind'in payload||'notify'in payload));
      const silent=['info','progress','ack','result'].includes(kind)&&!payload.notify;
      const routeName=silent?'silent':native?'waking':'team_replied';
      const m=append(project,'operator',payload.role,payload.body,{kind,silent,route:routeName});
      if(payload.action==='relay')append(project,payload.role,payload.to,'角色转交确认',native?{route:'wake_pending'}:{});
      const result={id:m.mid,native,kind,silent,route:routeName,...(payload.to&&native?{state:'forwarded',route:'wake_pending'}:{})};
      submitted.set(payload.key,result);return json(result)
    }
    throw Error('Unknown API path '+route)
  }
  const server=http.createServer((req,res)=>serve(req,res).catch(err=>{
    faults.push(err.message.split('\n')[0]);if(!res.headersSent)res.writeHead(500);res.end('{}')
  }));
  return {append,states,requests,actions,faults,notify,hold,nativePhase,
    health(){for(const stream of streams)stream.write('data: health\n\n')},
    disconnect(){for(const stream of streams)stream.end()},
    daemon(value,publish=true){catalog.daemon=value;if(publish)notify()},
    replyDaemon(op,value){daemonReplies.push({op,value})},
    addTeam(n){insert('qa-add-'+n,['','甲','乙','丙','数据分析','供应链协调','产品研究','交付保障','独立编辑'][n],'ready',fixtureMembers)},
    async start(){server.listen(0,'127.0.0.1');await once(server,'listening');origin='http://127.0.0.1:'+server.address().port;return {origin,url:origin+'/#'+secret}},
    async close(){unblock?.();for(const stream of streams)stream.end();server.closeAllConnections();await new Promise(resolve=>server.close(resolve))}
  }
}

function instrumentation(){
  const qa=window.__gravityQA={events:[],pulses:{},errors:[]};
  window.addEventListener('hiai:signal',({detail})=>{
    qa.events.push({...detail});
    if(Object.keys(detail).some(k=>['body','prompt','instructions','address'].includes(k)))qa.errors.push('signal contains private content')
  });
  const sample=el=>{const val=Number(el?.getAttribute('data-active-pulses'));if(el?.id && val>0)qa.pulses[el.id]=Math.max(qa.pulses[el.id]||0,val)};
  new MutationObserver(records=>{for(const r of records)sample(r.target)}).observe(document,{attributes:true,attributeFilter:['data-active-pulses'],subtree:true});
  document.addEventListener('securitypolicyviolation',e=>qa.errors.push('CSP violation: '+e.violatedDirective));
}
const frames=page=>page.evaluate(()=>new Promise(done=>requestAnimationFrame(()=>requestAnimationFrame(()=>done()))));
const click=(page,selector)=>page.locator(selector).click({timeout:4500});
const visible=(page,selector)=>page.locator(selector).first().waitFor({state:'visible',timeout:6000});
const hidden=(page,selector)=>page.locator(selector).waitFor({state:'hidden',timeout:5000});
const status=page=>page.evaluate(()=>window.__gravityQA);
const fresh=page=>page.evaluate(()=>{window.__gravityQA.pulses={}});
const observed=(page,id,seq,replay=false)=>page.waitForFunction(({id,seq,replay})=>
  window.__gravityQA.events.some(e=>e.projectId===id&&e.seq===seq&&!!e.replay===replay),{id,seq,replay},{timeout:5000});
async function expectCanvas(page,id){
  await visible(page,'#'+id);
  await page.waitForFunction(key=>{
    const el=document.getElementById(key);
    return el?.tagName==='CANVAS'&&el.width>1&&el.height>1&&el.clientWidth>100&&el.clientHeight>60
  },id,{timeout:3800})
  const info=await page.locator('#'+id).evaluate(node=>{
    const medium=node.dataset.renderer;
    const grains=node.parentElement.querySelector('canvas.grains');
    const gl=medium==='webgl'&&grains?.getContext('webgl');
    const debug=gl&&gl.getExtension('WEBGL_debug_renderer_info');
    const entry={medium,renderer:gl?(debug?gl.getParameter(debug.UNMASKED_RENDERER_WEBGL):gl.getParameter(gl.RENDERER)):null,
      ready:!!(medium==='canvas2d'?grains?.getContext('2d'):gl&&!gl.isContextLost())};
    window.__gravityQA.backends??={};window.__gravityQA.backends[node.id]=entry;
    return entry
  });
  assert.ok(info.ready,'missing or lost particle canvas '+id)
}
async function overflow(page,title){
  await frames(page);
  const o=await page.evaluate(()=>Math.max(document.documentElement.scrollWidth,document.body.scrollWidth)-innerWidth);
  assert.ok(o<=2,title+' page overflow '+o+'px')
}
async function geometry(page,width,height=width<600?844:900){
  await page.setViewportSize({width,height});
  await frames(page);await frames(page);
  return await page.evaluate(()=>{
    const issues=[];
    const labels=Array.from(document.querySelectorAll('#spaceNodes [data-cloud-id]:not([data-cloud-hit]) strong'));
    const reserved=Array.from(document.querySelectorAll('#spaceCore,#spaceStats,#spaceNotice,.space-title h1,#spaceTools,#spaceZoom,#spaceTraffic,#spacePager'));
    for(const title of labels){
      const a=title.getBoundingClientRect();
      if(a.width===0||a.height===0)continue;
      for(const other of [...reserved,...labels]){
        if(title===other)continue;
        const b=other.getBoundingClientRect(),dx=Math.min(a.right,b.right)-Math.max(a.left,b.left),dy=Math.min(a.bottom,b.bottom)-Math.max(a.top,b.top);
        if(dx>2&&dy>2)issues.push([innerWidth,title.textContent,other.id||other.textContent,Math.round(Math.max(a.left,b.left)),Math.round(Math.max(a.top,b.top)),Math.ceil(dx),Math.ceil(dy)])
      }
    }
    for(const node of document.querySelectorAll('#spaceNodes button:not([data-cloud-hit])')){
      const dot=node.querySelector('.star-dot')||node.querySelector('strong')||node;
      const r=dot.getBoundingClientRect();
      if(!r.width||!r.height)continue;
      const x=Math.round(r.left+r.width/2),y=Math.round(r.top+r.height/2);
      const other=document.elementFromPoint(x,y);
      const hit=other?.closest('[data-cloud-hit]');
      const sameCloud=hit && node.dataset.cloudRole && [hit.dataset.cloudHit,hit.dataset.projectId].includes(node.dataset.projectId);
      if(!node.contains(other) && !sameCloud)issues.push([innerWidth,node.getAttribute('aria-label'),x,y,'blocked by',other?.closest('button,[id]')?.id||other?.closest('button')?.getAttribute('aria-label')||other?.className||'edge'])
    }
    for(const key of ['spaceReplay','spaceFold']){
      const el=document.getElementById(key);
      for(const child of el.childNodes)if(child.nodeType===3&&child.nodeValue.trim()){
        const r=document.createRange();r.selectNodeContents(child);
        if(r.getClientRects().length>1)issues.push([innerWidth,key,'wrapped'])
      }
    }
    return issues
  })
}
async function capture(page,name){
  if(shots)await page.screenshot({path:path.join(shotDir,'gravity07-'+name+'.png'),fullPage:true,animations:'disabled'})
}
async function trafficAfter(f,page,id,cb){
  const awaiting=page.waitForResponse(r=>r.url().endsWith('/api/traffic')&&r.request().headers()['x-hiai-project']===id,{timeout:5000});
  cb?.();f.notify();
  const resp=await awaiting;assert.equal(resp.status(),200);await resp.finished();await frames(page);
  return resp.json()
}
async function enterTeam(page,id,member){
  const touch=await page.evaluate(()=>navigator.maxTouchPoints>0);
  if(touch){
    if(await page.locator('#spaceStage').getAttribute('data-focus')!==id){
      await page.locator(cloud(id)).tap();
      await focusState(page,id);
    }
    await page.locator(member?role(id,member):cloud(id)).tap()
  }else{
    if(member){await page.locator(cloud(id)).hover();await focusState(page,id)}
    await click(page,member?role(id,member):cloud(id))
  }
  await visible(page,'#teamView');
  await expectCanvas(page,'teamCanvas');
  if(member)await page.waitForFunction(name=>document.getElementById('toMeta')?.textContent.includes('@'+name),member)
}

// No force-clicks and no synthetic focus-state edits. Opacity may be inherited
// from a parent, and an opacity:0 element can still be a valid pointer target.
async function focusState(page,expected){
  const check=expected=>{
    const stage=document.getElementById('spaceStage');
    const all=Array.from(document.querySelectorAll('#spaceNodes [data-cloud-role]'));
    const painted=el=>el&&el.checkVisibility({checkOpacity:true,checkVisibilityCSS:true})&&
      el.getBoundingClientRect().width>0&&el.getBoundingClientRect().height>0;
    const hidden=el=>!painted(el)||Number(getComputedStyle(el).opacity)<.02;
    if(!stage||stage.dataset.focus!==expected||!all.length)return false;
    let matched=0;
    for(const node of all){
      const active=!!expected&&expected===node.dataset.projectId;
      const text=node.querySelector('span'),dot=node.querySelector('.star-dot');
      if(!text||!dot||!node.getBoundingClientRect().width)return false;
      if(active){
        matched++;
        if(!node.title.includes('@'+node.dataset.cloudRole)||!node.getAttribute('aria-label')?.includes('@'+node.dataset.cloudRole)||node.tabIndex<0||node.getAttribute('aria-hidden')==='true')return false;
        if(!painted(text)||Number(getComputedStyle(text).opacity)<.65)return false;
      }else{
        if(node.hasAttribute('title')||node.hasAttribute('aria-label')||node.tabIndex>=0||node.getAttribute('aria-hidden')!=='true')return false;
        if(!hidden(text))return false;
        for(const part of ['::before','::after']){
          const ring=getComputedStyle(dot,part);
          if(!hidden(dot)&&ring.content!=='none'&&ring.visibility!=='hidden'&&ring.display!=='none'&&Number(ring.opacity)>.02)return false;
        }
      }
    }
    return !expected||matched>0
  };
  try{await page.waitForFunction(check,expected,{timeout:3800})}
  catch(e){
    const rows=await page.evaluate(()=>({
      actual:document.querySelector('#spaceStage').dataset.focus,
      members:[...document.querySelectorAll('#spaceNodes [data-cloud-role]')].map(btn=>{
        const text=btn.querySelector('span'),dot=btn.querySelector('.star-dot');
        return [btn.dataset.projectId,btn.dataset.cloudRole,getComputedStyle(btn).opacity,
            text&&getComputedStyle(text).opacity,dot&&getComputedStyle(dot,'::after').opacity,btn.offsetWidth]
      })
    }));
    throw Error('Incorrect visibility or focused project. Expected '+JSON.stringify(expected)+' got '+JSON.stringify(rows))
  }
  if(!expected)assert.doesNotMatch(await page.locator('#spaceFeed').innerText(),/@[^\s]+/,'unfocused feed shows a role')
}

// An exposed hit area inside the cloud, avoiding any role or label above it.
async function cloudPoint(page,id){
  const point=await page.evaluate(id=>{
    const hit=[...document.querySelectorAll('#spaceNodes [data-cloud-hit]')].find(node=>
      node.dataset.cloudHit===id||node.dataset.projectId===id);
    if(!hit)return null;
    const b=hit.getBoundingClientRect();
    for(const dx of [.5,.4,.6,.25,.75])for(const dy of [.5,.4,.6,.3,.7]){
      const x=b.left+b.width*dx,y=b.top+b.height*dy;
      if(hit.contains(document.elementFromPoint(x,y)))return {x,y}
    }
  },id);
  assert.ok(point,'cloud has no clickable surface for '+id);
  return point
}

async function distances(page,f,id,detail=false){
  const roles=f.states.get(id).snap.team.members.map(m=>m.role);
  const v=await page.evaluate(({detail,id,roles})=>{
    const centre=el=>{const box=el.getBoundingClientRect();return [box.left+box.width/2,box.top+box.height/2]};
    const coreEl=document.getElementById(detail?'teamCore':'spaceCore'),core=centre(coreEl);
    const list=Array.from(document.querySelectorAll(detail?'#cards [data-idx]':'#spaceNodes [data-cloud-role]'))
      .filter(node=>detail||node.dataset.projectId===id);
    const points=Object.fromEntries(list.map(n=>{
      const dot=n.querySelector('.star-dot');
      return [detail?roles[Number(n.dataset.idx)]:n.dataset.cloudRole,centre(dot?.offsetWidth?dot:n)]
    }));
    const range=([x,y],[u,v])=>Math.round(Math.hypot(x-u,y-v)*100)/100;
    const d=Object.fromEntries(Object.entries(points).map(([role,p])=>[role,range(p,core)]));
    const avg=i=>Object.values(points).reduce((s,p)=>s+p[i],0)/list.length;
    return {d,center:range([avg(0),avg(1)],core),pair:range(points.dev,points.review),
      clearance:coreEl.getBoundingClientRect().width/2+17}
  },{detail,id,roles});
  assert.equal(Object.keys(v.d).length,roles.length);
  assert.ok(Object.values(v.d).every(d=>d>v.clearance),
    (detail?'team':'space')+' a member covers the core: '+JSON.stringify(v));
  return v
}

const pressed=(p,s)=>p.locator(s).getAttribute('aria-pressed');

async function labelTargets(page,f,touch){
  await openSpace(page);
  await page.evaluate(()=>{
    window.qaLabelTrace=[];
    for(const evt of ['pointerdown','pointerup','mousedown','click'])document.addEventListener(evt,e=>{
      const btn=e.target.closest('button'),at=document.elementFromPoint(e.clientX,e.clientY)?.closest('button');
      const id=b=>b?.dataset.cloudRole||b?.dataset.cloudId||b?.dataset.cloudHit||b?.id||'other';
      if(evt==='pointerdown')window.qaLabelHit=btn?.querySelector('span');
      const text=window.qaLabelHit,box=text?.getBoundingClientRect();
      window.qaLabelTrace.push([evt,Math.round(e.clientX),Math.round(e.clientY),id(btn),id(at),document.querySelector('#spaceStage').dataset.focus,
        box&&[Math.round(box.x+box.width/2),Math.round(box.y+box.height/2),getComputedStyle(text).top]])
    },true)
  });
  const problems=[];
  let checks=0,clicks=0;
  for(let n=3;n<=8;n++){
    if(n>3){
      f.addTeam(n);f.notify();
      await page.waitForFunction(n=>Number(document.querySelector('#spaceStats b')?.innerText)===n,n)
    }
    const id=b;
    if(!touch)await page.setViewportSize(n%2?{width:1440,height:900}:{width:1280,height:660});
    await page.waitForTimeout(1250);
    const labels=page.locator(cloud(id));
    if(touch)await labels.tap();else await labels.hover();
    await focusState(page,id);
    const hits=await page.evaluate(id=>[...document.querySelectorAll('#spaceNodes [data-cloud-role]')]
      .filter(el=>el.dataset.projectId===id)
      .map(el=>{
        const text=el.querySelector('span'),box=text.getBoundingClientRect();
        const x=Math.round(box.left+box.width/2),y=Math.round(box.top+box.height/2);
        const owner=document.elementFromPoint(x,y)?.closest('button');
        return {who:el.dataset.cloudRole,x,y,pe:getComputedStyle(text).pointerEvents,ok:owner===el,actual:owner?.getAttribute('aria-label')||owner?.dataset.cloudHit||'nothing'}
      }),id);
    checks+=hits.length;
    const target=hits.find(h=>h.who===['review','lead','ux','dev','qa','review'][n-3]);
    const bad=hits.filter(h=>!h.ok);
    const code=(touch?'touch-labels-':'desktop-labels-')+n;
    if(bad.length){
      problems.push({code,bad});
      await capture(page,code);
    }else if(n===4||n===8)await capture(page,code);
    // Use physical pointer/touch coordinates, not DOM click or force=true.
    if(target?.ok){
      if(touch)await page.touchscreen.tap(target.x,target.y);
      else await page.mouse.click(target.x,target.y);
      try{await visible(page,'#teamView')}
      catch(err){
        const trace=await page.evaluate(()=>window.qaLabelTrace.slice(-4));
        console.error('LABELS missed',JSON.stringify({code,target,trace}));
        throw err
      }
      assert.equal(await page.locator('#project').innerText(),longName,code);
      assert.equal(await page.locator('#recipient').textContent(),f.states.get(id).snap.team.members.find(m=>m.role===target.who).title,code);
      clicks++;
      if(touch)await page.locator('#teamCore').tap();else await click(page,'#teamCore');
      await openSpace(page)
    }else{
      if(touch)await page.touchscreen.tap(4,160);else await page.mouse.move(4,4);
      await focusState(page,'')
    }
  }
  console.log('LABELS',JSON.stringify({touch,checks,clicks,errors:problems.map(p=>[p.code,p.bad.length,p.bad[0]])}));
  assert.equal(problems.length,0,'member labels missed own targets');
  assert.equal(clicks,6)
}
async function openSpace(page){
  await visible(page,'#spaceView');await visible(page,'#spaceCore');
  for(const selector of ['#spaceCore','#teamCore']){
    const core=page.locator(selector);
    assert.equal(await core.textContent(),'');
    assert.equal(await core.locator('svg,i,b').count(),0);
    assert.ok((await core.getAttribute('aria-label')).includes('黑洞'));
  }
  await expectCanvas(page,'spaceCanvas');await visible(page,cloud(a));
  assert.equal(await pressed(page,nav('space')),'true');
  await hidden(page,'#teamView');
  await overflow(page,'space')
}
async function checkSignals(page,f){
  await openSpace(page);
  await visible(page,'#spaceFeed [data-replay]');
  const warm=await status(page);
  assert.deepEqual(warm.events,[],'history must not trigger live signals');
  assert.equal(warm.pulses.spaceCanvas||0,0,'phantom pulse before traffic');
  const first=f.requests.find(r=>r.route==='/api/traffic'&&r.project===a);
  assert.ok(first&&first.after===undefined&&first.gen===undefined,'initial request must omit cursor headers');
  assert.equal(f.requests.filter(r=>r.route==='/api/state').length,0,'space must not fetch bodies');
  await capture(page,'desktop-space');
  const msg=f.append(a,'operator','dev','新增内容不应出现在星图',{route:'team_queued'});
  const next=await trafficAfter(f,page,a);
  assert.equal(next.reset,false);
  await observed(page,a,msg.seq);
  await page.waitForFunction(()=>window.__gravityQA.pulses.spaceCanvas>0);
  const event=(await status(page)).events[0];
  assert.equal(event.from,'operator');assert.equal(event.to,'dev');
  assert.equal(f.requests.find(r=>r.route==='/api/traffic'&&r.project===a&&r.after==='102')?.gen,'gen-'+a);
  const feed=await page.locator('#spaceFeed').innerText();
  assert.ok(!feed.includes('仅限对话区')&&!feed.includes('新增内容')&&!feed.includes('data-nonmarkup'));
  const record=page.locator('#spaceFeed [data-project-id="'+a+'"][data-replay="'+msg.seq+'"]');
  await record.focus();
  for(const route of ['retry_pending','push_failed','delivery_unknown','untrusted-example','read']){
    const {label}=outcomes[route]||outcomes.unknown;
    const pageData=await trafficAfter(f,page,a,()=>{f.states.get(a).traffic.at(-1).route=route});
    assert.equal(pageData.messages.length,0);
    assert.equal(await record.locator('span').textContent(),label);
    assert.ok((await record.getAttribute('aria-label')).includes(label));
    assert.ok(await record.evaluate(el=>el===document.activeElement),'receipt replaced the focused row')
  }
  assert.equal((await status(page)).events.length,1,'receipt update replayed an existing ID');
  f.states.get(a).traffic.at(-1).route='replied';
  const other=f.append(b,'dev','review','不同项目同序号');
  const second=f.append(a,'dev','operator','第一条回复',{parent:msg.mid});
  const third=f.append(a,'lead','review','第二条转交');
  assert.equal(msg.seq,other.seq);
  f.notify();
  await Promise.all([observed(page,b,other.seq),observed(page,a,second.seq),observed(page,a,third.seq)]);
  const live=(await status(page)).events.filter(s=>!s.replay);
  assert.equal(live.length,4,'unexpected duplicate or missing pages');
  assert.equal(new Set(live.map(s=>s.projectId+':'+s.seq)).size,4);
  assert.equal(await record.locator('span').textContent(),'已回复');
  await page.locator('#spaceFeed [data-replay]').first().click();
  await page.waitForFunction(()=>window.__gravityQA.events.some(ev=>ev.replay));
  const replay=(await status(page)).events.filter(s=>s.replay);
  assert.equal(replay.length,1,'only one manually selected record should replay');
  assert.ok(live.some(ev=>ev.projectId===replay[0].projectId&&ev.seq===replay[0].seq));
  const reset=await trafficAfter(f,page,a,()=>{
    f.states.get(a).generation='gen-new';
    f.append(a,'operator','dev','配置变更后重建基线')
  });
  assert.equal(reset.reset,true);
  assert.equal((await status(page)).events.length,5,'reset must refresh baseline silently');
  await click(page,'#spacePause');assert.equal(await pressed(page,'#spacePause'),'true');
  await click(page,'#spacePause');assert.equal(await pressed(page,'#spacePause'),'false');
  await click(page,'#spaceReset');
  await enterTeam(page,a,'dev');
  await fresh(page);
  const teamMsg=f.append(a,'dev','operator','成员消息触发');
  f.notify();
  await observed(page,a,teamMsg.seq);
  await page.waitForFunction(()=>window.__gravityQA.pulses.teamCanvas>0);
  await page.getByText('成员消息触发',{exact:true}).waitFor();
  await click(page,nav('space'));await openSpace(page);
  await frames(page);
  assert.equal((await status(page)).events.length,6,'tab change caused a duplicate animation');
}

async function libraryActions(page){
  await click(page,nav('library'));await visible(page,'#library');
  await overflow(page,'project library');
  await page.locator('#searchProject').fill('极光');
  assert.equal(await page.locator('#projectRows [data-id]').count(),1);
  await page.locator('#searchProject').fill('');
  await click(page,'[data-scope=ready]');
  assert.equal(await page.locator('#projectRows [data-id]').count(),2);
  await click(page,'[data-scope=all]');
  assert.ok(await page.locator('[data-open="'+e+'"]').isDisabled());
  await click(page,'#newProject');await visible(page,'#projectDialog');
  await page.locator('#projectName').fill('仅限测试');
  await page.locator('#projectPath').fill('Q:\\离线');
  assert.ok((await page.locator('#targetPreview').innerText()).includes('仅限测试'));
  assert.equal(await page.locator('#newModeRows [data-slot]').count(),3);
  const desktop='#newModeRows [data-slot="0"] [data-provision="desktop"]';
  await click(page,desktop);assert.equal(await pressed(page,desktop),'true');
  await click(page,'#cancelProject');
  await click(page,'#attachProject');await hidden(page,'#projectNameBox');await click(page,'#cancelProject');
  await click(page,byId(a));await click(page,'#inspector [data-cmd=details]');
  await visible(page,'#diagnosis .diag-grid');await click(page,'#diagnostics button[aria-label="关闭"]');
  await click(page,'#inspector [data-cmd=detach]');await visible(page,'#confirm');await click(page,'#cancel');
  await click(page,byId(c));await click(page,'#inspector [data-cmd=start]');await visible(page,'#confirm');await click(page,'#cancel');
  await click(page,'#switchProject');await visible(page,'#library');
}

async function teamActions(page,f){
  await visible(page,'#teamView');await overflow(page,'team');
  await visible(page,'#messages .bubble');
  await page.locator('#input').fill('甲团队未发送草稿');
  await click(page,'#cards [data-idx="1"]');
  await page.waitForFunction(()=>document.getElementById('toMeta').textContent.includes('@dev'));
  assert.equal(await page.locator('#input').inputValue(),'');
  await click(page,'#cards [data-idx="0"]');
  assert.equal(await page.locator('#input').inputValue(),'甲团队未发送草稿');
  assert.equal(await page.locator('[data-nonmarkup]').count(),0);
  assert.ok((await page.locator('#messages').innerText()).includes(msgBody));
  await click(page,'[data-mode=list]');assert.equal(await pressed(page,'[data-mode=list]'),'true');
  await click(page,'[data-mode=graph]');await expectCanvas(page,'teamCanvas');
  await click(page,'#details');await visible(page,'#profile');
  await click(page,'#replace');await visible(page,'#confirm');await click(page,'#cancel');
  await click(page,'#assignNative');await visible(page,'#bindingDialog');await click(page,'#cancelBinding');
  await click(page,'#edit');await visible(page,'#editor');
  assert.equal(await page.locator('#members .edit-member').count(),3);
  await click(page,'#source');assert.ok((await page.locator('#toml').inputValue()).includes('[[members]]'));
  await click(page,'#validate');await page.locator('#validation').getByText(/校验通过/).waitFor();
  await click(page,'#editor button[aria-label="关闭"]');
  for(const control of ['#up','#down']){await click(page,control);await visible(page,'#confirm');await click(page,'#cancel')}
  await click(page,'#showLogs');await visible(page,'#history .record');
  assert.ok((await page.locator('#history').innerText()).includes('团队已经连接'));
  await click(page,'[data-filter=messages]');
  assert.ok((await page.locator('#history .record').first().innerText()).includes(msgBody));
  await click(page,nav('team'));await capture(page,'desktop-team');
  await page.locator('#input').fill('直接发送测试');
  await click(page,'#send');await page.getByText('直接发送测试',{exact:true}).waitFor();
  await page.locator('#relay').selectOption('review');await page.locator('#input').fill('转交测试');
  await click(page,'#send');await page.getByText('转交测试',{exact:true}).waitFor();
  assert.deepEqual(f.actions.filter(m=>m.route==='/api/action'&&m.payload.action!=='validate')
    .map(m=>[m.project,m.payload.action,m.payload.role,m.payload.to]),[[a,'send','lead',undefined],[a,'relay','lead','review']]);
  await page.locator('#input').fill('甲团队留存输入');
  await click(page,nav('space'));await enterTeam(page,b,'dev');
  assert.equal(await page.locator('#cards [data-idx]').count(),5);
  assert.ok(!(await page.locator('#messages').innerText()).includes(msgBody));
  assert.equal(await page.locator('#input').inputValue(),'');
  await click(page,'#teamCore');await openSpace(page);await enterTeam(page,a);
  assert.equal(await page.locator('#input').inputValue(),'甲团队留存输入');
}

async function checkWake(page,f){
  const leadButton='#cards [data-idx="0"]',devButton='#cards [data-idx="1"]';
  const box=page.locator('#input'),send=page.locator('#send'),relay=page.locator('#relay');
  const textIs=(selector,content)=>page.waitForFunction(([s,c])=>document.querySelector(s)?.textContent===c,[selector,content]);
  const s=f.states.get(a),initialAddress=s.snap.team.members[0].address;
  await openSpace(page);
  await click(page,nav('library'));
  await click(page,byId(a));
  await textIs(byId(a)+' .project-phase','1 位休眠');
  assert.match(await page.locator('#inspector').innerText(),/已就绪 2 · 休眠 1 · 离线 0/);
  await click(page,'#inspector [data-cmd=details]');
  await textIs('.diag-peer b','休眠');
  assert.match(await page.locator('.diag-peer').first().innerText(),/0 未读 · 2 静默未读/);
  assert.doesNotMatch(await page.locator('.diag-peer').last().innerText(),/静默未读/);
  await page.keyboard.press('Escape');
  await click(page,'[data-open="'+a+'"]');
  await visible(page,'#teamView');
  await textIs('#readyCount','已就绪 2');
  await textIs('#idleCount','休眠 1');
  assert.equal(await page.locator('#memberCount').innerText(),'3');
  assert.match(await page.locator(leadButton).getAttribute('aria-label'),/休眠.*尝试唤醒/);
  assert.match(await page.locator('#toMeta').innerText(),/原会话 · 休眠/);
  assert.doesNotMatch(await page.locator('#up').innerText(),/选择已有会话/);
  assert.ok(await box.isEnabled());
  await click(page,'#assignNative');
  await page.locator('.session-text small').filter({hasText:'休眠'}).waitFor();
  assert.equal(await page.locator('input[name=existing-session]:checked').inputValue(),initialAddress);
  await page.keyboard.press('Escape');
  await click(page,'[data-mode=list]');
  await textIs(leadButton+' .member-state','休眠');
  await textIs(devButton+' .member-state','空闲');
  await box.fill('等待中的草稿');
  await trafficAfter(f,page,a,()=>f.nativePhase('lead','ready','active'));
  await textIs(leadButton+' .member-state','工作中');
  await textIs('#readyCount','已就绪 3');
  await click(page,'[data-mode=graph]');
  assert.match(await page.locator(leadButton).getAttribute('aria-label'),/工作中/);
  await trafficAfter(f,page,a,()=>f.nativePhase('lead','ready','idle'));
  assert.match(await page.locator(leadButton).getAttribute('aria-label'),/空闲/);
  await trafficAfter(f,page,a,()=>f.nativePhase('lead','sleeping','ended'));
  assert.equal(await box.inputValue(),'等待中的草稿');
  assert.equal(f.actions.length,0,'status changes may not send anything');
  // Lose this one reply *after* the fixture records the request. A manual
  // retry must reuse the same key, without replaying any status update.
  await page.evaluate(()=>{
    const saved=window.fetch;
    window.fetch=async(...args)=>{
      const res=await saved(...args);
      if(args[0]==='/api/action'){window.fetch=saved;throw Error('测试回执丢失')}
      return res
    }
  });
  await click(page,'#send');await textIs('#alert','测试回执丢失');
  await click(page,'#send');await textIs('#toast','这条请求已提交，没有重复发送');
  assert.equal(f.actions[0].payload.key,f.actions[1].payload.key);
  assert.equal(s.snap.messages.filter(m=>m.body==='等待中的草稿').length,1);
  await textIs('#messages .bubble:last-child .native-status',outcomes.waking.label);
  const request=s.snap.messages.at(-1);
  for(const route of ['wake_queued','wake_pending','wake_deferred','retry_pending','push_failed','delivery_unknown','wake_attention','codex_resumed']){
    await trafficAfter(f,page,a,()=>{request.route=route});
    const node=page.locator('#messages .bubble:last-child .native-status');
    assert.ok((await node.innerText()).includes(outcomes[route].label),route);
    assert.equal(await node.getAttribute('title'),outcomes[route].detail)
  }
  await trafficAfter(f,page,a,()=>{request.read_at=Date.now();f.nativePhase('lead','ready','active')});
  await textIs('#messages .bubble:last-child .native-status','已签收');
  assert.equal((await status(page)).events.length,1,'phase or receipt update replayed a signal');
  await trafficAfter(f,page,a,()=>f.append(a,'lead','operator','收到',{parent:request.id}));
  assert.equal(await page.locator('#messages .native-status').last().textContent(),'已回复');
  assert.equal(s.snap.team.members[0].address,initialAddress);
  await click(page,devButton);
  await trafficAfter(f,page,a,()=>f.nativePhase('lead','sleeping','ended'));
  await relay.selectOption('lead');await box.fill('转交休眠的负责人');
  assert.match(await page.locator('#hint').innerText(),/唤醒/);
  await trafficAfter(f,page,a,()=>f.nativePhase('lead','offline','ended'));
  assert.equal(await relay.inputValue(),'lead','offline relay must not switch to direct mode');
  assert.ok(await send.isDisabled());
  await box.press('Enter');
  assert.equal(f.actions.length,2);
  await click(page,leadButton);
  await click(page,devButton);
  assert.equal(await relay.inputValue(),'lead','a relay draft must retain its recipient');
  assert.equal(await box.inputValue(),'转交休眠的负责人');
  assert.ok(await send.isDisabled());
  await trafficAfter(f,page,a,()=>f.nativePhase('lead','sleeping','ended'));
  await click(page,'#send');await textIs('#toast',outcomes.wake_pending.label+' · '+outcomes.wake_pending.detail);
  assert.equal(f.actions.at(-1).payload.to,'lead');
  assert.equal(f.actions.at(-1).payload.action,'relay');
  await trafficAfter(f,page,a,()=>f.nativePhase('lead','offline','ended'));
  await click(page,leadButton);
  assert.ok(await box.isDisabled()&&await send.isDisabled());
  assert.ok(await page.locator('#assignNative').isEnabled());
  await trafficAfter(f,page,a,()=>f.nativePhase('dev','sleeping','ended'));
  await textIs('#idleCount','休眠 1 · 未就绪 1');
  await page.setViewportSize({width:390,height:844});await overflow(page,'mobile sleep counts');
  assert.equal(f.actions.length,3);
}

async function checkKinds(page,f){
  const box=page.locator('#input'),kind=page.locator('#messageKind'),notify=page.locator('#notifyResult');
  const relay=page.locator('#relay'),send=page.locator('#send'),s=f.states.get(a);
  const latest=()=>f.actions.at(-1).payload;
  const sent=()=>page.waitForFunction(()=>!document.querySelector('#input').value&&!document.querySelector('#relay').disabled);
  const loseResponse=()=>page.evaluate(()=>{
    const original=window.fetch;
    window.fetch=async(...args)=>{
      const response=await original(...args);
      if(args[0]==='/api/action'){window.fetch=original;throw Error('测试未收到回执')}
      return response
    }
  });
  await openSpace(page);await enterTeam(page,a,'lead');
  assert.equal(await kind.inputValue(),'task');
  await kind.selectOption('info');
  assert.ok(await send.locator('span').isVisible());
  assert.match(await page.locator('#hint').innerText(),/不唤醒/);
  await box.fill('键盘静默知会');
  await box.press('Shift+Enter');assert.equal(f.actions.length,0);
  await box.press('Enter');await sent();
  assert.equal(latest().kind,'info');assert.ok(!('notify' in latest()));
  const receipt=s.snap.messages.at(-1),seq=s.traffic.at(-1).seq;
  assert.equal(receipt.route,'silent');
  await trafficAfter(f,page,a);await observed(page,a,seq);
  assert.equal((await status(page)).events.length,1,'silent message must produce exactly one light');
  const last=page.locator('#messages .bubble').last();
  assert.match(await last.innerText(),/知会 · 静默/);
  assert.doesNotMatch(await last.innerText(),/等待|已签收|已回复|唤醒/);
  assert.equal(await page.locator('#messages .busy').count(),0);
  await trafficAfter(f,page,a,()=>{receipt.read_at=Date.now()});
  assert.match(await last.innerText(),/已签收/);
  assert.match(await last.innerText(),/静默/);
  assert.equal((await status(page)).events.length,1);
  await kind.selectOption('result');
  assert.ok(!await notify.isChecked());
  await box.fill('小结');
  await loseResponse();await send.click();await visible(page,'#alert');
  const first=latest();assert.equal(first.kind,'result');assert.ok(!('notify' in first));
  await send.click();await sent();assert.equal(latest().key,first.key);
  assert.equal(s.snap.messages.filter(m=>m.body==='小结').length,1);
  await box.fill('改为主动通知');await loseResponse();await send.click();await visible(page,'#alert');
  const passive=latest();
  await notify.check();assert.match(await page.locator('#hint').innerText(),/尝试唤醒/);
  await click(page,'#cards [data-idx="1"]');assert.equal(await kind.inputValue(),'task');
  await click(page,'#cards [data-idx="0"]');
  assert.equal(await kind.inputValue(),'result');assert.ok(await notify.isChecked());
  assert.equal(await box.inputValue(),'改为主动通知');
  await send.click();await sent();
  assert.notEqual(latest().key,passive.key);assert.equal(latest().notify,true);
  assert.ok(!await notify.isChecked(),'active result notification must be explicit for every send');
  await click(page,'#cards [data-idx="2"]');
  for(const [id,body] of Object.entries({question:'数据什么时候更新？',alert:'请检查当前连接。',task:'请复核本轮数据。',ack:'收到，已记录。',progress:'第一轮复核已完成。'})){
    await kind.selectOption(id);await box.fill(body);await send.click();await sent();
    assert.equal(latest().kind,id);assert.ok(!('notify' in latest()));
    const silent=['progress','ack'].includes(id);
    assert.equal(s.snap.messages.at(-1).silent,silent);
    if(silent)assert.ok((await last.innerText()).includes(outcomes.silent.label))
  }
  await kind.selectOption('result');await box.fill('复核结果已整理，详见项目记录。');
  await capture(page,'classified');
  await page.setViewportSize({width:360,height:818});await overflow(page,'mobile classified');
  await capture(page,'mobile-classified');
  await kind.selectOption('progress');await box.fill('-');await send.click();await sent();
  assert.equal(latest().action,'send');assert.equal(latest().body,'-');
  await relay.selectOption('lead');
  assert.ok(await kind.isHidden()&&await page.locator('#relayNotice').isVisible());
  await box.fill('-');await send.click();await sent();
  assert.equal(latest().body,'-');
  assert.equal(latest().action,'relay');assert.ok(!('kind' in latest()||'notify' in latest()));
  assert.equal(await kind.inputValue(),'progress');
  await click(page,nav('log'));await overflow(page,'mobile message log');
  assert.match(await page.locator('#history').innerText(),/知会 · 静默/);
  await click(page,nav('team'));
  await trafficAfter(f,page,a,()=>f.nativePhase('lead','offline','ended'));
  await click(page,'#cards [data-idx="0"]');
  assert.ok(await kind.isDisabled()&&await send.isDisabled()&&await box.isDisabled());
  assert.equal(f.requests.filter(r=>r.route==='/api/stats').length,0);
}

async function checkStats(page,f){
  const dialog=page.locator('#commsStats'),picker=page.locator('#statsProject');
  const waitMetric=(key,value)=>page.waitForFunction(([key,value])=>
    document.querySelector('#statsReport [data-stat="'+key+'"] b')?.textContent===value,[key,value]);
  const report=page.locator('#statsReport');
  const inspect=async()=>{
    const text=await dialog.textContent();
    assert.doesNotMatch(text,/夹具职责|历史问题|另一个项目的内容|测试敏感内容|00000000-|Q:\\测试/);
    assert.ok(await dialog.evaluate(el=>el.scrollWidth<=el.clientWidth+1),'statistics overflow');
  };
  await openSpace(page);await enterTeam(page,a,'dev');
  assert.equal(f.requests.filter(r=>r.route==='/api/stats').length,0);
  f.states.get(a).stats.roles[0].body='测试敏感内容';
  await page.locator('#teamStats').focus();await page.keyboard.press('Enter');
  await waitMetric('messages','10');await inspect();
  assert.equal(await picker.inputValue(),a);
  await waitMetric('silent','3');await waitMetric('requests','4');await waitMetric('model_calls','7');
  assert.match(await report.innerText(),/部分上报/);await waitMetric('reasoning_tokens','未知');
  assert.match(await report.locator('.purpose-counts').first().textContent(),/握手 1/);
  assert.match(await report.locator('.request-status').first().textContent(),/未确认提交 2/);
  assert.equal(await report.locator('[data-stat="cached_tokens"] small').first().innerText(),'上报 1/4');
  assert.equal(await report.locator('.kind-mix span').count(),7);
  const leadStats=page.locator('#commsStats [data-role="lead"]');
  assert.match(await leadStats.locator('summary').innerText(),/未知/);
  await leadStats.locator('summary').focus();await page.keyboard.press('Enter');
  await visible(page,'#commsStats [data-role="lead"] .usage-detail');
  assert.equal(await leadStats.locator('[data-stat="input_tokens"] b').textContent(),'未知');
  await capture(page,'usage');
  Object.assign(f.states.get(a).stats.totals,{requests:5,completed:4,pending:0,unknown:3});f.notify();
  await waitMetric('requests','5');
  assert.ok(await leadStats.evaluate(el=>el.open&&el.contains(document.activeElement)),'lost focused role on SSE');
  const resume=f.hold(a,'/api/stats');
  const pending=page.waitForRequest(req=>req.url().endsWith('/api/stats')&&req.headers()['x-hiai-project']===a);
  await click(page,'#statsRefresh');await pending;
  await picker.selectOption(b);await waitMetric('messages','6');await waitMetric('model_calls','未知');
  const stale=page.waitForResponse(r=>r.url().endsWith('/api/stats')&&r.request().headers()['x-hiai-project']===a);
  resume();await (await stale).finished();await frames(page);
  assert.equal(await picker.inputValue(),b);
  assert.equal(await report.locator('[data-stat="messages"] b').textContent(),'6');
  assert.equal(await leadStats.count(),0,'cross-project stale response revealed roles');
  await picker.selectOption(c);await page.locator('#statsFeedback').filter({hasText:'尚未采集'}).waitFor();
  assert.equal(await report.textContent(),'');
  await picker.selectOption(d);await waitMetric('silent','1');await waitMetric('model_calls','0');
  await waitMetric('input_tokens','未知');
  await picker.selectOption(a);await waitMetric('messages','10');
  await page.setViewportSize({width:360,height:812});await frames(page);await inspect();
  await capture(page,'mobile-usage');
  await page.keyboard.press('Escape');await hidden(page,'#commsStats');
  assert.equal(await page.locator('#recipient').innerText(),'开发工程师');
  await click(page,nav('log'));await click(page,'#logStats');await waitMetric('messages','10');
  await click(page,'#statsClose');await click(page,nav('library'));await click(page,byId(b));
  await click(page,'#inspector [data-cmd=stats]');await waitMetric('messages','6');
  assert.equal(await picker.inputValue(),b);await inspect();await click(page,'#statsClose');
  assert.equal(f.actions.length,0,'stats must be read-only');
}

async function checkDaemon(page,f){
  const stopped={state:'stopped',running:false,version:null,pid:null,autostart:false};
  const starting={...stopped,state:'starting'};
  const running={state:'running',running:true,version:'0.8.3',pid:8123,autostart:true};
  const state=s=>visible(page,'#daemon[data-state="'+s+'"]');
  const control=op=>page.locator('#daemon'+op);
  const metadata=pid=>page.locator('#daemonMeta').filter({hasText:'PID '+pid}).waitFor();
  const daemonRequest=()=>page.waitForRequest(req=>req.url().endsWith('/api/daemon'));
  const confirm=async op=>{
    await click(page,'#daemon'+op);await visible(page,'#confirm');
    const description=await page.locator('#confirmText').innerText();
    assert.match(description,/所有工作台/);assert.match(description,/巡检/);
    assert.ok(await page.locator('#cancel').evaluate(el=>el===document.activeElement))
  };
  await openSpace(page);
  await click(page,nav('library'));await visible(page,'#projectRows [data-id]');
  await hidden(page,'#daemon');
  f.daemon(stopped);await state('stopped');
  assert.ok(await control('Start').isEnabled());
  assert.ok(await control('Stop').isDisabled());
  assert.equal(await control('Login').textContent(),'未启用');
  assert.equal(await page.locator('.daemon-login :is(button,input,select,a)').count(),0);
  assert.match(await page.locator('.daemon-login code').textContent(),/hiai daemon autostart/);
  await control('Start').evaluate(el=>el.click());
  assert.equal(f.actions.length,0);

  // Hold the POST while pressing Enter twice. Only a later catalog event
  // can complete the transition from starting to running.
  f.replyDaemon('start',starting);
  const release=f.hold(undefined,'/api/daemon'),request=daemonRequest();
  await control('Start').focus();await page.keyboard.press('Enter');await request;
  await state('starting');assert.ok(await control('Start').isDisabled());
  await page.keyboard.press('Enter');
  const response=page.waitForResponse(r=>r.url().endsWith('/api/daemon'));
  release();await (await response).finished();await frames(page);
  await state('starting');assert.equal(f.actions.length,1);
  f.daemon(running);await state('running');await metadata(8123);
  assert.match(await control('Meta').textContent(),/v0\.8\.3/);
  assert.equal(await control('Login').textContent(),'已启用');
  await overflow(page,'daemon desktop');await capture(page,'daemon-desktop');

  await confirm('Stop');await page.keyboard.press('Escape');await hidden(page,'#confirm');
  await confirm('Stop');
  f.daemon({...running,pid:8124});await metadata(8124);
  await click(page,'#accept');await hidden(page,'#confirm');
  assert.equal(f.actions.length,1,'a stale confirmation must not stop another instance');

  f.replyDaemon('restart',starting);
  const complete=f.hold(undefined,'/api/daemon'),restart=daemonRequest();
  await confirm('Restart');await click(page,'#accept');await restart;
  await state('restarting');assert.ok(await control('Stop').isDisabled());
  f.daemon({...running,pid:8125,autostart:null});
  await control('Login').filter({hasText:'未知'}).waitFor();
  complete();await state('running');await metadata(8125);

  await page.setViewportSize({width:360,height:800});await overflow(page,'daemon mobile');
  assert.ok(await page.locator('#daemon').evaluate(el=>el.scrollWidth<=el.clientWidth+1));
  await capture(page,'daemon-mobile');
  f.replyDaemon('stop',{...stopped,state:'stopping'});
  await confirm('Stop');await click(page,'#accept');await state('stopping');
  assert.ok(await control('Stop').isDisabled());
  f.daemon(stopped);await state('stopped');

  f.replyDaemon('start',{unexpected:true});
  await click(page,'#daemonStart');await visible(page,'#daemonError');await state('unavailable');
  await click(page,'#daemonCheck');await state('stopped');await hidden(page,'#daemonError');
  f.daemon({...stopped,state:'unavailable',autostart:null});await state('unavailable');
  assert.ok(await control('Check').isEnabled());
  f.daemon(running,false);await click(page,'#daemonCheck');await state('running');
  f.daemon(undefined);await hidden(page,'#daemon');
  assert.deepEqual(f.actions.map(a=>a.payload.op),['start','restart','stop','start'])
}

async function checkUsage(page,f){
  const project=page.locator('#statsProject'),metrics=page.locator('#usageMetric');
  const report=page.locator('#usageReport'),cursor=page.locator('#usageCursor');
  const calls=n=>report.locator('[data-usage="calls"] b').filter({hasText:n}).waitFor();
  const requests=()=>f.requests.filter(r=>r.route==='/api/usage');
  const pending=()=>page.waitForRequest(req=>req.url().endsWith('/api/usage'));
  const group=key=>page.locator('#usageGroup input[value="'+key+'"]').check();
  const fit=async()=>{
    await frames(page);
    assert.ok(await page.locator('#commsStats').evaluate(el=>el.scrollWidth<=el.clientWidth+1),'usage overflow')
  };
  await openSpace(page);await enterTeam(page,a,'dev');await click(page,'#teamStats');
  await visible(page,'#statsReport [data-stat="messages"]');
  assert.equal(requests().length,0,'desktop data must be opt-in');
  const first=pending();
  await page.locator('#statsTab').focus();await page.keyboard.press('ArrowRight');
  assert.equal((await first).headers()['x-hiai-hours'],'168');
  await calls('9');await hidden(page,'#statsPanel');await fit();
  assert.equal(await page.locator('#usageTab').getAttribute('aria-selected'),'true');
  assert.equal(await report.locator('[data-usage="total_tokens"] b').textContent(),'1,160');
  assert.match(await report.locator('[data-usage="costs"]').innerText(),/6 \/ 9/);
  assert.equal(await report.locator('.usage-kpis [data-unit]').count(),3);
  assert.match(await report.innerText(),/不可用/);await capture(page,'desktop-usage');
  await click(page,'#usageCostTitle');
  assert.equal(await report.locator('.usage-costs tbody tr').count(),3);
  const alpha=page.locator('#usageRows details').filter({hasText:'@alpha'});
  await alpha.locator('summary').click();
  assert.match(await alpha.innerText(),/每次调用平均 Token\s+155/);
  assert.match(await alpha.innerText(),/可确认轮次\s+2/);
  assert.match(await alpha.locator('tbody').innerText(),/USD\s+0\.008\s+0\.0075\s+0\.0095/);
  await metrics.selectOption('USD');await cursor.focus();await page.keyboard.press('Home');
  assert.match(await cursor.getAttribute('aria-valuetext'),/0\.025 USD/);
  await page.keyboard.press('ArrowRight');assert.match(await cursor.getAttribute('aria-valuetext'),/未知/);
  await group('hosts');assert.equal(await page.locator('#usageRows details').count(),2);
  await metrics.selectOption('calls');
  const codex=page.locator('#usageRows details').filter({hasText:'Codex'});
  assert.equal(await codex.locator('[data-label="调用"]').textContent(),'6');
  await group('models');await visible(page,'#usageRows summary');
  assert.match(await page.locator('#usageRows').innerText(),/sample-c/);
  await page.locator('#usageRows summary').first().focus();await page.keyboard.press('Enter');
  await visible(page,'#usageRows details[open] .usage-expanded');
  assert.equal(requests().length,1,'local comparisons must not read desktop sources again');
  const refreshed=page.waitForResponse(r=>r.url().endsWith('/api/usage'));
  await trafficAfter(f,page,a);
  await (await refreshed).finished();await frames(page);
  assert.ok(await page.locator('#usageRows details[open]').evaluate(el=>el.contains(document.activeElement)),'lost open model on SSE');
  for(const value of ['24','720','']){
    const req=pending();
    await page.locator('#usageRange input[value="'+value+'"]').check();
    const h=(await req).headers();
    assert.equal(h['x-hiai-project'],a);assert.equal(h['x-hiai-hours'],value||undefined);
    await calls('9')
  }
  await page.setViewportSize({width:360,height:812});await fit();await capture(page,'desktop-usage-mobile');
  const release=f.hold(a,'/api/usage'),held=pending();
  await click(page,'#statsRefresh');await held;
  await visible(page,'#usageReport[aria-busy=true]');
  await project.selectOption(b);await calls('2');
  release();await frames(page);assert.match(await report.innerText(),/无定价/);
  await click(page,'#usageRows summary');
  assert.match(await report.innerText(),/\.hiai-user\/usage-rates\.toml/);
  assert.doesNotMatch(await report.innerText(),/sample-a|USD|credits/);
  await project.selectOption(c);await report.locator('.usage-empty').filter({hasText:'没有桌面调用'}).waitFor();
  f.states.get(d).invalidUsage=true;await project.selectOption(d);await visible(page,'#usageRetry');
  assert.equal(await report.locator('[data-usage]').count(),0);
  f.states.get(d).invalidUsage=false;await click(page,'#usageRetry');await calls('未知');
  await project.selectOption(a);await calls('9');await fit();
  await page.locator('#usageTab').focus();await page.keyboard.press('Home');
  await visible(page,'#statsReport [data-stat="messages"]');await hidden(page,'#usagePanel');
  assert.equal(await report.locator('[data-usage]').count(),0);
  await page.keyboard.press('Escape');await hidden(page,'#commsStats');
  const previous=f.requests.filter(r=>r.route==='/api/stats').length;
  await click(page,nav('library'));await click(page,byId(b));
  await click(page,'#inspector [data-cmd="usage"]');await calls('2');
  assert.equal(await project.inputValue(),b);
  assert.equal(f.requests.filter(r=>r.route==='/api/stats').length,previous,'shortcut loaded the wrong report');
  await click(page,'#statsClose');
  assert.equal(f.actions.length,0,'usage analysis is read-only')
}

async function checkWorkload(page,f){
  const panel=page.locator('#workloadPanel'),picker=page.locator('#statsProject');
  const report=page.locator('#workReport'),comparison=page.locator('#workComparison');
  const reads=()=>f.requests.filter(r=>r.route==='/api/usage');
  const waitRead=()=>page.waitForRequest(r=>r.url().endsWith('/api/usage'));
  const person=role=>report.locator('details[data-member="'+role+'"]');
  const share=()=>report.locator('.work-metrics b').first().textContent();
  const fit=async()=>{
    await frames(page);
    assert.ok(await page.locator('#commsStats').evaluate(el=>el.scrollWidth<=el.clientWidth+1),'horizontal overflow');
    assert.ok(await panel.evaluate(el=>el.scrollWidth<=el.clientWidth+1),'workload overflow');
    assert.doesNotMatch(await panel.innerText(),/Q:\\|00000000-|membership_unverified|binding_conflict|usage-rates/)
  };
  const shot=async name=>{
    if(shots)await page.locator('#commsStats').screenshot({path:path.join(shotDir,'workload-'+name+'.png'),animations:'disabled'})
  };
  const choose=async (id,selector)=>{
    await picker.selectOption(id);
    await visible(page,selector)
  };
  await openSpace(page);await click(page,nav('library'));await click(page,byId(a));
  assert.equal(reads().length,0);
  await click(page,'#inspector [data-cmd=workload]');await visible(page,'#workReport summary');
  assert.equal(await page.locator('#workloadTab').getAttribute('aria-selected'),'true');
  assert.equal(reads().length,1);assert.equal(await share(),'48%');
  assert.match(await report.innerText(),/多根项目 · 绑定原会话/);
  await fit();await shot('desktop');
  assert.match(await person('lead').locator('summary').getAttribute('aria-label'),/模型调用 96，占 48%/);
  await person('lead').locator('summary').focus();await page.keyboard.press('Enter');
  assert.match(await person('lead').innerText(),/每轮调用\s+3\.56/);
  assert.match(await person('lead').innerText(),/非静默发起/);
  await shot('expanded');
  await page.locator('#workScope input[value=common]').check();
  assert.equal(await share(),'31.6%');
  assert.equal(reads().length,1);assert.ok(await person('lead').evaluate(el=>el.open));
  await page.locator('#workScope input[value=window]').check();
  await page.locator('#workloadTab').focus();await page.keyboard.press('ArrowLeft');
  await visible(page,'#usageRows summary');
  assert.match(await page.locator('#usageRows').innerText(),/多根项目 · 绑定原会话/);
  await click(page,'#workloadTab');await visible(page,'#workReport summary');
  for(const value of ['24','720','','168']){
    const next=waitRead();
    await page.locator('#usageRange input[value="'+value+'"]').check();
    assert.equal((await next).headers()['x-hiai-hours'],value||undefined);
    await visible(page,'#workReport summary')
  }
  const before=reads().length;
  await click(page,'#workCompare');
  await page.locator('#workProgress').filter({hasText:'已结束'}).waitFor();
  assert.deepEqual(reads().slice(before).map(x=>x.project).sort(),[a,b,'limited','broken'].sort());
  assert.match(await comparison.innerText(),/读取失败/);
  assert.match(await comparison.innerText(),/无 @lead/);
  assert.match(await comparison.innerText(),/覆盖不足/);
  assert.match(await comparison.innerText(),/统计起点/);
  await fit();await shot('comparison-failure');
  await trafficAfter(f,page,a);
  assert.equal(reads().length,before+4,'passive event restarted the comparison');
  await click(page,'#workCompare');await hidden(page,'#workComparison');
  Object.assign(f.states.get('broken'),{invalidUsage:false,variant:'short'});
  await click(page,'#workCompare');
  await page.locator('#workProgress').filter({hasText:'已结束'}).waitFor();
  const count=reads().length;
  await page.locator('#workScope input[value=common]').check();
  const short=comparison.locator('.work-project').filter({hasText:'远航'});
  assert.match(await short.innerText(),/共同起点/);
  assert.match(await short.innerText(),/30 分钟/);
  assert.match(await comparison.innerText(),/48 小时/);
  assert.deepEqual(await short.locator('.work-slice b').allTextContents(),['20%','75%','10%']);
  assert.deepEqual(await short.locator('.work-slice small').allTextContents(),['共 20 次','共 800,000','共 4,000']);
  assert.doesNotMatch(await comparison.locator('.work-project').filter({hasText:'无 @lead'}).innerText(),/%/);
  assert.doesNotMatch(await comparison.locator('.work-project').filter({hasText:'覆盖不足'}).innerText(),/%/);
  assert.equal(reads().length,count,'scope switch must reuse the comparison snapshot');
  await fit();await shot('comparison');
  await click(page,'#workCompare');
  const hold=()=>{
    let release;const wait=new Promise(resolve=>{release=resolve});
    for(const id of [a,b])f.states.get(id).waitUsage=wait;
    return ()=>{release();for(const id of [a,b])delete f.states.get(id).waitUsage}
  };
  const resume=hold(),n=reads().length;
  try{
    const first=waitRead();
    await click(page,'#workCompare');await first;await frames(page);
    assert.equal(reads().length,n+2,'bounded parallelism');
    await click(page,'#workCompare');await hidden(page,'#workComparison')
  }finally{resume()}
  await frames(page);assert.equal(reads().length,n+2,'queued requests ran after cancel');
  const held=hold();
  try{
    const first=waitRead();
    await click(page,'#workCompare');await first;
    await choose('limited','#workReport .work-warn')
  }finally{held()}
  await hidden(page,'#workComparison');await frames(page);
  assert.doesNotMatch(await report.innerText(),/%/);
  assert.match(await report.innerText(),/项目归属未核实/);
  assert.match(await report.innerText(),/多项目冲突/);
  await person('dev').locator('summary').click();
  await shot('partial');
  await choose(b,'#workReport .work-messages p');
  assert.doesNotMatch(await report.innerText(),/负责人占比/);
  await choose(a,'#workReport .work-metrics b');
  await page.setViewportSize({width:360,height:812});
  await fit();await shot('mobile');
  await click(page,'#workCompare');
  await page.locator('#workProgress').filter({hasText:'已结束'}).waitFor();
  await fit();await shot('mobile-compare');await click(page,'#workCompare');
  await person('design').locator('summary').click();
  assert.match(await person('design').innerText(),/可确认轮次\s+未知/);
  await fit();await shot('mobile-detail');
  await page.keyboard.press('Escape');await hidden(page,'#commsStats');
  assert.equal(f.actions.length,0)
}

const cases={
  async escalation(page,f){await require('./escalation-scenario.cjs')(page,f,{a,b,nav,byId,click,visible,hidden,frames,openSpace,shots,shotDir})},
  async delivery(page,f){await require('./delivery-scenario.cjs')(page,f,{a,b,nav,click,visible,frames,trafficAfter,openSpace,enterTeam,status,shots,shotDir})},
  async coord(page,f){await require('./coord-scenario.cjs')(page,f,{a,b,c,nav,byId,click,visible,hidden,frames,openSpace,shots,shotDir})},
  async collab(page,f){await require('./collab-scenario.cjs')(page,f,{a,b,c,nav,byId,click,visible,hidden,frames,openSpace,shots,shotDir})},
  async tasks(page,f){await require('./task-scenario.cjs')(page,f,{a,b,c,nav,byId,click,visible,hidden,frames,openSpace,shots,shotDir})},
  async workload(page,f){await checkWorkload(page,f)},
  async usage(page,f){await checkUsage(page,f)},
  async daemon(page,f){await checkDaemon(page,f)},
  async kinds(page,f){await checkKinds(page,f)},
  async stats(page,f){await checkStats(page,f)},
  async wake(page,f){await checkWake(page,f)},
  labels:(page,f)=>labelTargets(page,f,false),
  touchLabels:(page,f)=>labelTargets(page,f,true),
  async denseFocus(page,f){
    await openSpace(page);
    f.addTeam(4);f.notify();
    await page.waitForFunction(()=>Number(document.querySelector('#spaceStats b')?.innerText)===4);
    await page.waitForTimeout(1250);
    await page.locator(cloud(b)).hover();await focusState(page,b);
    await capture(page,'dense-focus')
  },
  async keyboard(page){
    await openSpace(page);
    await page.keyboard.press('Tab');
    await page.locator(cloud(a)).focus();
    await focusState(page,a);
    await page.locator('#spaceDirectory').focus();
    await focusState(page,'');
  },
  async focus(page,f){
    await openSpace(page);
    await focusState(page,'');await capture(page,'focus-before');
    await page.locator(cloud(a)).hover();
    await focusState(page,a);await capture(page,'focus-title');
    const n=f.append(b,'operator','review','另一项目消息不能泄露成员标签');
    f.notify();await observed(page,b,n.seq);
    await focusState(page,a);
    await click(page,'#spacePause');assert.equal(await pressed(page,'#spacePause'),'true');
    const positions=()=>page.locator('#spaceNodes [data-cloud-role]').evaluateAll(rows=>rows.map(el=>[el.style.left,el.style.top]));
    const frozen=await positions();
    await page.waitForTimeout(260);
    assert.deepEqual(await positions(),frozen,'member moved during pause');
    await click(page,'#spacePause');
    await page.mouse.move(5,5);
    await focusState(page,'');
    const hit=await cloudPoint(page,b);
    await page.mouse.move(hit.x,hit.y);await focusState(page,b);
    await capture(page,'focus-cloud');
    await page.mouse.move(5,5);await focusState(page,'');
    await page.keyboard.press('Tab');
    await page.locator(cloud(a)).focus();
    await focusState(page,a);
    await page.keyboard.press('Enter');
    await visible(page,'#teamView');assert.equal(await page.locator('#project').innerText(),'极光')
  },
  async touch(page){
    await openSpace(page);
    await focusState(page,'');
    const hit=await cloudPoint(page,b);
    await page.touchscreen.tap(hit.x,hit.y);
    await focusState(page,b);await visible(page,'#spaceView');
    await capture(page,'touch-focus');
    await page.locator(role(b,'review')).tap();
    await visible(page,'#teamView');assert.equal(await page.locator('#recipient').textContent(),'独立审查员');
    await page.locator('#teamCore').tap();await openSpace(page);await focusState(page,'');
    await page.locator(cloud(a)).tap();
    await visible(page,'#spaceView');await focusState(page,a);
    await page.locator(cloud(a)).tap();
    await visible(page,'#teamView');assert.equal(await page.locator('#project').innerText(),'极光')
  },
  async proximity(page,f){
    await openSpace(page);await page.waitForTimeout(1250);
    const before=await distances(page,f,a);
    await distances(page,f,b);
    await capture(page,'distance-before');
    const conversation=async (id,left,right,count)=>{
      let end;
      for(let i=0;i<count;i++){
        end=f.append(id,i%2?right:left,i%2?left:right,'消息夹具-'+i,{parent:i%2?end.mid:null})
      }
      f.notify();await observed(page,id,end.seq);
      // The renderer transitions for up to 1.2 s; sample the settled layout.
      await page.waitForTimeout(1250)
    };
    await conversation(a,'operator','lead',24);
    const after=await distances(page,f,a);
    await capture(page,'distance-after');
    assert.ok(after.center<before.center-.5,'operator traffic did not pull the project inward: '+JSON.stringify({before,after}));
    await enterTeam(page,b);await page.waitForTimeout(1250);
    const beforePair=await distances(page,f,b,true);
    await capture(page,'distance-pair-before');
    await conversation(b,'dev','review',24);
    const afterPair=await distances(page,f,b,true);
    await capture(page,'distance-pair-after');
    console.log('DISTANCE',JSON.stringify({before,after,beforePair,afterPair}));
    assert.ok(afterPair.pair<beforePair.pair-.5,'member messages did not bring endpoints closer');
  },
  async signals(page,f){await checkSignals(page,f)},
  async navigation(page,f){
    await openSpace(page);
    await click(page,'#spaceNew');await visible(page,'#projectDialog');await click(page,'#cancelProject');
    await click(page,'#spaceCore');await visible(page,'#spaceRoster');await click(page,'#spaceDirectory');await hidden(page,'#spaceRoster');
    await libraryActions(page);
    await click(page,'[data-open="'+a+'"]');await teamActions(page,f)
  },
  async mobile(page){
    await openSpace(page);await capture(page,'mobile-space');
    await click(page,'#spaceDirectory');await visible(page,'#spaceRoster');await click(page,'#spaceDirectory');
    await enterTeam(page,a,'dev');await overflow(page,'mobile team');
    await capture(page,'mobile-team');
    await click(page,'#details');await visible(page,'#profile');await page.keyboard.press('Escape');
    await click(page,'#switchProject');await visible(page,'#library');
    await overflow(page,'mobile library');
    await click(page,'#newProject');await visible(page,'#projectDialog');await click(page,'#cancelProject');
    await click(page,nav('space'));await openSpace(page)
  },
  async reduced(page,f){
    await openSpace(page);await fresh(page);
    const info=await trafficAfter(f,page,a,()=>f.append(a,'dev','review','减弱动态'));
    assert.equal(info.reset,false);
    assert.equal((await status(page)).pulses.spaceCanvas||0,0,'moving pulse under reduced motion');
    await enterTeam(page,a,'review');
    f.append(a,'review','operator','减弱模式仍可接收文字');
    f.notify();await page.getByText('减弱模式仍可接收文字',{exact:true}).waitFor();
    assert.equal((await status(page)).pulses.teamCanvas||0,0);
  },
  async initial(page){
    await visible(page,'#teamView');assert.equal(await pressed(page,nav('team')),'true');
    await expectCanvas(page,'teamCanvas');assert.equal(await page.locator('#project').innerText(),'极光');
    await click(page,nav('space'));await openSpace(page)
  },
  async layout(page){
    await openSpace(page);
    const issues=[];
    for(const width of [1440,390]){
      issues.push(...await geometry(page,width));
      await capture(page,'layout-'+width)
    }
    assert.deepEqual(issues,[],'cloud labels and controls must remain legible: '+JSON.stringify(issues))
  },
  async density(page,f){
    await openSpace(page);
    const issues=[];
    const sizes=process.argv.includes('--short')?[[1280,660]]:process.argv.includes('--wide-mobile')?
      [[1440,900],[390,844]]:[[1440,900],[1280,660],[390,844]];
    for(let count=3;count<=8;count++){
      if(count>3){
        f.addTeam(count);f.notify();
        await page.waitForFunction(n=>Number(document.querySelector('#spaceStats b')?.innerText)===n,count)
      }
      for(const [width,height] of sizes){
        const id='n'+count+'-'+width+'x'+height;
        const list=await geometry(page,width,height);
        const visible=await page.locator('#spaceNodes [data-cloud-id]:not([data-cloud-hit])').count();
        assert.equal(visible,Math.min(count,width===390?4:8),id);
        if(list.length||count===4||count===8)await capture(page,id);
        if(list.length)issues.push({id,list});
        if(count>4&&width===390){
          await click(page,'#spaceNext');
          const rest=await geometry(page,width,height);
          assert.equal(await page.locator('#spaceNodes [data-cloud-id]:not([data-cloud-hit])').count(),count-4,id+' second page');
          if(rest.length){issues.push({id:id+'-p2',list:rest});await capture(page,id+'-p2')}
          await click(page,'#spacePrev')
        }
      }
    }
    if(issues.length)console.error('DENSITY',JSON.stringify(issues));
    assert.equal(issues.length,0,'overlap or blocked click target')
  },
  async mobilePair(page,f){
    await openSpace(page);
    assert.equal(await page.locator('#spaceNodes [data-cloud-id]:not([data-cloud-hit])').count(),2);
    const issues=[];
    for(const [width,height] of [[390,844],[375,667],[360,800],[320,640]]){
      const list=await geometry(page,width,height);
      const id='pair-'+width+'x'+height;
      for(const project of [a,b]){
        const {d}=await distances(page,f,project);
        const radius=await page.locator('#spaceCore').evaluate(el=>el.getBoundingClientRect().width/2);
        assert.ok(d.lead>radius+17,id+' lead overlaps the core in '+project);
      }
      if(list.length)issues.push({id,list});
      await capture(page,id)
    }
    if(issues.length)console.error('MOBILE_PAIR',JSON.stringify(issues));
    assert.equal(issues.length,0,'mobile pair has an overlap or blocked click target')
  },
  async fallback(page,f){
    await openSpace(page);
    assert.equal((await status(page)).backends.spaceCanvas.medium,'canvas2d');
    const m=f.append(a,'operator','lead','软件回退');
    f.notify();await observed(page,a,m.seq);await page.waitForFunction(()=>window.__gravityQA.pulses.spaceCanvas>0);
    await enterTeam(page,a,'lead');
    assert.equal((await status(page)).backends.teamCanvas.medium,'canvas2d');
  },
  async empty(page,f){
    await visible(page,'#spaceEmpty');
    assert.equal(await page.locator('#spaceNodes [data-cloud-id]').count(),0);
    assert.equal(f.requests.some(r=>r.route==='/api/traffic'),false);
    await click(page,'#spaceAttach');await visible(page,'#projectDialog');await click(page,'#cancelProject');
    await click(page,'#spaceCreate');await visible(page,'#projectDialog');
    await page.locator('#projectName').fill('离线首个项目');
    await page.locator('#projectPath').fill('Q:\\夹具');
    await click(page,'#submitProject');await visible(page,'#teamView');
    assert.equal(f.actions.length,1);assert.equal(f.actions[0].payload.op,'create');
    assert.ok(await page.locator('#input').isDisabled(),'draft projects must not send messages')
  },
  async switch(page,f){
    await openSpace(page);
    const resume=f.hold(a);
    const pending=page.waitForRequest(req=>req.url().endsWith('/api/state')&&req.headers()['x-hiai-project']===a);
    await click(page,cloud(a));await pending;
    await enterTeam(page,b,'dev');
    const stale=page.waitForResponse(res=>res.url().endsWith('/api/state')&&res.request().headers()['x-hiai-project']===a);
    resume();await (await stale).finished();await frames(page);
    assert.equal(await page.locator('#project').innerText(),longName,'late project overwritten current team');
    assert.equal(await page.locator('#recipient').textContent(),'开发工程师');
    assert.ok(!(await page.locator('#messages').innerText()).includes('仅限对话区'))
  }
};

async function run(browser,key){
  const f=fixture(key),{origin,url}=await f.start();
  const errors=[];
  const mobile=key==='mobile'||key==='mobilePair'||key==='touch'||key==='touchLabels';
  const context=await browser.newContext({
    viewport:mobile?{width:390,height:844}:{width:1440,height:900},
    deviceScaleFactor:mobile?2:1,isMobile:mobile,hasTouch:mobile,
    reducedMotion:key==='reduced'?'reduce':'no-preference',locale:'zh-CN',serviceWorkers:'block'
  });
  try{
    await context.route('**/*',route=>{
      if(new URL(route.request().url()).origin===origin)return route.continue();
      errors.push('Blocked external request');return route.abort()
    });
    const p=await context.newPage();p.setDefaultTimeout(6500);
    p.on('pageerror',err=>errors.push(err.message));
    p.on('console',entry=>{if(entry.type()==='error')errors.push(entry.text().slice(0,160))});
    await p.addInitScript(instrumentation);
    if(key==='fallback')await p.addInitScript(()=>{
      const native=HTMLCanvasElement.prototype.getContext;
      HTMLCanvasElement.prototype.getContext=function(type,...options){
        return String(type).includes('webgl')?null:native.call(this,type,...options)
      }
    });
    await p.goto(url,{waitUntil:'domcontentloaded'});
    await visible(p,'#online .green');
    try{
      await cases[key](p,f);
      const qa=await status(p);
      assert.deepEqual([...errors,...f.faults,...qa.errors],[]);
      console.log('PASS',key,JSON.stringify({signals:qa.events.length,pulses:qa.pulses,requests:f.requests.length,actions:f.actions.length,backends:qa.backends}))
    }catch(err){
      await capture(p,'fail-'+key).catch(()=>{});
      console.error('Diagnostics',key,JSON.stringify({errors,faults:f.faults,qa:await status(p),recent:f.requests.slice(-6)}));
      throw err
    }
  }finally{await context.close();await f.close()}
}

(async()=>{
  const selected=mode?mode.split(','):Object.keys(cases);
  assert.ok(selected.every(k=>Object.hasOwn(cases,k)),'unknown --case');
  const exe=[process.env.HIAI_QA_CHROME,'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
    'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe','/usr/bin/chromium','/usr/bin/google-chrome'].filter(Boolean).find(x=>fs.existsSync(x));
  assert.ok(exe,'Provide an existing Chromium binary via HIAI_QA_CHROME');
  const parent=fs.realpathSync(os.tmpdir());
  if(selected.includes('coord')||selected.includes('delivery')||selected.includes('escalation')){
    let dir=path.resolve(os.tmpdir());
    for(;;){
      assert.ok(!fs.lstatSync(dir).isSymbolicLink(),'unexpected link in the test root');
      assert.ok(!['.hiai','.git','team.toml'].some(f=>fs.existsSync(path.join(dir,f))),'temporary user must be outside all projects');
      if(path.dirname(dir)===dir)break;
      dir=path.dirname(dir)
    }
  }
  const home=fs.mkdtempSync(path.join(parent,'hiai-gravity-test-'));
  const env={HOME:home,USERPROFILE:home,APPDATA:path.join(home,'AppData','Roaming'),LOCALAPPDATA:path.join(home,'AppData','Local'),TMP:home,TEMP:home,TMPDIR:home};
  for(const dir of [env.APPDATA,env.LOCALAPPDATA])fs.mkdirSync(dir,{recursive:true});
  for(const k of ['SystemRoot','WINDIR','COMSPEC','SystemDrive','PATH','LANG','ProgramFiles','ProgramFiles(x86)','ProgramData','OS','PROCESSOR_ARCHITECTURE'])if(process.env[k])env[k]=process.env[k];
  let browser;
  try {
    browser=await chromium.launch({executablePath:exe,headless:true,env,args:['--disable-background-networking','--disable-sync','--no-first-run','--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1']});
    let failed=0;
    for(const key of selected)try{await run(browser,key)}catch(e){failed++;console.error('FAIL',key,String(e.stack||e).slice(0,1300))}
    if(failed)process.exitCode=1
  }finally{
    await browser?.close();
    if(path.dirname(fs.realpathSync(home))===parent&&path.basename(home).startsWith('hiai-gravity-test-')){
      fs.rmSync(home,{recursive:true,force:true,maxRetries:2})
    }
  }
})().catch(e=>{console.error(e.stack||e);process.exitCode=1})
