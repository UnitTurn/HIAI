'use strict';
const assert=require('node:assert/strict');
const path=require('node:path');

module.exports=async function taskScenario(page,f,tools){
  const {a,b,c,nav,byId,click,visible,hidden,frames,openSpace,shots,shotDir}=tools;
  const desk=page.locator('#taskDesk'),picker=page.locator('#taskProject'),detail=page.locator('#taskDetail');
  const actions=page.locator('#taskActions'),commit=page.locator('#taskCommit');
  const row=title=>page.locator('#taskTree .task-row').filter({hasText:title});
  const operation=op=>actions.locator('[data-task-op="'+op+'"]');
  const data=f.states.get(a).desk;
  const selected=title=>detail.locator('h3').filter({hasText:title}).waitFor();
  async function select(title){await row(title).click();await selected(title);await frames(page)}
  async function shot(name){
    await frames(page);
    for(const el of [desk,page.locator('#taskDetail'),page.locator('#taskTree')]){
      assert.ok(await el.evaluate(e=>e.scrollWidth<=e.clientWidth+1),'overflow at '+name)
    }
    if(shots)await desk.screenshot({path:path.join(shotDir,'tasks-'+name+'.png'),animations:'disabled'})
  }
  const refreshState=async(state)=>{
    Object.assign(data.tasks[0],state);data.tasks[0].version++;f.notify();
    await detail.locator('.task-kicker').filter({hasText:'版本 '+data.tasks[0].version}).waitFor()
  };
  const finish=async()=>{
    await commit.click();await hidden(page,'#taskEditor');
    await page.waitForFunction(()=>!document.getElementById('taskDesk').hasAttribute('aria-busy'));
    await frames(page)
  };
  const taskRequest=()=>page.waitForRequest(r=>new URL(r.url()).pathname==='/api/tasks');
  await openSpace(page);
  await click(page,nav('library'));await click(page,byId(a));
  assert.equal(f.requests.filter(r=>r.route==='/api/tasks').length,0);
  await page.locator('#inspector [data-cmd=tasks]').focus();await page.keyboard.press('Enter');
  await selected('导出预览');assert.equal(await picker.inputValue(),a);
  assert.equal(await row('移动端协作流程').count(),1);
  assert.equal(await page.locator('#taskTree .depth-1').count(),3);
  assert.match(await detail.innerText(),/常规导出/);
  assert.ok(await operation('approve').isEnabled());
  assert.equal(await desk.locator('[data-task-op=accept],[data-task-op=start],[data-task-op=submit]').count(),0);
  await page.locator('.task-history summary').focus();await page.keyboard.press('Enter');
  await visible(page,'.task-history[open]');await shot('review');
  await click(page,'[data-filter-task=handoff]');
  assert.equal(await operation('approve').count(),0,'filtered-out task still actionable');
  await select('校对窄屏');
  assert.match(await detail.innerText(),/仅受邀角色 @review/);
  assert.match(await detail.innerText(),/接手后可由新负责人再移交/);
  assert.equal(await operation('approve').count(),0);
  await click(page,'[data-filter-task=all]');await shot('handoff');
  await select('完成窄屏回归');assert.match(await detail.innerText(),/等待依赖项/);
  await detail.locator('[data-task]').filter({hasText:'校对窄屏'}).click();
  await selected('校对窄屏');
  await page.locator('#taskSearch').fill('@writer');assert.equal(await row('整理交互').count(),1);
  await page.locator('#taskSearch').fill('');await select('导出预览');
  await operation('approve').click();await visible(page,'#taskEditor');
  await refreshState({state:'working',allowed:['cancel']});
  assert.ok(await commit.isDisabled());assert.match(await page.locator('#taskFormError').innerText(),/已变化/);
  await page.keyboard.press('Escape');assert.equal(f.actions.length,0);
  await refreshState({state:'review',allowed:['approve','rework','cancel','takeover']});
  await click(page,'#taskNew');await page.locator('#taskOwner').selectOption('dev');
  const mate=data.members.find(m=>m.role==='dev');
  mate.mode='managed';f.notify();
  await page.locator('#taskFormError').filter({hasText:'已变化'}).waitFor();
  assert.ok(await commit.isDisabled(),'changed execution mode accepted an old draft');
  await page.keyboard.press('Escape');mate.mode='native';
  await refreshState({state:'review'});
  await operation('rework').click();await page.locator('#taskReason').fill('补交空表证据');await finish();
  assert.match(await detail.innerText(),/补交空表证据/);
  await require('./delivery-fixture.cjs').checkNotices(page.locator('#taskFeedback'));
  assert.equal(f.actions.at(-1).payload.op,'rework');
  await refreshState({state:'review',allowed:['approve','rework']});
  await operation('approve').click();await finish();
  assert.match(await detail.innerText(),/已通过验收/);
  await select('重新核对');assert.match(await detail.innerText(),/需要恢复责任/);
  await operation('takeover').click();await page.locator('#taskOwner').selectOption('review');
  await page.locator('#taskReason').fill('原绑定已变更');await finish();
  assert.equal(f.actions.at(-1).payload.to,'@review');assert.match(await detail.innerText(),/@review/);
  await operation('cancel').click();await page.locator('#taskReason').fill('样本已完成');await finish();
  assert.match(await detail.innerText(),/已取消/);

  // A delayed read from the previous project cannot restore old data.
  const release=f.hold(a,'/api/tasks'),loading=taskRequest();
  await click(page,'#taskRefresh');await loading;
  await picker.selectOption(b);
  await page.locator('#taskTree').filter({hasText:'暂无任务'}).waitFor();
  release();await frames(page);
  assert.doesNotMatch(await desk.innerText(),/导出预览/);await shot('empty');
  await picker.selectOption(c);assert.match(await desk.innerText(),/启动团队/);
  assert.ok(await page.locator('#taskNew').isDisabled());
  await picker.selectOption(b);await page.locator('#taskTree').filter({hasText:'暂无任务'}).waitFor();
  await click(page,'#taskNew');await visible(page,'#taskEditor');
  assert.equal(await page.locator('#taskOwner option[value=offline]').count(),0);
  await page.locator('#taskOwner').selectOption('writer');
  assert.match(await page.locator('#taskManaged').innerText(),/独立后台.*费用/);
  await page.locator('#taskTitle').fill('交付检查 <em>样本</em>');
  await page.locator('#taskCriteria').fill('复核示例的完整性');
  await page.locator('#taskContext').fill('合成数据，不连接真实服务。');
  if(shots)await page.locator('#taskEditor').screenshot({path:path.join(shotDir,'tasks-create.png'),animations:'disabled'});
  await page.evaluate(()=>{
    const original=window.fetch;
    let attempt=0;
    window.fetch=async(url,options)=>{
      if(url==='/api/tasks'&&options?.method==='POST'){
        attempt++;
        if(attempt===1)return new Response(JSON.stringify({error:'校验未通过，请修改后再提交。'}),{status:409});
        if(attempt===2){await original(url,options);throw new TypeError('lost receipt')}
        window.fetch=original
      }
      return original(url,options)
    }
  });
  await commit.click();
  await page.locator('#taskFormError').filter({hasText:'校验未通过'}).waitFor();
  await commit.click();
  await page.locator('#taskFormError').filter({hasText:'未收到操作回执'}).waitFor();
  const resume=f.hold(b,'/api/tasks'),queued=taskRequest();
  await commit.click();await queued;assert.ok(await commit.isDisabled());
  await page.keyboard.press('Enter');resume();
  await hidden(page,'#taskEditor');await selected('交付检查');
  const writes=f.actions.filter(r=>r.payload.op==='create');
  assert.equal(writes.length,2);assert.equal(writes[0].payload.key,writes[1].payload.key);
  assert.equal(f.states.get(b).desk.tasks.length,1);
  assert.equal(await detail.locator('em').count(),0);
  assert.match(await detail.innerText(),/等待独立后台执行/);
  assert.match(await page.locator('#taskFeedback').innerText(),/没有重复创建/);
  await picker.selectOption(a);await selected('移动端协作流程');
  await page.setViewportSize({width:360,height:812});await shot('mobile');
  await select('校对窄屏');await shot('mobile-detail');
  await click(page,'#taskBack');await visible(page,'#taskSearch');
  await page.keyboard.press('Escape');await hidden(page,'#taskDesk');
  await page.setViewportSize({width:1440,height:900});await click(page,'[data-open="'+a+'"]');
  await click(page,'#teamTasks');await selected('移动端协作流程');await click(page,'#taskClose');
  assert.ok(f.actions.every(r=>r.route==='/api/tasks'&&['rework','approve','takeover','cancel','create'].includes(r.payload.op)))
};
