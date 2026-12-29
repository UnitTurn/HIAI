'use strict';
// Two real management origins and the real Rust worker, in a disposable local
// profile. Does not register a login item, contact a provider or use a browser profile.
const assert=require('node:assert/strict');
const {spawn,execFileSync}=require('node:child_process');
const {once}=require('node:events');
const fs=require('node:fs'),path=require('node:path'),os=require('node:os');
const readline=require('node:readline');
const root=path.resolve(__dirname,'../..');
const {chromium}=require(require.resolve('playwright-core',{paths:[__dirname,path.join(root,'.local/uiqa')]}));
const bin=path.resolve(process.env.HIAI_QA_BIN||path.join(root,'target/debug',process.platform==='win32'?'hiai.exe':'hiai'));
const chrome=[process.env.HIAI_QA_CHROME,'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
    'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe','/usr/bin/chromium','/usr/bin/google-chrome'].filter(Boolean).find(x=>fs.existsSync(x));
const shots=process.argv.includes('--shots');
const home=fs.mkdtempSync(path.join(fs.realpathSync(os.tmpdir()),'hiai-daemon-test-'));
const project=path.join(home,'交付演练');
const env={HOME:home,USERPROFILE:home,CODEX_HOME:path.join(home,'codex'),
  APPDATA:path.join(home,'AppData/Roaming'),LOCALAPPDATA:path.join(home,'AppData/Local'),TMP:home,TEMP:home,TMPDIR:home,
  CODEX_APP_RUNTIME_CLI_PATH:path.join(home,'missing/codex.exe')};
for(const dir of [env.APPDATA,env.LOCALAPPDATA,env.CODEX_HOME,project])fs.mkdirSync(dir,{recursive:true});
for(const key of ['SystemRoot','WINDIR','COMSPEC','SystemDrive','PATH','LANG','ProgramFiles','ProgramFiles(x86)','ProgramData','OS','PROCESSOR_ARCHITECTURE'])
  if(process.env[key])env[key]=process.env[key];
const cli=(...args)=>JSON.parse(execFileSync(bin,args,{env,cwd:project,windowsHide:true,encoding:'utf8',timeout:35000}));
const errors=[],servers=[];
let browser;
async function open(width){
  const child=spawn(bin,['ui','--all','--no-open'],{env,cwd:project,stdio:['ignore','pipe','ignore'],windowsHide:true});
  servers.push(child);
  const lines=readline.createInterface({input:child.stdout});
  const [link]=await once(lines,'line',{signal:AbortSignal.timeout(12000)});
  const url=new URL(link);
  assert.ok(url.hostname==='127.0.0.1'&&url.protocol==='http:'&&url.hash.length>16);
  const page=await browser.newPage();
  await page.setViewportSize({width,height:width===360?800:870});
  await page.emulateMedia({reducedMotion:'reduce'});
  page.on('pageerror',e=>errors.push(e.name));
  page.setDefaultTimeout(14500);
  await page.goto(link);
  await page.locator('nav [data-tab="library"]').click();
  await page.locator('#daemon').waitFor();
  return page;
}
async function running(page,pid){
  await page.waitForFunction(p=>document.querySelector('#daemon')?.dataset.state==='running'
    &&document.querySelector('#daemonMeta')?.textContent.includes('PID '+p),pid);
}
async function shot(page,suffix){
  if(!shots)return;
  const dir=path.join(root,'target/ui-shots');
  fs.mkdirSync(dir,{recursive:true});
  await page.screenshot({path:path.join(dir,'hiai-083-'+suffix+'.png'),animations:'disabled'});
}
(async()=>{
  try{
    assert.ok(chrome,'Missing test browser');
    cli('install','--global');
    cli('init');
    browser=await chromium.launchPersistentContext(path.join(home,'isolated-chromium'),{
      executablePath:chrome,env,headless:true,args:['--disable-background-networking','--disable-sync',
        '--no-first-run','--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1']});
    const a=await open(1440),b=await open(360);
    await a.locator('#daemonStart').click();
    await a.locator('#daemon[data-state=running]').waitFor();
    const before=cli('daemon','status');
    assert.equal(before.running,true);
    await running(b,before.pid);
    await shot(a,'desktop');
    await shot(b,'mobile');
    assert.ok(await b.evaluate(()=>document.documentElement.scrollWidth<=innerWidth));
    await b.locator('#daemonRestart').click();
    await b.locator('#accept').click();
    await b.locator('#daemon[data-state=running]').waitFor();
    const after=cli('daemon','status');
    assert.notEqual(before.pid,after.pid);
    await running(a,after.pid);
    await running(b,after.pid);
    await a.locator('#daemonStop').click();
    await a.locator('#cancel').click();
    assert.equal(cli('daemon','status').pid,after.pid);
    await a.locator('#daemonStop').click();
    await a.locator('#accept').click();
    await b.locator('#daemon[data-state=stopped]').waitFor();
    assert.equal(cli('daemon','status').running,false);
    assert.deepEqual(errors,[]);
    console.log('PASS desktop and mobile, cross-process SSE, singleton, restart, cancel and stop');
  }finally{
    await browser?.close();
    for(const s of servers)if(s.exitCode===null){const exited=once(s,'exit');s.kill();await exited}
    cli('daemon','stop');
    if(fs.realpathSync(home)===home&&path.basename(home).startsWith('hiai-daemon-test-'))
      fs.rmSync(home,{recursive:true,force:true,maxRetries:3});
  }
})().catch(e=>{
  const reason=String(e.stack||e).replace(/#[a-f0-9]{24,}/ig,'#[redacted]');
  console.error(reason.split('\n').filter(line=>!line.includes('--disable-')).join('\n').slice(0,1600));
  process.exitCode=1
});
