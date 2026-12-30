'use strict';
const assert=require('node:assert/strict');
const {randomUUID}=require('node:crypto');
const path=require('node:path');

module.exports=async function escalation(page,f,t){
  const {a,b,nav,byId,click,visible,hidden,frames,openSpace,shots,shotDir}=t;
  const route='/api/escalation',project=f.states.get(a);
  const desk=page.locator('#opsDesk'),button=page.locator('#opsOpen'),list=page.locator('#opsList');
  const now=Date.now(),hour=3600000;
  const row=(code,state,rounds,patch={})=>({
    id:randomUUID(),code,state,rounds,count:1,reason:null,route:null,
    target_pinned:true,first_ms:now-3*hour,last_ms:now,closed_ms:null,...patch
  });
  const sample=(incidents,changes={})=>{
    const open=incidents.filter(i=>i.state!=='closed');
    return {active:open.length,closed:incidents.length-open.length,
      blocked:open.filter(i=>i.state==='blocked').length,
      escalated:open.filter(i=>i.state==='escalated').length,
      max_rounds:Math.max(0,...open.map(i=>i.rounds)),last_hour_ms:now,
      incidents,omitted:0,...changes}
  };
  const change=value=>{project.escalation=value;f.health()};
  const has=async term=>list.filter({hasText:term}).waitFor();
  const shot=async name=>{
    await frames(page);
    assert.ok(await desk.evaluate(el=>el.scrollWidth<=el.clientWidth+1));
    assert.ok(await list.evaluate(el=>el.scrollWidth<=el.clientWidth+1));
    assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1));
    if(shots)await desk.screenshot({path:path.join(shotDir,'escalation-'+name+'.png'),animations:'disabled'})
  };
  const responseFor=id=>page.waitForResponse(res=>res.url().endsWith(route)&&res.request().headers()['x-hiai-project']===id);
  await openSpace(page);
  assert.ok(!f.requests.some(r=>r.route===route));
  project.escalation=sample([],{last_hour_ms:null});
  await click(page,nav('library'));await click(page,byId(a));
  await visible(page,'#opsOpen');await button.focus();
  await page.keyboard.press('Enter');await has('等待首轮巡检');
  const backlog=row('backlog','watching',1,{count:11});
  change(sample([backlog]));await has('观察中');
  assert.match(await button.innerText(),/最长连续 1 轮/);
  const first=backlog.id.replaceAll('-','').slice(0,12);
  assert.ok((await list.textContent()).includes(first));
  const pending={...backlog,state:'pending',reason:'persistent',rounds:2};
  change(sample([pending]));await has('等待升级');
  // One alert for two incidents. An acknowledgement changes the project,
  // not necessarily health.json, so exercise the ordinary SSE update too.
  const siblings=[{...pending,count:27,reason:'worsened'},row('offline','escalated',2,{reason:'persistent'})];
  const pair=receipt=>sample(siblings.map(item=>({...item,state:'escalated',
    route:'hook_signal',delivery_state:'pending',receipt_state:receipt})));
  const badges=list.locator('[data-receipt]');
  change(pair('unread'));await has('等待收件端领取');
  assert.deepEqual(await badges.allTextContents(),['未签收','未签收']);
  await list.focus();
  for(const [state,name] of [['read','已签收'],['replied','已答复']]){
    project.escalation=pair(state);
    f.notify();await has(name);
    assert.deepEqual(await badges.allTextContents(),[name,name]);
    assert.deepEqual(await list.locator('.ops-path code').allTextContents(),['hook_signal','hook_signal']);
    assert.deepEqual(await list.locator('.ops-name span').allTextContents(),['已发起升级','已发起升级']);
    assert.equal(await list.locator('.ops-route[data-phase=pending]').count(),2);
    assert.doesNotMatch(await desk.innerText(),/等待|未签收|重发|重复发送|重新发送/);
    assert.ok(await list.evaluate(el=>el===document.activeElement));
    if(state==='read')await shot('receipt')
  }
  await page.setViewportSize({width:320,height:640});await shot('receipt-mobile');
  change(sample([{...pending,state:'escalated',route:'delivery_unknown',receipt_state:'read'}]));
  await has('delivery_unknown');
  assert.equal(await badges.innerText(),'已签收');
  assert.doesNotMatch(await list.innerText(),/待确认|重发|重复发送|未签收/);
  change(sample([{...pending,state:'escalated',route:'hook_signal'},
    {...siblings[1],route:'read',receipt_state:'private-source'}]));
  await has('签收状态未知');
  assert.deepEqual(await badges.allTextContents(),['签收状态未知','签收状态未知']);
  assert.doesNotMatch(await list.innerText(),/private-source|已签收|已答复|未签收/);
  await page.setViewportSize({width:1440,height:900});
  const recovering={...pending,state:'blocked',count:27,reason:'worsened',
    blocked_reason:'local_busy',retry_count:0,retry_at_ms:now+2000};
  change(sample([recovering]));await has('本机暂忙');
  assert.match(await list.innerText(),/本轮核验重试 0 次/);
  const retry={...recovering,retry_count:2,retry_at_ms:now+15000};
  const unresolved=row('offline','blocked',2,{reason:'persistent',blocked_reason:'outcome_unknown'});
  change(sample([retry,unresolved]));await has('本轮核验重试 2 次');
  assert.match(await list.innerText(),/提交结果待确认[\s\S]*请勿重发/);
  assert.doesNotMatch(await list.innerText(),/已签收|已送达|重新发送/);
  assert.equal(await list.locator('time').count(),1);
  assert.equal(await list.locator('time').innerText(),await page.evaluate(ms=>stamp(ms,true),retry.retry_at_ms));
  assert.equal(await list.locator('.ops-times code').first().innerText(),'#'+first);
  assert.match(await button.innerText(),/最长连续 2 轮/);
  await shot('recheck');
  await page.setViewportSize({width:320,height:640});
  await shot('recheck-mobile');
  change(sample([{...retry,blocked_reason:'local_unavailable',retry_at_ms:null,retry_count:5}]));
  await has('本机暂不可用');
  assert.match(await list.innerText(),/暂无下次核验时间/);
  assert.equal(await list.locator('time').count(),0);
  const causes=[
    ['missing_target','缺少升级目标'],['target_invalid','原目标已失效'],
    ['ticket_conflict','升级记录冲突'],['evidence_unavailable','原始依据不足']
  ];
  change(sample(causes.map(([blocked_reason])=>row('delivery','blocked',2,{blocked_reason}))));
  await has('升级记录冲突');
  assert.deepEqual(await list.locator('.ops-block strong').allTextContents(),causes.map(([,name])=>name));
  change(sample([{...retry,blocked_reason:'<private-source>',retry_count:'private-source',
    retry_at_ms:'private-source',ticket:'private-source',error:'private-source'}]));
  await has('受阻原因待核对');
  assert.doesNotMatch(await desk.innerText(),/private-source|核验重试|计划核验/);
  change(sample([{...pending,state:'blocked'}]));await frames(page);
  assert.doesNotMatch(await list.innerText(),/本机暂忙|原目标已失效/);
  await page.setViewportSize({width:1440,height:900});
  const ongoing={...retry,state:'escalated',route:'delivery_unknown',delivery_state:'unknown',receipt_state:'unknown'};
  const blocked=row('blocker','blocked',0,{reason:'critical',target_pinned:false});
  const closed=row('offline','closed',1,{closed_ms:now-hour});
  const full=sample([ongoing,blocked,closed]);
  change(full);await has('送达结果待确认');
  assert.match(await list.innerText(),/核验重试 2 次/);
  assert.doesNotMatch(await list.innerText(),/计划核验|本机暂忙/);
  assert.match(await list.innerText(),/未能锁定.*@lead/);
  assert.match(await list.innerText(),/0 轮/);
  assert.doesNotMatch(await list.innerText(),/已签收/);
  assert.deepEqual(await desk.locator('#opsTotals b').allTextContents(),['2','1','1','1']);
  await shot('desktop');
  await page.setViewportSize({width:360,height:760});
  await list.focus();await shot('mobile');
  await page.setViewportSize({width:320,height:640});
  change(sample([{...ongoing,route:'codex_queued',delivery_state:'host'}]));
  await has('Codex 已排队');
  assert.equal(await list.locator('.ops-route').getAttribute('data-phase'),'host');
  assert.doesNotMatch(await list.innerText(),/已签收/);
  assert.match(await button.innerText(),/已发起 1/);
  await shot('compact');
  change(sample([{...ongoing,route:'read',delivery_state:'unknown'}]));
  await has('状态不可用');
  assert.doesNotMatch(await list.innerText(),/已签收/);
  const closedAgain={...ongoing,state:'closed',closed_ms:now};
  const later=row('backlog','watching',1);
  change(sample([later,closedAgain],{omitted:2}));await has('另有 2 个事件');
  assert.doesNotMatch(await list.innerText(),/计划核验|本机暂忙/);
  assert.equal(await list.locator('li').count(),2);
  assert.notEqual(await list.locator('.ops-times code').first().innerText(),'#'+first);
  assert.equal(await list.locator('[data-stage=closed] .ops-times code').innerText(),'#'+first);
  assert.ok(await list.evaluate(el=>el===document.activeElement));
  change(sample([row('private-source','escalated',2,{id:'private-source',reason:'private-source',route:'private-source'})]));
  await has('状态不可用');
  assert.doesNotMatch(await desk.innerText(),/private-source/);
  await page.keyboard.press('Escape');await hidden(page,'#opsDesk');
  assert.ok(await button.evaluate(el=>el===document.activeElement));

  // Hold a real response from the old grant until the other project is visible.
  const release=f.hold(a,route),late=responseFor(a);
  const received=page.waitForRequest(req=>req.url().endsWith(route));
  change(full);await received;
  const other=responseFor(b);
  await click(page,byId(b));await other;
  release();await late;await frames(page);
  assert.ok(await button.isHidden());assert.equal(await list.textContent(),'');
  await click(page,byId(a));await visible(page,'#opsOpen');
  await button.click();await has('升级受阻');
  project.returnProject=b;
  f.health();await hidden(page,'#opsDesk');assert.ok(await button.isHidden());
  delete project.returnProject;
  change(sample([]));await visible(page,'#opsOpen');
  await button.click();await has('当前无未结事件');
  change(null);await hidden(page,'#opsDesk');assert.equal(await list.textContent(),'');
  change(full);await visible(page,'#opsOpen');await button.click();await has('升级受阻');
  const before=f.requests.filter(r=>r.route==='/api/projects').length;
  const done=responseFor(a);f.health();await done;await frames(page);
  assert.equal(f.requests.filter(r=>r.route==='/api/projects').length,before);
  assert.equal(f.actions.length,0);
  f.disconnect();await hidden(page,'#opsDesk');
  assert.equal(await list.textContent(),'');assert.ok(await button.isHidden())
};
