'use strict';
// node --test tests/daemon-ui.test.cjs. In-memory catalog and button events only.
const {test}=require('node:test');
const assert=require('node:assert/strict');
const vm=require('node:vm');
const {readFileSync}=require('node:fs');
const {join}=require('node:path');
const source=['escalation','projects'].map(name=>readFileSync(join(__dirname,'../ui/'+name+'.js'),'utf8')).join('\n');
const stopped={state:'stopped',running:false,pid:null,version:null,autostart:false};
const running={state:'running',running:true,pid:41,version:'0.8.3',autostart:true};
const tick=()=>new Promise(resolve=>setImmediate(resolve));

function fixture(){
  const nodes=new Map(),ops=[],reads=[];
  function $(id){
    if(!nodes.has(id))nodes.set(id,{value:'',dataset:{},querySelector:sel=>$(id+' '+sel)});
    return nodes.get(id)
  }
  const env={$,all:()=>[],document:{},icon:()=>'',token:'',connection(){},message(){},toast(){},
    streamReady:true,shownTab:'library',CommsStats:{invalidate(){}},Gravity:{refresh(){}},
    ask(title,body,accept){env.confirm=accept},
    async request(path,body,id){
      if(path==='projects')return {projects:[],daemon:await reads.shift()};
      ops.push([path,body.op,id]);
      return env.reply()
    }
  };
  const api=vm.runInNewContext(source+'\n;({loadLibrary,Daemon})',env);
  return {env,ops,$,state:()=>$('daemon').dataset.state,render:api.Daemon.render,
    load(value){reads.push(value);return api.loadLibrary()},
    click(name,trusted=true){$('daemon'+name).onclick({isTrusted:trusted,detail:1})}
  }
}

test('optional global controls require a live connection, explicit activation and fresh confirmation',async()=>{
  const f=fixture();
  await f.load(undefined);assert.ok(f.$('daemon').hidden);
  await f.load(running);assert.equal(f.state(),'running');
  f.click('Stop',false);assert.equal(f.env.confirm,undefined);
  f.click('Stop');await f.load({...running,pid:42});await f.env.confirm();
  f.env.streamReady=false;f.render();f.click('Restart');
  assert.equal(f.state(),'offline');assert.ok(f.$('daemonRestart').disabled);
  assert.deepEqual(f.ops,[])
});

test('a late catalog cannot roll back a POST, and a delayed restart cannot roll back an SSE result',async()=>{
  const f=fixture();
  await f.load(stopped);
  let resume;
  const old=f.load(new Promise(resolve=>{resume=resolve}));
  f.env.reply=()=>running;
  f.click('Start');f.click('Start');await tick();
  resume(stopped);await old;assert.equal(f.state(),'running');
  f.env.reply=()=>new Promise(resolve=>{resume=resolve});
  f.click('Restart');const done=f.env.confirm();
  assert.equal(f.state(),'restarting');assert.ok(f.$('daemonStop').disabled);
  await f.load({...running,pid:42,autostart:null});
  resume({...stopped,state:'starting'});await done;
  assert.equal(f.state(),'running');assert.match(f.$('daemonMeta').textContent,/PID 42/);
  assert.equal(f.$('daemonLogin').textContent,'未知');
  assert.deepEqual(f.ops,[['daemon','start',undefined],['daemon','restart',undefined]])
});

test('an intermediate stopped event cannot replace the completed restart',async()=>{
  const f=fixture();
  await f.load(running);
  let resume;
  f.env.reply=()=>new Promise(resolve=>{resume=resolve});
  f.click('Restart');const done=f.env.confirm();
  await f.load(stopped);
  resume({...running,pid:44});await done;
  assert.equal(f.state(),'running');assert.match(f.$('daemonMeta').textContent,/PID 44/)
});

test('ambiguous failures permit a status check without repeating the operation',async()=>{
  const f=fixture();
  await f.load(running);
  f.env.reply=()=>{throw Error('response lost')};
  f.click('Stop');await f.env.confirm();
  assert.equal(f.state(),'unavailable');assert.match(f.$('daemonError').textContent,/response lost/);
  assert.ok(f.$('daemonStop').disabled&&f.$('daemonStart').disabled);
  f.click('Stop');
  await f.load(stopped);
  assert.equal(f.state(),'stopped');assert.ok(f.$('daemonError').hidden);
  assert.deepEqual(f.ops,[['daemon','stop',undefined]])
});

test('unavailable with no running instance allows explicit recovery but no stop or restart',async()=>{
  const f=fixture();
  await f.load({...stopped,state:'unavailable',autostart:null,restarts:5});
  assert.match(f.$('daemonNote').textContent,/已自动重启 5 次/);
  assert.ok(f.$('daemonStop').disabled&&f.$('daemonRestart').disabled);
  assert.ok(!f.$('daemonStart').disabled&&!f.$('daemonCheck').disabled);
  f.env.reply=()=>({...stopped,state:'starting'});
  f.click('Start');await tick();
  assert.equal(f.state(),'starting');assert.ok(f.$('daemonStart').disabled);
  await f.load(running);assert.equal(f.state(),'running');
  assert.deepEqual(f.ops,[['daemon','start',undefined]])
});
