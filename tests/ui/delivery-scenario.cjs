'use strict';
const assert=require('node:assert/strict');
const path=require('node:path');

module.exports=async function delivery(page,f,tools){
  const {a,b,nav,click,visible,frames,trafficAfter,openSpace,enterTeam,status,shots,shotDir}=tools;
  const chat=page.locator('#messages'),history=page.locator('#history');
  const row=(container,text)=>container.locator(container===chat?'.bubble':'.record').filter({hasText:text});
  const meta=(container,text)=>row(container,text).locator('.delivery-meta');
  const shot=async name=>{
    await frames(page);
    const box=name.includes('history')?history:chat;
    assert.ok(await box.evaluate(el=>el.scrollWidth<=el.clientWidth+1),'content overflow: '+name);
    assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1),'page overflow: '+name);
    if(shots)await page.locator(name.includes('history')?'#logView':'.chat').screenshot({
      path:path.join(shotDir,'delivery-'+name+'.png'),animations:'disabled'
    })
  };
  const add=(title,route,mode,batch_size=1,truncated=false)=>{
    f.append(a,'operator','lead',title,{kind:route==='silent'?'info':'question',route});
    const m=f.states.get(a).snap.messages.at(-1);
    if(mode)m.delivery={mode,batch_size,truncated};
    return m
  };
  await openSpace(page);
  f.nativePhase('lead','ready','active');
  const legacy=add('之前的讨论记录','hook_pending');
  add('补充说明已归档','silent');
  const ref=add('请按编号查看补充材料。','delivery_unknown','reference');
  const direct=add('请核对本轮交付清单。','codex_queued','direct',3);
  const context=add('请确认讨论结论是否可执行。','hook_notice','prefetch',3,true);
  await trafficAfter(f,page,a);
  await enterTeam(page,a,'lead');
  await meta(chat,context.body).waitFor();
  const baseline=(await status(page)).events.length;
  assert.equal(await meta(chat,legacy.body).count(),0);
  assert.match(await row(chat,'补充说明').innerText(),/静默/);
  assert.doesNotMatch(await row(chat,'补充说明').innerText(),/待签收|未签收|已签收|合并/);
  assert.match(await row(chat,ref.body).innerText(),/引用降级[\s\S]*通知结果待确认/);
  assert.doesNotMatch(await meta(chat,ref.body).innerText(),/合并|已截断/);
  assert.match(await meta(chat,direct.body).innerText(),/正文直达[\s\S]*合并 3 条[\s\S]*未签收/);
  assert.match(await meta(chat,context.body).innerText(),/上下文预取[\s\S]*已截断[\s\S]*未签收/);
  assert.equal(await chat.locator('.delivery-meta').count(),3);
  await trafficAfter(f,page,a,()=>{direct.read_at=Date.now()});
  await meta(chat,direct.body).filter({hasText:'已签收'}).waitFor();
  assert.doesNotMatch(await row(chat,direct.body).innerText(),/等待接收/);
  assert.doesNotMatch(await meta(chat,context.body).innerText(),/已签收/);
  assert.equal((await status(page)).events.length,baseline,'receipt emitted a new signal');
  await shot('chat');
  await click(page,nav('log'));await visible(page,'#logView');await click(page,'[data-filter=messages]');
  await meta(history,direct.body).waitFor();await shot('history');
  assert.equal(await meta(history,direct.body).textContent(),await meta(chat,direct.body).textContent());
  assert.equal(await meta(history,legacy.body).count(),0);
  await trafficAfter(f,page,a,()=>{ref.delivery={mode:'direct',batch_size:1,truncated:false}});
  await meta(history,ref.body).filter({hasText:'正文直达'}).waitFor();
  assert.doesNotMatch(await meta(history,ref.body).textContent(),/引用降级|已签收/);
  assert.equal((await status(page)).events.length,baseline);
  await page.setViewportSize({width:360,height:812});await shot('mobile-history');
  await click(page,nav('team'));await visible(page,'#teamView');
  await chat.evaluate(el=>{el.scrollTop=el.scrollHeight});
  await shot('mobile-chat');
  await page.setViewportSize({width:1440,height:900});
  await trafficAfter(f,page,a,()=>f.append(a,'lead','operator','清单已复核。',{parent:direct.id}));
  await meta(chat,direct.body).filter({hasText:'已回复'}).waitFor();
  assert.match(await meta(chat,direct.body).innerText(),/已签收/);
  assert.equal(await meta(chat,context.body).count(),1);
  await click(page,nav('library'));
  f.append(b,'operator','lead','另一项目中的旧消息',{route:'hook_pending'});
  f.states.get(b).snap.messages.at(-1).id=direct.id;
  await click(page,'[data-open="'+b+'"]');await row(chat,'另一项目中的旧消息').waitFor();
  assert.equal(await chat.locator('.delivery-meta').count(),0);
  assert.equal(f.actions.length,0,'rendering delivery must never send or acknowledge a message')
};
