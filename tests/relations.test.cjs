// Run with node --test tests/relations.test.cjs. No browser or live project needed.
'use strict';
const {test}=require('node:test');
const assert=require('node:assert/strict');
const vm=require('node:vm');
const {readFileSync}=require('node:fs');
const {join}=require('node:path');
const r=vm.runInNewContext(readFileSync(join(__dirname,'../ui/relations.js'),'utf8')+'\nRelations');
const center={x:720,y:420,r:36};
const roles=['dev','review','lead','qa','ui'].map(role=>({role,title:role,phase:'ready'}));
const distance=(a,b)=>Math.hypot(a.x-b.x,a.y-b.y);
const messages=(n,a,b)=>Array.from({length:n},(_,i)=>({from:i%2?a:b,to:i%2?b:a,ts:Date.now()}));
function place(history=[],around=false,position={x:400,y:317}){
  const team={...position,rx:228,ry:156,members:roles,links:r.weights(history)};
  return r.arrange(team,center,around,1440,840);
}
test('the lead has a small attraction to the core, with no distance ranking',()=>{
  const team=marked=>({x:364,y:322,rx:238,ry:178,links:r.weights(),members:Array.from({length:5},(_,i)=>({role:'r'+i,lead:marked&&i===0}))});
  const free=r.arrange(team(false),center,false,1440,840);
  const marked=r.arrange(team(true),center,false,1440,840);
  const bias=distance(free[0],center)-distance(marked[0],center);
  assert(bias>0&&bias<20);
  assert(marked.slice(1).some(p=>distance(p,center)<distance(marked[0],center)));
});
test('role messages add in either direction and halve every hour',()=>{
  const at=1810000000000;
  const edge={from:'ui',to:'lead',ts:at};
  const rows=[edge,{from:'lead',to:'ui',ts:at-3600000},{...edge,fail:true}];
  const links=r.weights(rows,at);
  assert.equal(links.pair('ui','lead'),1.5);
  assert.equal(links.pair('lead','ui'),1.5);
  const later=r.weights([],at+3600000,links);
  assert.equal(later.pair('ui','lead'),.75);
  assert.equal(r.weights(rows,at+3600000).pair('lead','ui'),.75);
  assert.equal(r.weights([{...edge,ts:at+1000}],at).pair('ui','lead'),1);
});
test('operator messages halve every ten minutes through snapshots, deltas and corrections',()=>{
  const at=1810000000000,ten=600000;
  const edge={from:'operator',to:'r0',ts:at};
  const reverse={from:'r0',to:'operator',ts:at};
  const snap={at,pairs:[{...reverse,mass:1},{from:'r0',to:'r1',mass:1}]};
  const initial=r.weights([],at+ten,null,snap);
  assert.equal(initial.pair('operator','r0'),.5);
  const added=r.weights([edge],at+2*ten,initial);
  assert.equal(added.pair('r0','operator'),.5);
  const corrected=r.weights([],at+6*ten,added,null,[{...edge,fail:true}]);
  assert.equal(corrected.pair('r0','operator'),1/64);
  assert.equal(corrected.pair('r0','operator'),r.weights([reverse],at+6*ten).pair('operator','r0'));
  assert(Math.abs(corrected.pair('r0','r1')-.5)<1e-12)
});
test('a reset uses the pair totals instead of replaying its last 64 messages',()=>{
  const now=1810000000000;
  const edge={from:'r1',to:'r2',ts:now};
  let links=r.weights(Array(64).fill(edge),now,null,{at:now,pairs:[{from:'r2',to:'r1',mass:80}]});
  assert.equal(links.pair('r1','r2'),80);
  links=r.weights([edge,...Array(70).fill({...edge,to:'r0'})],now,links);
  assert.equal(links.pair('r1','r2'),81);
  assert.equal(links.pair('r0','r1'),70);
  const reset=r.weights([],now,links,{at:now,pairs:[]});
  assert.equal(reset.pair('r1','r2'),0);
  assert.throws(()=>r.weights([],now,null,{at:now,pairs:[{from:'r1',to:'r2',mass:Infinity}]}))
});
test('a frequent pair moves closer in overview and solo view without overlapping',()=>{
  for(const solo of [true,false]){
    const point=solo?center:undefined;
    const before=place([],solo,point);
    const after=place(messages(24,'dev','review'),solo,point);
    assert(distance(after[0],after[1])<distance(before[0],before[1]));
    assert(distance(after[0],after[1])>34);
    for(const p of after)assert(Number.isFinite(p.x)&&Number.isFinite(p.y))
  }
});
test('lead alias, Chinese duties and teams without an explicit lead',()=>{
  assert.equal(r.leader([{role:'a',title:'项目负责人'},{role:'b',title:'工程师'}]),0);
  assert.equal(r.leader([{role:'a',title:'总负责人'},{role:'lead',title:'总控'}]),1);
  assert.equal(r.leader([{role:'design',title:'设计师'}]),-1)
});
test('anonymous aliases preserve leadership metadata without fixing the nearest role',()=>{
  const anonymous=[{role:'r0',lead:false},{role:'r1',lead:true},{role:'r2',lead:false}];
  assert.equal(r.leader(anonymous),1);
  const team={x:445,y:334,rx:199,ry:152,members:anonymous,links:r.weights(messages(18,'r0','r2'))};
  const points=r.arrange(team,center,false,1440,840);
  assert(points[1].lead&&points.filter(p=>p.lead).length===1);
  assert(distance(points[0],points[2])<90)
});
test('a magnified, busy team keeps its lead clear of the central user on a small screen',()=>{
  const c={x:160,y:252,r:24};
  for(const n of [3,5,7,8])for(const y of [153,346]){
    const members=Array.from({length:n},(_,i)=>({role:i===2?'lead':'role'+i,title:String(i)}));
    const t={x:160,y,rx:168,ry:95,members,links:r.weights(messages(60,'operator','lead'))};
    const points=r.arrange(t,c,false,320,505),lead=points[2];
    assert(distance(c,lead)>=c.r+17);
    assert(lead.y>=22&&lead.y<=463&&lead.x>=26&&lead.x<=294);
    for(const p of points)assert(distance(p,c)>=c.r+17)
  }
});
