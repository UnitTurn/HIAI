'use strict';
const assert=require('node:assert/strict');
const path=require('node:path');

module.exports=async function checkCollaboration(page,f,tools){
  const {a,b,c,nav,byId,click,visible,hidden,frames,openSpace,shots,shotDir}=tools;
  const panel=page.locator('#collabDesk'),picker=page.locator('#collabProject');
  const messages=page.locator('#roomPosts'),topic=title=>page.locator('#roomList button').filter({hasText:title});
  const api=f.states.get(a).collab;
  const op=k=>page.locator('[data-c-action="'+k+'"]');
  const written=kind=>f.actions.filter(r=>r.payload.op===kind);
  const title=t=>page.locator('#roomHead h2').filter({hasText:t}).waitFor();
  const idle=async()=>{
    await page.waitForFunction(()=>!document.querySelector('#collabDesk').hasAttribute('aria-busy'));
    await frames(page)
  };
  const finish=async()=>{
    await click(page,'#collabSubmit');await hidden(page,'#collabEditor');await idle()
  };
  async function shot(name,selector='#collabDesk'){
    await frames(page);
    const node=page.locator(selector);
    assert.ok(await node.evaluate(el=>el.scrollWidth<=el.clientWidth+1),'panel overflow '+name);
    assert.doesNotMatch(await node.innerText(),/00000000-|Q:\\|夹具职责/);
    if(shots)await node.screenshot({path:path.join(shotDir,'collab-'+name+'.png'),animations:'disabled'})
  }
  async function preview(container,skill,match){
    const box=page.locator(container);
    await box.locator('.c-skills').fill(skill);
    await box.locator('.c-preview').click();
    await box.locator('.c-match-result strong').filter({hasText:match}).waitFor()
  }
  await openSpace(page);
  await click(page,nav('library'));await click(page,byId(a));
  assert.equal(f.requests.filter(r=>/discuss|capabilities/.test(r.route)).length,0);
  await page.locator('#inspector [data-cmd=collab]').focus();await page.keyboard.press('Enter');
  await title('离线导出');await idle();
  assert.equal(await picker.inputValue(),a);
  assert.equal(await messages.locator('.c-post').count(),3);
  assert.equal(written('ack').length,0);
  assert.match(await page.locator('#roomRead').innerText(),/未读 2/);
  await shot('room');
  await op('ack').click();await page.locator('#roomRead').filter({hasText:'签收至 #3 · 未读 0'}).waitFor();
  assert.equal(written('ack')[0].payload.through,3);
  await page.locator('#roomText').fill('保留未提交的草稿');
  api.add(api.rooms[0],'lead','同毫秒的后续意见');f.notify();
  await messages.locator('[data-seq="4"]').waitFor();
  assert.equal(await page.locator('#roomText').inputValue(),'保留未提交的草稿');
  assert.equal(written('ack').length,1);
  await click(page,'#roomSend');
  await messages.locator('[data-seq="5"]').waitFor();
  assert.equal(written('post').length,1);
  assert.ok(!('targets' in written('post')[0].payload));
  await page.locator('#roomRequest').check();
  assert.ok(await page.locator('#roomTargets [value="dev"]').isDisabled());
  await page.locator('#roomTargets [value="review"]').check();
  await page.locator('#roomText').fill('请补充一项边界条件');
  await click(page,'#roomSend');await messages.locator('[data-seq="6"]').waitFor();
  assert.deepEqual(written('request')[0].payload.targets,['@review']);
  assert.match(await page.locator('#collabNote').innerText(),/结果待确认/);
  await require('./delivery-fixture.cjs').checkNotices(page.locator('#collabNote'));
  assert.equal(await messages.locator('.c-post').count(),6);

  await topic('长记录').click();await title('长记录');
  assert.equal(await messages.locator('.c-post').count(),50);
  await op('more').click();await messages.locator('[data-seq="55"]').waitFor();
  assert.equal(await messages.locator('.c-post').count(),55);
  assert.equal(written('read').at(-1).payload.after,50);
  assert.equal(written('ack').length,1);
  await op('ack').click();await page.locator('#roomRead').filter({hasText:'签收至 #55 · 未读 0'}).waitFor();
  await topic('离线导出').click();await title('离线导出');
  await topic('长记录').click();await title('长记录');
  assert.equal(written('read').at(-1).payload.after,5);
  assert.equal(await messages.locator('.c-post').first().getAttribute('data-seq'),'6');
  await op('older').click();await messages.locator('[data-seq="1"]').waitFor();
  assert.equal(await messages.locator('.c-post').count(),55);
  assert.equal(written('read').at(-1).payload.limit,5);
  await op('close').click();await finish();
  await hidden(page,'#roomComposer');assert.match(await page.locator('#roomHead').innerText(),/已关闭/);
  await page.locator('#roomsTab').focus();await page.keyboard.press('ArrowRight');
  await visible(page,'.c-card');await idle();
  assert.equal(await page.locator('.c-card').count(),6);
  assert.equal(await page.locator('.c-card').filter({hasText:'文档编辑'}).locator('[data-edit]').count(),0);
  await shot('cards');
  await page.locator('.c-card').filter({hasText:'项目负责人'}).locator('[data-edit]').click();
  api.cards[0].version++;f.notify();
  await page.locator('#collabError').filter({hasText:'已变化'}).waitFor();
  assert.ok(await page.locator('#collabSubmit').isDisabled());
  await page.keyboard.press('Escape');
  await page.locator('.c-card').filter({hasText:'开发工程师'}).locator('[data-edit]').click();
  await page.locator('#collabForm [name=skills]').fill('Rust，SQLite，导出');
  await page.locator('#collabForm [name=capacity]').fill('4');await finish();
  assert.equal(written('set')[0].payload.version,3);
  assert.equal(written('set')[0].payload.capacity,4);
  assert.match(await page.locator('#abilityCards').innerText(),/导出/);
  await click(page,'#matchToggle');await preview('#cardMatch','未声明','暂无足够人选');
  await preview('#cardMatch','评审','@review');await shot('matching');
  await click(page,'#roomsTab');await title('离线导出');

  await click(page,'#newRoom');
  await page.locator('#collabForm [name=title]').fill('数据交付验收');
  await page.locator('[name=invite][value="lead"]').check();
  await page.locator('#inviteAuto').check();await preview('#inviteMatch','导出','@dev');
  assert.deepEqual(written('pick').at(-1).payload.exclude,['@lead']);
  await page.locator('#collabForm [name=task]').selectOption({index:1});
  await shot('create','#collabEditor');await finish();await title('数据交付验收');
  const created=written('create')[0].payload;
  assert.deepEqual(created.members,['@lead']);assert.deepEqual(created.skills,['导出']);assert.equal(created.count,1);
  assert.equal(created.task_id,f.states.get(a).desk.tasks[0].id);
  await op('task').click();await visible(page,'#taskDetail h3');
  assert.match(await page.locator('#taskDetail').innerText(),/导出预览/);
  await click(page,'#taskClose');
  await op('invite').click();await page.locator('#inviteAuto').check();await preview('#inviteMatch','评审','@review');
  await finish();await page.locator('#roomHead').filter({hasText:'@review'}).waitFor();
  assert.deepEqual(written('invite')[0].payload.skills,['评审']);
  await op('archive').click();await page.locator('[name=conclusion]').fill('先验证导出字段');
  await page.locator('[name=disagreements]').fill('保留排序差异');await page.locator('[name=next_steps]').fill('汇总三组样本');
  await finish();await visible(page,'.c-outcome');await hidden(page,'#roomComposer');
  assert.match(await messages.innerText(),/汇总三组样本/);
  await shot('archive');

  const release=f.hold(a,'/api/discuss'),held=page.waitForRequest(r=>r.url().endsWith('/api/discuss'));
  await click(page,'#collabRefresh');await held;
  await picker.selectOption(b);await page.locator('#roomList').filter({hasText:'还没有讨论'}).waitFor();
  release();await frames(page);
  assert.doesNotMatch(await panel.innerText(),/数据交付验收|排序差异/);
  await picker.selectOption(c);assert.match(await page.locator('#collabNote').innerText(),/已登记/);
  await picker.selectOption(a);await title('离线导出');
  await page.evaluate(()=>{
    const original=window.fetch;
    window.fetch=async(url,opts)=>{
      if(url==='/api/discuss'&&opts.method==='GET'){
        window.fetch=original;return new Response('',{status:403})
      }
      return original(url,opts)
    }
  });
  await click(page,'#collabRefresh');
  await page.locator('#collabNote.c-error').waitFor();
  assert.doesNotMatch(await panel.innerText(),/离线导出|复核/);
  await click(page,'#collabRefresh');await title('离线导出');
  await page.setViewportSize({width:360,height:812});await frames(page);
  await topic('离线导出').click();await title('离线导出');await shot('mobile');
  await click(page,'#roomBack');await click(page,'#cardsTab');await visible(page,'.c-card');await shot('mobile-cards');
  await page.keyboard.press('Escape');await hidden(page,'#collabDesk');
  await page.setViewportSize({width:1440,height:900});
  await click(page,'#inspector [data-cmd=tasks]');await visible(page,'#taskDetail h3');
  await click(page,'#taskNew');await click(page,'[data-assign=auto]');
  await page.locator('#taskTitle').fill('按技能评审离线导出');
  await page.locator('#taskCriteria').fill('提供复核结果');
  await preview('#taskMatch','不存在','暂无足够人选');assert.ok(await page.locator('#taskCommit').isDisabled());
  await preview('#taskMatch','导出','@dev');
  await shot('task','#taskEditor');
  await click(page,'#taskCommit');await hidden(page,'#taskEditor');
  await page.locator('#taskDetail h3').filter({hasText:'按技能评审'}).waitFor();
  assert.match(await page.locator('#taskDetail').innerText(),/按技能指派依据/);
  assert.match(await page.locator('#taskDetail .task-people').innerText(),/负责人\s+@dev/);
  assert.equal(written('create').at(-1).payload.to,'auto');
  assert.deepEqual(written('create').at(-1).payload.skills,['导出']);
  await click(page,'#taskClose');
  await click(page,'[data-open="'+a+'"]');await visible(page,'#teamView');
  await click(page,'#edit');await visible(page,'#builder');
  const checkDeclaration=async()=>{
    await page.locator('#name').fill('合成工作台');
    await click(page,'#source');
    const text=await page.locator('#toml').inputValue();
    assert.match(text,/skills = \["File Skill","导出预览"\]/);
    assert.match(text,/capacity = 6/);
    assert.doesNotMatch(text,/capacity = 4/)
  };
  await checkDeclaration();
  await click(page,'#design');await visible(page,'#builder');await checkDeclaration();
  await page.keyboard.press('Escape');
  assert.equal(f.actions.filter(r=>r.payload.action==='save').length,0);
  await click(page,'#teamCollab');await title('离线导出');
  await click(page,'#collabClose')
};
