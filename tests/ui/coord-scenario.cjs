'use strict';
const assert=require('node:assert/strict');
const path=require('node:path');

module.exports=async function coordination(page,f,t){
  const {a,b,c,nav,byId,click,visible,hidden,frames,openSpace,shots,shotDir}=t;
  const sample=f.states.get(a).coord,picker=page.locator('#coordProject');
  const body=page.locator('#coContent'),desk=page.locator('#coordDesk');
  const record=label=>body.locator('[data-memory]').filter({hasText:label});
  const edit=key=>page.locator('#coForm [name="'+key+'"]');
  const write=kind=>f.actions.filter(r=>r.route==='/api/coord'&&r.payload.op===kind);
  const pathOf=req=>new URL(req.url()).pathname;
  const action=kind=>page.locator('#coordDesk [data-co="'+kind+'"]');
  const idle=async()=>{await page.waitForFunction(()=>!document.querySelector('#coContent').hasAttribute('aria-busy'));await frames(page)};
  const waitBody=async text=>{await body.filter({hasText:text}).waitFor();await idle()};
  const finish=async()=>{await click(page,'#coSubmit');await hidden(page,'#coordEditor');await idle()};
  const shot=async(name,selector='#coordDesk')=>{
    await frames(page);
    const node=page.locator(selector);
    assert.ok(await node.evaluate(el=>el.scrollWidth<=el.clientWidth+1),'overflow at '+name);
    assert.doesNotMatch(await node.innerText(),/00000000-|Q:\\|夹具职责/);
    if(shots)await node.screenshot({path:path.join(shotDir,'coord-'+name+'.png'),animations:'disabled'})
  };
  await openSpace(page);await click(page,nav('library'));await click(page,byId(a));
  assert.equal(sample.reads.length,0);
  await page.locator('#inspector [data-cmd=coord]').focus();await page.keyboard.press('Enter');
  await waitBody('所有导出使用');await shot('memory');
  assert.equal(await picker.inputValue(),a);
  await record('默认展示').click();assert.equal(await action('revise').count(),0);
  await page.locator('#coQuery').fill('表头');await page.keyboard.press('Enter');
  await waitBody('保留旧版别名');assert.equal(await body.locator('.co-record').count(),1);
  await click(page,'#coNew');
  await edit('scope').selectOption('role');
  await edit('target').selectOption('@dev');
  assert.equal(await edit('target').locator('[value="@writer"]').count(),0);
  await edit('title').fill('导出验证说明');
  await edit('text').fill('正文 <strong>只作为文本</strong>');
  await edit('source').fill('示例规范 · 第二节');await shot('compose','#coordEditor');
  await page.evaluate(()=>{
    const original=window.fetch;
    window.fetch=async(url,opts)=>{
      const res=await original(url,opts);
      if(url==='/api/coord'&&opts?.method==='POST'){window.fetch=original;throw new TypeError('lost receipt')}
      return res
    }
  });
  await click(page,'#coSubmit');await visible(page,'#coError');
  await finish();await waitBody('导出验证说明');
  assert.equal(write('remember').length,2);
  assert.equal(write('remember')[0].payload.key,write('remember')[1].payload.key);
  assert.equal(write('remember')[0].payload.role,'@dev');
  assert.equal(await body.locator('.co-body strong').count(),0);
  await action('revise').click();await edit('text').fill('新版本 · 验证通过');await finish();
  await waitBody('新版本 · 验证通过');
  await action('history').click();await visible(page,'#coVersions article');
  assert.match(await page.locator('#coVersions').innerText(),/只作为文本/);
  await action('revoke').click();await edit('reason').fill('已废弃');await finish();
  await waitBody('已撤销');assert.doesNotMatch(await body.innerText(),/验证通过|只作为文本/);
  await page.locator('#coScope').selectOption('');await waitBody('兼容历史表头');
  await record('兼容历史表头').click();await action('revise').click();
  const old=sample.items.find(m=>m.title==='兼容历史表头');
  Object.assign(old,{state:'stale',allowed:['history'],version:old.version+1});f.notify();
  await hidden(page,'#coordEditor');await waitBody('已失效');
  assert.doesNotMatch(await desk.textContent(),/保留旧版别名/);
  await record('导出文件').click();await action('revise').click();
  await edit('text').fill('不应覆盖已更新的版本');
  await page.evaluate(()=>{
    const original=window.fetch;
    window.fetch=async(url,opts)=>{
      if(url==='/api/coord'&&opts.method==='POST'){
        window.fetch=original;
        return new Response(JSON.stringify({error:'版本已变化，请刷新后重试。'}),{status:409})
      }
      return original(url,opts)
    }
  });
  await finish();await page.locator('#coNotice').filter({hasText:'版本已变化'}).waitFor();
  assert.doesNotMatch(await desk.textContent(),/不应覆盖/);
  await page.locator('#coMemories').focus();await page.keyboard.press('ArrowRight');
  await waitBody('当前上下文');
  await page.locator('#coTask').selectOption(sample.task.id);await waitBody('移动端验收范围');
  await shot('context');
  await page.locator('#coBudget').fill('1');await click(page,'#coApply');
  await waitBody('已截断');assert.equal(await action('next').count(),0);
  assert.equal(await body.locator('.co-layer .co-body').first().textContent(),'🧭');
  await page.locator('#coBudget').fill('2400');await click(page,'#coApply');await waitBody('移动端验收范围');
  await action('next').click();await waitBody('增量');
  assert.doesNotMatch(await body.innerText(),/移动端验收范围/);
  assert.match(await body.innerText(),/任务要求/);
  const baseline=sample.reads.at(-1).after;
  await page.locator('#coBudget').fill('1');await click(page,'#coApply');await waitBody('已截断');
  assert.equal(sample.reads.at(-1).after,baseline);assert.equal(await action('next').count(),0);
  await page.locator('#coBudget').fill('2400');await click(page,'#coApply');await waitBody('增量');
  assert.equal(sample.reads.at(-1).after,baseline);
  await click(page,'#coReports');await waitBody('筛选条件');
  assert.equal(await body.locator('[data-answer]').count(),1);
  await shot('pending');
  await body.locator('[data-answer]').click();await edit('answer').fill('保留筛选条件，返回列表时恢复选择。');
  await finish();await waitBody('暂无待答复');
  assert.match(await page.locator('#coNotice').textContent(),/待确认/);
  await require('./delivery-fixture.cjs').checkNotices(page.locator('#coNotice'));
  assert.equal(write('answer').length,1);
  await page.locator('#coTask').selectOption(sample.task.id);await waitBody('恢复选择');
  assert.equal(await body.locator('[data-answer]').count(),0);
  await shot('reports');
  for(let i=0;i<9;i++)sample.log('task.start',{id:sample.task.id,task_id:sample.task.id},'dev');
  await click(page,'#coEvents');await visible(page,'.co-events li');
  const last=await body.locator('.co-events li>small').last().innerText();
  await action('next').click();await idle();
  assert.equal(sample.reads.at(-1).after,last.slice(1));
  assert.doesNotMatch(await body.innerText(),/验证通过|只作为文本|筛选条件/);
  await action('next').click();await waitBody('当前没有可见事件');
  sample.log('task.approve',{id:sample.task.id,task_id:sample.task.id},'operator');f.notify();
  await waitBody('验收通过');assert.equal(await body.locator('.co-events li').count(),1);
  const release=f.hold(a,'/api/coord');
  const request=page.waitForRequest(r=>pathOf(r)==='/api/coord');
  await click(page,'#coMemories');await request;
  await picker.selectOption(b);await waitBody('暂无可见记忆');release();await frames(page);
  assert.doesNotMatch(await desk.innerText(),/导出文件/);
  await picker.selectOption(c);await waitBody('当前项目不可用');
  assert.ok(await page.locator('#coNew').isDisabled());
  await picker.selectOption(a);await waitBody('导出文件');
  await page.evaluate(()=>{
    const original=window.fetch;
    window.fetch=async(url,opts)=>{
      if(String(url).startsWith('/api/coord?')){
        window.fetch=original;return new Response('',{status:403})
      }
      return original(url,opts)
    }
  });
  await click(page,'#coordRefresh');await waitBody('暂时无法显示');
  assert.doesNotMatch(await desk.textContent(),/导出文件|默认展示/);
  await click(page,'#coordRefresh');await waitBody('导出文件');
  await page.setViewportSize({width:360,height:812});
  await shot('mobile');await record('导出文件').click();await shot('mobile-detail');
  await action('back').click();await visible(page,'#coList');
  await click(page,'#coContext');await waitBody('当前上下文');await shot('mobile-context');
  await page.keyboard.press('Escape');await hidden(page,'#coordDesk');
  await page.setViewportSize({width:1440,height:900});
  await click(page,'#inspector [data-cmd=tasks]');await visible(page,'#taskDetail h3');
  await click(page,'#taskDetail [data-open-coord=context]');await waitBody('当前上下文');
  assert.equal(await page.locator('#coTask').inputValue(),f.states.get(a).desk.tasks[0].id);
  await click(page,'#coordClose');await click(page,'#taskClose');
  assert.ok(f.actions.every(r=>r.route==='/api/coord'&&['remember','revise','revoke','answer'].includes(r.payload.op)))
};
