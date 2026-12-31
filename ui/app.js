"use strict";
const $=id=>document.getElementById(id);
const node=(tag,text,cls)=>{const e=document.createElement(tag);if(text!=null)e.textContent=text;if(cls)e.className=cls;return e};
const button=(text,fn,cls)=>{const b=node('button',text,cls);b.type='button';b.onclick=fn;return b};
const fmt=n=>n==null?'—':Number(n).toLocaleString('zh-CN',{maximumFractionDigits:4});
const stamp=n=>new Date(n).toLocaleString('zh-CN',{month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit',hour12:false});
const names={run:'执行',review:'审查',send:'直达',desktop:'桌面'};
const states={running:'已发起',ok:'已完成',failed:'失败',uncertain:'未确认'};
const error=e=>{
  const dlg=document.querySelector('dialog[open]');
  if(dlg){dlg.querySelector('.error')?.remove();dlg.append(node('p',e.message,'error'))}
  else{$('error').textContent=e.message;$('error').hidden=false}
};
const token=location.hash.slice(1)||sessionStorage.getItem('hiai-slim');
history.replaceState(null,'','/');
if(token)sessionStorage.setItem('hiai-slim',token);
const headers={Authorization:'Bearer '+token};
async function api(op,data){
  const response=await fetch('/api/'+op,{method:data?'POST':'GET',headers:data?{...headers,'Content-Type':'application/json'}:headers,
    body:data?JSON.stringify(data):undefined,credentials:'omit',cache:'no-store',redirect:'error'});
  if(response.status===401||response.status===403)throw Error('访问链接已失效，请从本机重新打开工作台。');
  const v=await response.json().catch(()=>({error:'本机服务未返回可用结果'}));
  if(!response.ok)throw Error(v.error||'操作未完成');
  return v
}
let data={projects:[],contacts:[],log:[]},selected='',mode='run',patchId=null,page='desk',request=0;
let sending=null;
function resetOptions(){$('model').value='';$('cargoCache').checked=false}
function setHost(host){if($('agent').value!==host)resetOptions();$('agent').value=host}
$('agent').onchange=resetOptions;
const choose=(p)=>{if(selected!==p){$('goal').value='';resetOptions()}selected=p;patchId=null;activate('run');render();if(page==='usage')usage().catch(error)};
function releaseForm(id){
  if(sending?.id!==id)return;
  if(selected===sending.project&&$('goal').value.trim()===sending.goal&&mode===sending.mode){
    $('goal').value='';patchId=null;activate(mode)
  }
  sending=null;$('dispatch').disabled=false
}
function activate(next){
  mode=next;
  if(next==='send')patchId=null;
  $('options').hidden=mode==='send';$('cacheChoice').hidden=mode!=='run';
  document.querySelectorAll('[data-mode]').forEach(b=>b.setAttribute('aria-pressed',b.dataset.mode===mode));
  $('to').hidden=mode!=='send';$('agent').hidden=mode==='send';
  $('goal').placeholder=mode==='send'?'直接发送给桌面原会话…':mode==='review'?'填写审查范围与关注点…':'描述目标与验收标准…';
  $('hint').textContent={run:patchId?'从已有补丁返工 · 输出完整差异':'从 HEAD 开始 · 只产出补丁',review:patchId?'复现执行补丁':'只读审查 HEAD',send:'单次投递 · 不自动补发'}[mode];
  $('dispatch').textContent={run:patchId?'提交返工 ↗':'派发任务 ↗',review:'发起审查 ↗',send:'发送消息 ↗'}[mode];
  $('of').hidden=!patchId;$('of').replaceChildren();
  if(patchId)$('of').append(button(patchId.slice(0,8)+' ×',()=>{patchId=null;activate(mode)}));
}
function render(){
  // Once the journal contains this request, allow a separate task or message.
  if(sending&&data.log.some(r=>r.id===sending.id))releaseForm(sending.id);
  const p=data.projects.find(p=>p.name===selected);
  const projects=$('projects');projects.replaceChildren();
  for(const [title,value] of [['全部项目',''],...data.projects.map(p=>[p.name,p.name])]){
    const b=button(title,()=>choose(value));b.setAttribute('aria-pressed',value===selected);b.title=title;projects.append(b)
  }
  $('version').textContent=data.version||'';
  $('title').textContent=p?.name||'项目总览';
  $('path').textContent=p?.root||data.projects.length+' 个本机项目 · '+data.contacts.length+' 个桌面地址';
  const desk=page==='desk';
  $('empty').hidden=!desk||data.projects.length!==0;
  $('work').hidden=!desk||!p;$('bind').hidden=!desk||!p;
  $('history').hidden=!desk||data.projects.length===0;
  $('metrics').hidden=desk;
  $('desk').setAttribute('aria-pressed',desk);$('usage').setAttribute('aria-pressed',!desk);
  const old=$('to').value;
  $('to').replaceChildren();$('contacts').replaceChildren();
  for(const c of data.contacts){
    const address=c.project+'/@'+c.name;
    $('to').add(new Option(address+' · '+c.host,address));
    if(c.project===selected){
      const chat=button('@'+c.name+' · '+c.host,()=>{activate('send');$('to').value=address;$('goal').focus()});
      const remove=button('×',async()=>{
        if(!confirm('解除 '+address+' 的绑定？原生聊天不会删除。'))return;
        try{await api('unbind',{project:c.project,name:c.name});await refresh()}catch(e){error(e)}
      });
      remove.title='解除 '+address+' 的绑定';remove.setAttribute('aria-label',remove.title);
      $('contacts').append(chat,remove);
    }
  }
  if([...$('to').options].some(o=>o.value===old))$('to').value=old;
  if(!data.contacts.length)$('to').add(new Option('请先绑定桌面会话',''));
  const rows=data.log.filter(r=>!p||r.project===selected);
  $('rows').replaceChildren();$('count').textContent=String(rows.length);
  if(!rows.length)$('rows').append(node('p','还没有记录。'));
  for(const r of rows){
    const b=button('',()=>show(r.id).catch(error),'row');
    const state=r.state==='ok'&&r.kind==='send'?(r.host==='codex'?'已入队':'已接收'):r.applied?'已应用':states[r.state];
    b.append(node('span',state,'badge '+r.state),node('span',(p?'':r.project+' · ')+names[r.kind]+' / '+r.peer,'who'),
      node('span',r.summary,'summary'),node('time',stamp(r.created)));
    if(r.state==='running'&&r.kind!=='send')b.querySelector('time').dataset.started=r.created;
    $('rows').append(b);
  }
  clearInterval(elapsed.timer);
  if($('rows').querySelector('time[data-started]')){
    elapsed();elapsed.timer=setInterval(()=>{if(!document.hidden)elapsed()},1000);
  }
}
function elapsed(){
  const now=Date.now();
  for(const t of document.querySelectorAll('time[data-started]')){
    const sec=Math.max(0,Math.floor((now-Number(t.dataset.started))/1000));
    t.textContent=Math.floor(sec/60)+'分 '+sec%60+'秒';
  }
}
async function refresh(){
  const n=++request,v=await api('state');if(n!==request)return;
  const first=!data.version;data=v;
  if(first&&v.projects.length===1)selected=v.projects[0].name;
  render()
}
function open(id){
  const d=$(id);d.querySelector('.error')?.remove();if(!d.open)d.showModal()
}
async function savePatch(id){
  const res=await fetch('/api/patch/'+id,{headers,cache:'no-store',credentials:'omit',redirect:'error'});
  if(!res.ok)throw Error('补丁导出失败');
  const a=node('a');a.href=URL.createObjectURL(await res.blob());a.download='hiai-'+id+'.patch';
  document.body.append(a);a.click();a.remove();setTimeout(()=>URL.revokeObjectURL(a.href),10000)
}
async function show(id){
  const r=await api('show',{id}),report=$('report'),choices=$('choices');
  report.replaceChildren();choices.replaceChildren();
  $('subject').textContent=r.project+' · '+names[r.kind]+' / '+r.peer;
  $('meta').textContent=stamp(r.created)+' · '+id+(r.base?' · '+r.base.slice(0,10):'');
  const section=(title,s)=>{report.append(node('h3',title),node('pre',s||'—'))};
  section(r.kind==='send'?'消息 · '+r.origin:'目标',r.body);
  if(r.error)section('异常',r.error);
  if(r.state==='running')section('已发起','尚无完成记录。进程中断后不会自动重试。');
  if(r.result&&r.kind==='send')section('宿主回执',r.result);
  if(r.result&&r.kind!=='send'){
    const result=r.result;
    section('结论',result.summary);section('改动',result.changes.join('\n'));section('测试证据',result.tests.join('\n'));section('未覆盖项与风险',result.risks.join('\n'))
  }
  if(r.workdir)section('工作区',r.workdir+'\n意外中断时可在终端执行 hiai recover '+id);
  if(r.cargo_cache)section('Cargo 编译目录',r.cargo_cache==='project'?'按项目复用':r.cargo_cache==='isolated'?'项目缓存忙，本次目录独立':'已请求复用');
  if(r.requested_model||r.usage)section('模型','请求 '+(r.requested_model||'宿主默认')+' · 报告 '+(!r.usage||r.usage.model==='unknown'?'未提供':r.usage.model));
  if(r.usage)section('本次用量','输入 '+fmt(r.usage.input)+'   缓存 '+fmt(r.usage.cached)+'   输出 '+fmt(r.usage.output));
  if(r.patch)section('差异 · '+fmt(r.patch_bytes)+' B',r.patch);
  if(r.patch_bytes>0){
    if(r.state!=='ok')section('未验收的差异','可以导出、审查或返工。失败任务不能直接应用到原项目。');
    choices.append(button('导出原始补丁',()=>savePatch(id).catch(error)));
    if(!r.applied)choices.append(button('基于补丁返工',()=>{
      $('detail').close();page='desk';choose(r.project);patchId=r.id;activate('run');setHost(r.host);
      $('goal').value='';$('goal').placeholder='说明需要修正的问题，原补丁将自动还原…';$('goal').focus()
    }));
    choices.append(button('审查这份补丁',()=>{
      $('detail').close();page='desk';choose(r.project);patchId=r.id;activate('review');setHost(r.host==='codex'?'agy':'codex');
      $('goal').value='检查这份补丁的正确性、潜在回归和测试覆盖。';$('goal').focus()
    }));
    if(r.state==='ok'&&!r.applied)choices.append(button('应用到原项目',async e=>{
      e.currentTarget.disabled=true;
      try{await api('apply',{id});await refresh();await show(id)}catch(e){error(e)}
    },'primary'));
    else if(r.applied)choices.append(node('small','已应用到原项目，未自动提交'));
  }
  open('detail')
}
async function usage(){
  const p=selected;const v=await api('usage',{project:p||null});if(p!==selected||page!=='usage')return;
  const rows=v.rows;const total=key=>rows.reduce((a,b)=>a+b[key],0);
  $('numbers').replaceChildren();
  for(const [title,n] of [['已记录输入',total('input')],['已记录输出',total('output')],['未返回用量的短任务',v.jobs_without_usage]]){
    const box=node('div');box.append(node('small',title),node('b',fmt(n)));$('numbers').append(box)
  }
  $('samples').replaceChildren();
  for(const r of rows){
    const tr=node('tr');
    const price=r.estimate, cost=price?(price.value==null?fmt(price.min)+' 至 '+fmt(price.max):fmt(price.value))+' '+price.unit:'—';
    const model=r.model==='unknown'?'未提供':r.model+(r.model_source==='requested'?'（指定）':'');
    for(const value of [r.project+' · '+names[r.kind]+' / '+r.actor,model,fmt(r.calls),fmt(r.input),fmt(r.cached),fmt(r.output),cost]){
      tr.append(node('td',value));
    }
    $('samples').append(tr)
  }
  $('coverage').textContent=(rows.length?'':'暂无用量记录。')+v.coverage.map(c=>c.project+'/@'+c.name+' · '+(c.error||'新增 '+c.added+(c.skipped_invalid?'，忽略无效记录 '+c.skipped_invalid:''))).join('　')
}
$('desk').onclick=()=>{page='desk';render()};
$('usage').onclick=()=>{page='usage';render();usage().catch(error)};
$('refresh').onclick=()=>{if(page==='usage')usage().catch(error);else refresh().catch(error)};
$('first').onclick=$('new').onclick=()=>open('addProject');
$('bind').onclick=()=>{hint();open('addChat')};
function hint(){const f=$('link').elements;$('bindCmd').textContent='hiai --project '+selected+' bind '+(f.namedItem('name').value||'lead')+' '+f.host.value}
$('link').oninput=hint;
document.querySelectorAll('[data-close]').forEach(b=>b.onclick=()=>b.closest('dialog').close());
document.querySelectorAll('[data-mode]').forEach(b=>b.onclick=()=>activate(b.dataset.mode));
for(const [form,action] of [['create','init'],['link','bind']]){
  $(form).onsubmit=async e=>{
    e.preventDefault();const f=e.currentTarget;
    try{const p=await api(action,{...Object.fromEntries(new FormData(f)),project:selected});f.closest('dialog').close();f.reset();
      if(action==='init'){page='desk';selected=p.name;$('goal').value='';resetOptions();patchId=null;activate('run')}
      await refresh()
    }catch(e){error(e)}
  }
}
$('composer').onsubmit=async e=>{
  e.preventDefault();const goal=$('goal').value.trim();if(!goal)return;
  if(mode==='send'&&!$('to').value){error(Error('请先绑定一个桌面会话'));return}
  const key=crypto.randomUUID(),project=selected,op=mode==='send'?'send':'run';
  const payload=op==='send'?{id:key,project,to:$('to').value,body:goal}:
    {project,request:{host:$('agent').value,goal,review:mode==='review',of:patchId,model:$('model').value.trim()||null,cargo_cache:mode==='run'&&$('cargoCache').checked,timeout:900,key}};
  if(sending)return;
  sending={id:key,goal,project,mode};$('dispatch').disabled=true;$('error').hidden=true;
  try{
    const r=await api(op,payload);releaseForm(key);await refresh();
    if(r.cleanup_error)error(Error(r.cleanup_error));
    if(!document.querySelector('dialog[open]')&&!$('goal').value&&!sending&&selected===project&&page==='desk')await show(r.id)
  }catch(e){error(Error(e.message+' · 请求 '+key+'，请先查看记录。'))}
  finally{if(sending?.id===key){sending=null;$('dispatch').disabled=false}}
};
async function connect(){
  try{
    const r=await fetch('/api/events',{headers,cache:'no-store',credentials:'omit'});
    if(r.status===401||r.status===403){$('connection').textContent='链接失效';error(Error('请使用新的本机工作台链接。'));return}
    if(!r.ok)throw Error();
    $('connection').textContent='已连接';$('connection').className='live';
    const reader=r.body.getReader(),decoder=new TextDecoder();let pending='';
    while(true){
      const part=await reader.read();if(part.done)break;
      pending+=decoder.decode(part.value,{stream:true});const parts=pending.split(/\r?\n\r?\n/);pending=parts.pop();
      if(parts.some(p=>/^data:\s*(ready|update)/m.test(p)))await refresh()
    }
  }catch(e){if(!data.version)error(Error('工作台暂时无法连接。'))}
  $('connection').textContent='重连中';$('connection').className='';setTimeout(connect,3000)
}
activate('run');connect();
