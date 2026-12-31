// Optional local integration test. Set HIAI_BROWSER and install playwright-core separately.
'use strict';
const { chromium } = require('playwright-core');
const { spawn,execFileSync } = require('node:child_process');
const { once }=require('node:events');
const fs=require('node:fs'),path=require('node:path'),os=require('node:os');
const assert=require('node:assert/strict');
const bin=path.resolve(process.env.HIAI_TEST_BINARY||'target/debug/hiai'+(process.platform==='win32'?'.exe':''));
const root=fs.mkdtempSync(path.join(os.tmpdir(),'hiai-ui-test-'));
const env={...process.env,HIAI_HOME:path.join(root,'slim')};
const children=[];
async function serve(view){
  const child=spawn(bin,[view,'--no-open'],{env,windowsHide:true});children.push(child);
  const line=await Promise.race([once(child.stdout,'data').then(([line])=>String(line).trim()),once(child,'exit').then(()=>{throw Error('local viewer stopped')})]);
  const url=new URL(line);
  assert.equal(url.hostname,'127.0.0.1');return url
}
async function screenshot(page,name){
  if(process.env.HIAI_TEST_SCREEN)await page.screenshot({path:path.join(process.env.HIAI_TEST_SCREEN,name+'.png')})
}
async function exercise(browser){
  const board=await serve('board'),app=await serve('ui');
  assert.notEqual(app.hash,board.hash);
  const errors=[];
  const watch=async (url,width=1240)=>{
    const page=await browser.newPage({viewport:{width,height:840}});page.setDefaultTimeout(7000);
    page.on('pageerror',e=>errors.push(e.message));await page.goto(url.href);return page
  };
  const auth={Authorization:'Bearer '+board.hash.slice(1)};
  assert.equal((await fetch(board.origin+'/api/board')).status,401);
  assert.equal((await fetch(board.origin+'/api/state',{headers:auth})).status,404);
  assert.equal((await fetch(app.origin+'/api/state',{headers:auth})).status,401);
  assert.equal((await fetch(board.origin+'/api/init',{headers:auth,method:'POST'})).status,404);
  const canvas=await watch(board);
  await canvas.waitForSelector('body[data-state=live][data-fps="60"]');
  const page=await watch(app);
  await page.waitForSelector('#empty:not([hidden])');
  await screenshot(page,'empty');
  await page.click('#first');
  const project=path.join(root,'demo');fs.mkdirSync(project);
  await page.fill('input[name=root]',project);
  await page.fill('#create input[name=name]','云港');
  await page.click('#create button.primary');
  await page.waitForSelector('#composer');
  await canvas.waitForSelector('#boardCanvas[data-teams="1"]');
  const other=path.join(root,'other');fs.mkdirSync(other);
  execFileSync(bin,['--project',other,'init','灯塔'],{env,windowsHide:true});
  await canvas.waitForSelector('#boardCanvas[data-teams="2"]');
  await page.getByRole('button',{name:'灯塔'}).waitFor();
  await page.click('[data-mode=send]');
  assert.equal(await page.locator('#to').inputValue(),'');
  await page.click('[data-mode=review]');
  assert.match(await page.locator('#hint').textContent(),/HEAD/);
  await page.click('#bind');await page.waitForSelector('#link');
  assert.match(await page.locator('#bindCmd').textContent(),/云港 bind lead codex/);
  await page.click('#link [data-close]');
  await page.click('[data-mode=run]');
  await page.fill('#goal','回归用例 · 仅用于验证界面，不应出现在壁纸');
  // No Git repo, so this must stop before invoking either model.
  await page.click('#dispatch');
  await page.waitForSelector('#detail[open]');assert.match(await page.locator('#report').textContent(),/Git/);
  await page.click('#detail [data-close]');await page.waitForSelector('.badge.failed');
  await screenshot(page,'studio');
  const traffic=await (await fetch(board.origin+'/api/board/traffic',{headers:{...auth,'X-HIAI-Project':'1'}})).json();
  assert.equal(traffic.messages.length,1);assert.equal(traffic.messages[0].fail,true);
  assert.doesNotMatch(JSON.stringify(traffic),/回归用例|云港|灯塔|demo|HIAI_HOME/);
  await page.click('#usage');await page.waitForSelector('#numbers b');
  assert.match(await page.locator('#numbers').textContent(),/未返回用量的短任务1/);
  await page.click('#desk');await page.setViewportSize({width:390,height:760});
  await screenshot(page,'mobile');
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
  assert.deepEqual(errors,[]);
  console.log('Studio and board passed: fresh registration, CLI events, privacy, failure, usage and narrow layout.');
}
(async()=>{
  let browser;
  try{
    browser=await chromium.launch({headless:true,executablePath:process.env.HIAI_BROWSER});
    await exercise(browser);
  }finally{
    if(browser)await browser.close();
    await Promise.all(children.filter(c=>c.exitCode===null).map(c=>{const exit=once(c,'exit');c.kill();return exit}));
    if(path.dirname(root)===os.tmpdir()&&path.basename(root).startsWith('hiai-ui-test-'))fs.rmSync(root,{recursive:true,force:true});
  }
})().catch(e=>{console.error(e.message.replace(/#[a-f0-9]{64}/gi,'#private'));process.exitCode=1});
