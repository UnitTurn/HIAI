'use strict';
// Run with node --test tests/board-fps.test.cjs. Drive the real Field.tick
// with a mock refresh clock and count the cloud and overlay draws separately.
const test=require('node:test');
const assert=require('node:assert/strict');
const fs=require('node:fs');
const path=require('node:path');
const vm=require('node:vm');
const source=fs.readFileSync(path.join(__dirname,'../ui/particles.js'),'utf8');
function screen(gpu=true){
  const clock={frame:null,timer:null,cloud:0,overlay:0};
  const context=new Proxy({}, {get:()=>()=>({addColorStop(){}})});
  const {Field}=vm.runInNewContext(source+'\nParticles',{
    document:{hidden:false,createElement:()=>({getContext:()=>({
      createImageData:()=>({data:new Uint8Array(640*400*4)}),putImageData(){}
    })})},
    requestAnimationFrame(fn){assert.equal(clock.frame,null);clock.frame=fn;return 1},
    cancelAnimationFrame(){clock.frame=null},
    setTimeout(fn,ms){clock.timer={fn,ms};return 1},
    clearTimeout(){clock.timer=null},
    performance:{now:()=>clock.now||0}
  });
  const field=Object.assign(Object.create(Field.prototype),{
    canvas:{dataset:{}},ctx:context,graphics:{start(){clock.cloud++},draw(){}},
    time:0,frame:0,timer:0,last:0,lastDust:0,enabled:false,still:false,dirty:true,
    frameMs:0,nextAt:null,pulses:[],gpu,dpr:1,scene:{w:5760,h:2160,teams:[],core:{x:2880,y:1080,r:48},ambient:true}
  });
  field.tick=field.tick.bind(field);
  clock.step=ms=>{
    clock.now=ms;
    const fn=clock.frame;
    clock.frame=null;
    const before=field.last;
    if(fn)fn(ms);
    if(field.last!==before)clock.overlay++;
  };
  return {field,clock}
}

test('60 fps uses the same frame clock for dust and overlay at different refresh rates',()=>{
  for(const hz of [60,120,144]){
    const {field,clock}=screen(hz!==120);
    field.setFps(60);field.visible(true);
    for(let i=0;i<2*hz;i++)clock.step(500+i*1000/hz+Math.sin(i)*.24);
    assert.equal(clock.cloud,120,'clouds at '+hz+'Hz');
    assert.equal(clock.overlay,120);
    assert.equal(clock.timer,null);
  }
});
test('no burst after a stall or a pause, no render loop while motion is reduced',()=>{
  const {field,clock}=screen();
  field.setFps(60);field.visible(true);
  for(const t of [500,508,517,1234,1235,1238])clock.step(t);
  assert.equal(clock.cloud,3);
  field.visible(false);
  assert.equal(clock.frame,null);
  field.visible(true);clock.step(8000);
  assert.equal(clock.cloud,4);
  field.motion(true);clock.step(8018);
  assert.equal(clock.frame,null);
  field.motion(false);clock.step(8030);
  assert.equal(clock.cloud,6);
});
test('default board conserves power and a configured rate replaces the idle timer',()=>{
  const {field,clock}=screen();
  field.visible(true);clock.step(500);
  assert(clock.timer.ms>100);
  field.setFps(60);assert.equal(clock.timer,null);
  clock.step(517);clock.step(534);
  assert.equal(clock.cloud,3);
  for(const fps of [0,121,1.5,NaN])assert.throws(()=>field.setFps(fps),/Invalid board/);
});
