'use strict';
// node --test tests/role-motion.test.cjs
// Drive the same motion object used by the workbench and the anonymous board.
const {test}=require('node:test');
const assert=require('node:assert/strict');
const vm=require('node:vm'),fs=require('node:fs'),path=require('node:path');
const r=vm.runInNewContext(fs.readFileSync(path.join(__dirname,'../ui/relations.js'),'utf8')+'\nRelations');
const start=1810000000000;
const core={x:720,y:420,r:36};
const distance=(a,b)=>Math.hypot(a.x-b.x,a.y-b.y);
const pair=t=>distance(t.members[1],t.members[3]);
const points=t=>Array.from(t.members,p=>[p.x,p.y]);
const message=(ts,from='r1',to='r3')=>({from,to,ts});
function group(previous,history=[],now=start,options={}){
  const {w=1440,h=840,around=false,center=core,count=5}=options;
  const t={id:'team',generation:'a',x:364,y:322,rx:238,ry:178,index:0,
    members:Array.from({length:count},(_,i)=>({role:'r'+i,lead:i===0})),
    ...options,links:r.weights(history,now)};
  t.members=r.arrange(t,center,around,w,h,previous);
  return t
}
function tick(t,from,to,hz=60){
  for(let i=0;i<Math.round((to-from)*hz);i++)t.motion.advance(1/hz,start+1000*(from+(i+1)/hz))
}
test('an exchange pulls its endpoints together smoothly, a conversation pulls harder, then they separate',()=>{
  const rest=group(),one=group(rest,[message(start)]),
    many=group(rest,Array.from({length:7},(_,i)=>i%2?message(start,'r3','r1'):message(start)));
  assert.deepEqual(points(rest),points(many),'teleported on new traffic');
  tick(one,0,1.5);tick(many,0,1.5);
  assert(pair(one)<pair(rest)*.85);
  assert(pair(many)<pair(one)*.8);
  assert(many.scale<one.scale&&one.scale<1);
  const near=pair(many);
  tick(many,1.5,65);
  assert(pair(many)<near+5,'the group split before an ordinary reply');
  tick(many,4*3600,4*3600+16);
  assert(pair(many)>near+20&&pair(many)<pair(rest)-25);
  tick(many,12*3600,12*3600+15);
  assert(Math.abs(pair(many)-pair(rest))<20);
  assert(many.scale>.99)
});
test('a running scene cools operator edges faster than role edges without refreshing',()=>{
  const t=group(null,[message(start,'operator','r0'),message(start,'r1','r3')]);
  t.motion.advance(1/60,start+600000);
  assert.equal(t.members[0].light,.5);
  t.motion.advance(1/60,start+3600000);
  assert.equal(t.members[0].light,1/64);
  assert.equal(t.members[1].light,.5);
  assert.equal(t.members[3].light,.5)
});
test('idle movement is relative, independent of status strings, and bounded',()=>{
  const t=group(),before=points(t);
  tick(t,0,8);
  const shifts=points(t).map(([x,y],i)=>[x-before[i][0],y-before[i][1]]);
  assert(shifts.every(([x,y])=>Math.hypot(x,y)>.25&&Math.hypot(x,y)<18));
  assert(distance({x:shifts[1][0],y:shifts[1][1]},{x:shifts[3][0],y:shifts[3][1]})>2);
  assert.equal(t.scale,1);
  assert(pair(group(null,[message(start-200000)]))<pair(group()));
  assert.deepEqual(points(group(null,[{...message(start),fail:true}])),points(group()));
  assert.deepEqual(points(group(null,[message(undefined),message(NaN)])),points(group()));
  t.motion.advance(.016,NaN);
  assert(points(t).flat().every(Number.isFinite));
  assert.equal(r.weights([message(start+10000)],start).pair('r1','r3'),r.weights([message(start)],start).pair('r1','r3'))
});
test('duplicate refresh preserves the trajectory, while generation, project and viewport changes discard the previous state',()=>{
  const h=[message(start)],control=group(group(),h);
  let t=group(group(),h);
  for(let i=0;i<10;i++){
    tick(t,i,i+1);
    const before=points(t);
    t=group(t,h,start+1000*(i+1));
    assert.deepEqual(points(t),before)
  }
  tick(control,0,11);tick(t,10,11);
  assert(t.members.every((p,i)=>distance(p,control.members[i])<.001));
  for(const change of [{generation:'b'},{id:'elsewhere'},{rx:160},{count:4},{around:true}]){
    assert.deepEqual(points(group(t,[],start,change)),points(group(null,[],start,change)))
  }
});
test('all roles clear the core, bounds remain finite and repulsion resolves close approaches',()=>{
  for(const count of [1,3,5,8])for(const around of [false,true]){
    const center={x:190,y:295,r:22};
    const config={count,around,center,x:190,y:around?295:153,rx:around?147:127,ry:around?192:93,w:380,h:590};
    const history=Array.from({length:64},(_,i)=>message(start,i%4===0?'operator':'r'+(i%count),'r'+((i+3)%count)));
    const t=group(group(null,[],start,config),history,start,config);
    for(let i=0;i<450;i++){
      t.motion.advance(1/12,start+i*1000/12);
      for(const p of t.members){
        assert(Number.isFinite(p.x+p.y)&&p.x>=26&&p.x<=354&&p.y>=22&&p.y<=548);
        assert(distance(p,center)>=center.r+17)
      }
      for(let a=0;a<count;a++)for(let b=0;b<a;b++)assert(distance(t.members[a],t.members[b])>=20);
    }
  }
});
test('operator pulls the whole team, wall clock jumps do not add replay or catch-up motion',()=>{
  const t=group(group(),Array.from({length:8},()=>message(start,'operator','r0')));
  const home=distance(t,core);
  tick(t,0,1.5);
  const close=distance(t,core);
  assert(close<home-15);
  const frozen=points(t);
  t.motion.advance(0,start+7200000);
  assert.deepEqual(points(t),frozen);
  t.motion.advance(.016,start+7200016);
  assert(Math.abs(distance(t,core)-close)<2);
  tick(t,96*3600,96*3600+24);
  assert(Math.abs(distance(t,core)-home)<4)
});
test('different refresh rates produce almost the same path',()=>{
  const compare=hz=>{
    const t=group(group(),[message(start)]);
    tick(t,0,12,hz);
    return t
  };
  const a=compare(60),b=compare(120),c=compare(30);
  a.members.forEach((p,i)=>{
    assert(distance(p,b.members[i])<.5);
    assert(distance(p,c.members[i])<.5)
  })
});

test('two interleaved circles emerge even with a weak bridge, in all three views',()=>{
  for(const config of [
    {count:6},
    {count:6,x:720,y:420,around:true,rx:355,ry:163},
    {count:6,w:5760,h:2160,x:1340,y:769,rx:475,ry:356,center:{x:2880,y:1080,r:56},ambient:true}
  ]){
    const list=[],pairs=[[0,2],[0,4],[2,4],[1,3],[1,5],[3,5]];
    for(let i=23;i>=0;i--){
      const [a,b]=pairs[i%pairs.length];
      list.push(message(start-i*4000,'r'+a,'r'+b))
    }
    list.push(message(start,'r2','r3'));
    const t=group(group(null,[],start,config),list,start,config);
    tick(t,0,22,30);
    const near=[],far=[];
    for(let i=0;i<6;i++)for(let j=i+1;j<6;j++){
      (i%2===j%2?near:far).push(distance(t.members[i],t.members[j]))
    }
    assert(Math.max(...near)<Math.min(...far)*.6,JSON.stringify({near,far}));
    // No group property or membership is passed to the renderer.
    assert.equal(t.groups,undefined)
  }
});

test('a spoke pair converges without direct communication, and can sit closer than the lead',()=>{
  const star=[];
  for(let i=0;i<8;i++)star.push(message(start-i*59000,'r1',i%2?'r2':'r3'));
  const before=group(),t=group(before,star);
  tick(t,0,16);
  const span=team=>distance(team.members[2],team.members[3]);
  assert(span(t)<span(before)*.5);
  for(const i of [2,3]){
    const spoke=distance(t.members[1],t.members[i]);
    assert(spoke>=53.9&&spoke<70);
  }
  const allies=group(group(),Array.from({length:6},(_,i)=>message(start-i*59000,'r1','r3')));
  tick(allies,0,10);
  for(const i of [1,3])assert(distance(allies.members[i],core)<distance(allies.members[0],core));
});
test('repulsion is short-range and recovers from physical overlap without external messages',()=>{
  const t=group(),a=t.members[0],b=t.members[1];
  a.x=b.x;a.y=b.y;
  t.motion.advance(1/60,start+16);
  assert(distance(a,b)>=53.9);
  assert.equal(a.light,0);
  assert.equal(b.light,0)
});
test('busy pairs keep the wider contact distance while still gathering naturally',()=>{
  for(const [count,low,high] of [[4,54,64],[8,53.9,56]]){
    const edges=Array.from({length:count},(_,i)=>message(start-i*59000,'r1','r3'));
    const cold=group(),t=group(cold,edges);
    tick(t,0,16,30);
    assert(pair(t)>=low&&pair(t)<high);
    assert(pair(t)<pair(cold)*.45);
  }
});
