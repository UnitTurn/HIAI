"use strict";

// Management origin only. No background scans: reads are initiated by an
// open view, an explicit action, or an existing project invalidation.
const Collab=(()=>{
  const desk=$('collabDesk'),picker=$('collabProject'),editor=$('collabEditor'),form=$('collabForm');
  const note=$('collabNote'),fields=$('collabFields'),error=$('collabError'),submit=$('collabSubmit');
  const cards=$('abilityCards'),list=$('roomList'),head=$('roomHead'),posts=$('roomPosts');
  const composer=$('roomComposer'),message=$('roomText');
  const checked=(box,name)=>[...box.querySelectorAll('input[name="'+name+'"]:checked')].map(el=>'@'+el.value);
  const shortHost=m=>m.mode==='managed'?'托管':m.host==='agy'?'AGY':m.host==='codex'?'Codex':'其他宿主';
  const count=n=>Number.isSafeInteger(n)&&n>=0?n:'未知';
  const label=(m)=>m.title+' · @'+m.role;
  const name=r=>r==='operator'?'本机操作员':'@'+r;
  const status=m=>({available:'可选',paused:'暂停接单',full:'已满',offline:'不可用',unsupported:'仅手选'})[m.status]||'待确认';
  const when=ms=>Number.isSafeInteger(ms)&&ms>0?stamp(ms,true):'未知';
  const put=(el,s='',bad=false)=>{el.textContent=s;el.hidden=!s;el.classList.toggle('c-error',bad)};
  const blank=(title,desc)=>'<div class="c-blank">'+icon('message')+'<b>'+esc(title)+'</b><span>'+esc(desc)+'</span></div>';
  const canUse=id=>streamReady&&enabled(rowFor(id))&&rowFor(id).registered===true&&rowFor(id).state==='ready';
  const skills=text=>text.split(/[,，、\n]/).map(s=>s.trim()).filter(Boolean);
  const tags=items=>items.map(s=>'<span class="c-tag">'+esc(s)+'</span>').join('');
  const live=()=>desk.open&&canUse(project);
  const writes=new Set(),keys=new Map();
  let project='',session=0,tab='rooms',reading=null,dirty=false,timer=0,editorState=null,cardPicker=null;
  let members=[],rooms=[],room=null,selected='',filter='active',feed=[],cursor=0,more=false,notice='',noticeError=false;
  const roster=()=>JSON.stringify(members.map(m=>[m.role,m.version,m.status,m.load,m.reserved]));
  async function api(id,resource,body,signal){
    const headersFor={...headers,'X-HIAI-Project':id};
    if(body)headersFor['Content-Type']='application/json';
    const res=await fetch('/api/'+resource,{headers:headersFor,method:body?'POST':'GET',cache:'no-store',signal,
      body:body?JSON.stringify(body):undefined});
    const data=await res.json().catch(()=>null);
    if(!res.ok)throw Object.assign(Error(typeof data?.error==='string'?data.error:'请检查当前项目与工作台连接后重试。'),{confirmed:res.status<500,status:res.status});
    if(data?.project_id!==id||data.actor!=='operator')throw Error('无法核对项目或当前身份，请刷新。');
    return data
  }
  function keep(node,html){
    const focus=node.contains(document.activeElement)?document.activeElement.dataset.focus:null;
    const scroll=node.scrollTop;
    node.innerHTML=html;
    if(focus)[...node.querySelectorAll('[data-focus]')].find(el=>el.dataset.focus===focus)?.focus({preventScroll:true});
    node.scrollTop=scroll
  }
  // A preview can explain a choice, but only the write transaction assigns
  // the member. Never substitute the previewed role for the skill request.
  function matcher(node,id,{many=false,exclude=()=>[],change=()=>{}}={}){
    node.innerHTML='<div class="c-match-fields"><label>必需技能<input class="c-skills" placeholder="多个技能用逗号分隔" maxlength="1248" autocomplete="off"></label>'+
      (many?'<label>人数<input class="c-count" type="number" min="1" max="8" value="1"></label>':'')+
      '<button class="action c-preview" type="button">预览匹配</button></div>'+
      '<p class="c-match-help">只选同时满足全部技能且有剩余容量的原会话。提交时重新匹配。</p>'+
      '<div class="c-match-result" role="status"></div>';
    const input=node.querySelector('.c-skills'),number=node.querySelector('.c-count');
    const button=node.querySelector('.c-preview'),result=node.querySelector('.c-match-result');
    let reader=null,choice=null;
    function invalidate(){
      reader?.abort();reader=null;choice=null;button.disabled=false;
      result.replaceChildren();change()
    }
    input.oninput=invalidate;if(number)number.oninput=invalidate;
    button.onclick=async()=>{
      invalidate();
      const terms=skills(input.value),n=number?Number(number.value):1;
      if(!terms.length||terms.length>24||terms.some(t=>[...t].length>48)){
        result.textContent='请填写 1 至 24 个必需技能，每项不超过 48 个字符。';return
      }
      if(!Number.isInteger(n)||n<1||n>8){result.textContent='请选择 1 至 8 人。';return}
      const controller=reader=new AbortController();
      const not=exclude();
      button.disabled=true;result.textContent='正在核对技能和容量…';
      try{
        const data=await api(id,'capabilities',{op:'pick',skills:terms,count:n,...(not.length?{exclude:not}:{})},controller.signal);
        if(reader!==controller||!canUse(id))return;
        const selected=Array.isArray(data.selected)?data.selected:[];
        if(selected.length===n)choice={skills:terms,count:n};
        const rows=data.members||[];
        const ranked=[...rows].sort((a,b)=>Number(selected.includes(b.role))-Number(selected.includes(a.role)));
        const reasons=ranked.map(m=>'<div><b>'+esc(name(m.role))+'</b><span>'+
          esc(m.reason||status(m))+' · 在办 '+count(m.load)+'，预留 '+count(m.reserved)+'</span></div>').join('');
        result.innerHTML='<strong>'+(choice?selected.map(r=>esc(name(r))).join('、'):'暂无足够人选')+'</strong>'+
          '<p>'+esc(data.reason)+'</p>'+(choice&&node.id!=='cardMatch'?'<details><summary>查看逐人匹配依据</summary>'+reasons+'</details>':reasons)
      }catch(e){if(controller===reader)result.textContent=e.message}
      finally{if(controller===reader){reader=null;button.disabled=false;change()}}
    };
    return {get choice(){return choice},invalidate,clear(){reader?.abort();reader=null;choice=null;node.replaceChildren()}}
  }
  function drawCards(){
    const html=members.map((m,i)=>{
      const load=count(m.load),reserved=count(m.reserved);
      const capacity=m.capacity===null?'不限':count(m.capacity);
      return '<article class="c-card"><div class="c-heading"><div><h3>'+esc(m.title)+'</h3><small>'+esc(name(m.role))+' · '+esc(shortHost(m))+'</small></div>'+
        '<span class="c-badge" data-status="'+esc(m.status)+'">'+esc(status(m))+'</span></div>'+
        '<div class="c-tags">'+(m.skills?.length?tags(m.skills):'<small>尚未声明技能</small>')+'</div>'+
        '<p>'+esc(m.summary||'暂无能力摘要')+'</p><dl><div><dt>在办</dt><dd>'+load+'</dd></div><div><dt>预留</dt><dd>'+reserved+
        '</dd></div><div><dt>容量</dt><dd>'+capacity+'</dd></div></dl>'+
        '<div class="c-heading"><small>'+esc(m.reason||'')+'</small>'+(m.editable===true?
          '<button class="link" data-edit="'+i+'" data-focus="'+esc(m.role)+'">编辑能力</button>':'<small>只读</small>')+'</div></article>'
    }).join('');
    keep(cards,html||blank('暂无能力卡','请先配置并启动团队。'))
  }
  function editCard(m){
    if(!m?.editable||!live()||writes.has(project))return;
    const html='<label>技能<input name="skills" value="'+esc(m.skills.join('，'))+'" placeholder="使用逗号分隔，最多 24 项" maxlength="1248"></label>'+
      '<label>能力摘要<textarea rows="3" name="summary" maxlength="320">'+esc(m.summary)+'</textarea></label>'+
      '<label>并行容量<input type="number" name="capacity" min="1" max="64" placeholder="留空表示不限" value="'+esc(m.capacity??'')+'"></label>'+
      '<label class="c-check"><input type="checkbox" name="available" '+(m.available?'checked':'')+'>接受新分配</label>'+
      '<p>仅更新当前项目和当前角色绑定的能力声明，不改变权限。暂停不影响已有任务。</p>';
    edit({op:'set',to:'@'+m.role,version:m.version},'编辑能力卡',label(m),html,'保存能力')
  }
  cards.onclick=e=>{
    const b=e.target.closest('[data-edit]');if(b)editCard(members[Number(b.dataset.edit)])
  };
  $('matchToggle').onclick=()=>{
    const node=$('cardMatch');node.hidden=!node.hidden;
    $('matchToggle').setAttribute('aria-expanded',!node.hidden);
    cardPicker?.clear();cardPicker=null;
    if(!node.hidden){cardPicker=matcher(node,project,{many:true});node.querySelector('input').focus()}
  };

  const groupNames={open:'进行中',archived:'已归档',expired:'已过期',closed:'已关闭'};
  const state=g=>g.state==='open'&&g.expires_ms<=Date.now()?'expired':g.state;
  const have=op=>!!room&&room.allowed?.includes(op)&&(op==='ack'||state(room)==='open');
  const action=(op,title,symbol)=>'<button type="button" class="link" data-c-action="'+op+'" data-focus="'+op+'">'+icon(symbol)+title+'</button>';
  const included=g=>filter==='all'||(filter==='active'?state(g)==='open':state(g)!=='open');
  let expiry=0;
  function drawList(){
    keep($('roomFilters'),[['active','进行中'],['past','历史'],['all','全部']].map(([k,s])=>
      '<button type="button" data-scope-room="'+k+'" data-focus="'+k+'" aria-pressed="'+(filter===k)+'">'+s+'</button>').join(''));
    const choices=rooms.filter(included);
    keep(list,choices.map(g=>'<button class="c-topic" data-room="'+esc(g.id)+'" data-focus="'+esc(g.id)+'" aria-pressed="'+(g.id===selected)+'">'+
      '<span><strong>'+esc(g.title)+'</strong>'+(g.unread?'<b>'+count(g.unread)+' 条未读</b>':'')+'</span>'+
      '<small>'+esc(groupNames[state(g)]||'未知')+' · '+g.members.length+' 人 <time>'+esc(when(g.updated_ms))+'</time></small></button>').join('')||
      blank(rooms.length?'没有符合条件的讨论':'还没有讨论',rooms.length?'切换筛选查看其他议题。':'只有你参与的讨论会出现在这里。'));
    clearTimeout(expiry);
    const active=rooms.filter(g=>state(g)==='open'&&g.expires_ms>Date.now());
    if(active.length)expiry=setTimeout(()=>{drawList();drawRoom()},Math.min(...active.map(g=>g.expires_ms))-Date.now()+25)
  }
  function drawPosts(older=false){
    const previous=posts.scrollTop,height=posts.scrollHeight,atEnd=height-previous-posts.clientHeight<55;
    const body=feed.map(m=>'<article class="c-post" data-seq="'+m.seq+'"><div><b>'+esc(name(m.author))+'</b>'+
      (m.kind==='request'?'<span>征询 '+esc(m.targets.map(name).join('、'))+'</span>':'')+
      '<time>#'+m.seq+' · '+esc(when(m.created_ms))+'</time></div><p>'+esc(m.text)+'</p></article>').join('');
    const archive=room.conclusion?'<section class="c-outcome"><h3>归档结论</h3><p>'+esc(room.conclusion)+'</p>'+
      [['分歧','disagreements'],['下一步','next_steps']].filter(([,k])=>room[k]).map(([title,k])=>'<h4>'+title+'</h4><p>'+esc(room[k])+'</p>').join('')+'</section>':'';
    posts.innerHTML=archive+(body||(!archive?blank('讨论已就绪','静默发言不会唤醒成员，定向征询才会通知指定对象。'):''));
    posts.scrollTop=older?previous+posts.scrollHeight-height:archive||more?previous:atEnd?posts.scrollHeight:previous;
    keep($('roomRead'),'<span>已签收至 #'+count(room.read_through)+' · 未读 '+count(room.unread)+'</span>'+
      (feed[0]?.seq>1?action('older','查看更早','left'):'')+
      (more?action('more','继续读取','chevronDown'):'')+
      (have('ack')&&cursor>room.read_through?action('ack','签收至 #'+cursor,'ok'):''))
  }
  function targets(){
    const selectedRoles=new Set(checked($('roomTargets'),'target'));
    const asked=room.asked||[];
    $('roomTargets').innerHTML='<small>仅通知所选成员，每次最多 3 人，同组不重复征询。</small><div class="c-tags">'+
      room.members.filter(r=>r!=='operator').map(r=>{
        const done=asked.includes(r);
        return '<label class="c-check"><input type="checkbox" name="target" value="'+esc(r)+'" '+
          (done?'disabled':selectedRoles.has('@'+r)?'checked':'')+'>'+esc(name(r))+(done?' · 已询问':'')+'</label>'
      }).join('')+'</div>'
  }
  function drawRoom(older=false){
    if(!room){
      head.replaceChildren();posts.innerHTML=blank('选择一场讨论','可新建议题，或从列表查看讨论记录。');
      $('roomRead').replaceChildren();composer.hidden=true;return
    }
    const controls=[['invite','邀请','person'],['archive','归档','ok'],['close','关闭讨论','stop']];
    keep(head,'<div class="c-heading"><h2>'+esc(room.title)+'</h2><span class="c-badge" data-status="'+esc(state(room))+'">'+esc(groupNames[state(room)]||'未知')+'</span></div>'+
      '<div class="c-room-meta">主持 '+esc(name(room.creator))+' · 有效至 '+esc(when(room.expires_ms))+'</div>'+
      '<div class="c-tags">'+tags(room.members.map(name))+'</div><div class="c-room-tools">'+
      (room.task_id?action('task','关联任务','list'):'')+controls.filter(([op])=>have(op)).map(args=>action(...args)).join('')+'</div>');
    drawPosts(older);
    composer.hidden=!have('post');
    $('requestOption').hidden=!have('request')&&!$('roomRequest').checked;
    targets();controlsFor()
  }
  function controlsFor(){
    const busy=writes.has(project),ask=$('roomRequest').checked;
    $('newRoom').disabled=busy||!live()||!members.some(m=>m.mode==='native'&&m.eligible===true);
    $('collabRefresh').disabled=busy||!live();
    for(const b of desk.querySelectorAll('[data-c-action],[data-edit]'))b.disabled=busy;
    message.disabled=busy;
    $('roomRequest').disabled=busy;
    $('roomTargets').hidden=!ask;
    const n=checked($('roomTargets'),'target').length;
    $('roomHint').textContent=!ask?'不唤醒成员':!have('request')?'当前不能继续征询':n>3?'最多 3 人':n?'将通知 '+n+' 人':'请选择征询对象';
    $('roomSend').textContent=ask?'发送征询':'静默发言';
    $('roomSend').disabled=busy||!live()||!message.value.trim()||!have(ask?'request':'post')||ask&&(n<1||n>3);
    if(!editorState)return;
    const {op,base}=editorState;
    const changed=op==='set'?!members.some(m=>'@'+m.role===base.to&&m.editable&&m.version===base.version):
      (op!=='create'&&(!have(op)||room.id!==base.id||room.version!==base.version))||
      (['create','invite'].includes(op)&&editorState.roster!==roster());
    const auto=!!editorState.matcher;
    submit.disabled=busy||!live()||changed||auto&&!editorState.matcher.choice;
    if(changed&&!busy)put(error,'状态已变化，请返回查看最新资料后再操作。',true)
  }

  function resetRoom(){
    selected='';room=null;feed=[];cursor=0;more=false;composer.reset();
    $('roomTargets').replaceChildren();posts.scrollTop=0;desk.dataset.detail='';drawRoom()
  }
  function merge(result,after,older){
    const g=result.group;
    if(!g||g.id!==selected||!Array.isArray(g.members)||!Array.isArray(result.messages))throw Error('讨论状态已变化，请重新读取。');
    if(room&&g.version<room.version)throw Error('讨论版本已变化，请刷新。');
    const append=[];
    let last=after;
    for(const m of result.messages){
      if(!Number.isSafeInteger(m.seq)||m.seq<1)throw Error('讨论序号无效。');
      if(m.seq<=last)continue;
      if(m.seq!==last+1)throw Error('讨论记录不连续，请刷新后重试。');
      append.push(m);last=m.seq
    }
    if(last>g.last_seq)throw Error('讨论游标已变化，请重新读取。');
    if(older){
      if(last!==feed[0].seq-1)throw Error('更早的记录不连续，请刷新。');
      feed=append.concat(feed)
    }else{
      cursor=last;feed=feed.concat(append)
    }
    room=g;more=cursor<g.last_seq;
    rooms=rooms.map(item=>item.id===g.id?g:item)
  }
  function clear(){
    ++session;reading?.abort();reading=null;dirty=false;clearTimeout(timer);timer=0;clearTimeout(expiry);
    if(editor.open)editor.close();
    forgetEditor();cardPicker?.clear();cardPicker=null;
    $('cardMatch').hidden=true;$('matchToggle').setAttribute('aria-expanded','false');
    members=[];rooms=[];notice='';noticeError=false;filter='active';resetRoom();
    cards.replaceChildren();list.replaceChildren();$('roomFilters').replaceChildren();
    desk.removeAttribute('aria-busy');put(note);controlsFor()
  }
  function syncPicker(){
    const projects=rows().filter(enabled);
    if(projects.length!==picker.length||projects.some((p,i)=>p.id!==picker[i].value||p.name!==picker[i].text))
      picker.replaceChildren(...projects.map(p=>new Option(p.name,p.id)));
    picker.value=project
  }
  function deny(){
    clear();put(note,'请先选择已登记并启动团队的项目。',true);
    $('matchToggle').disabled=true
  }
  async function refresh(background=false,pageOnly=false){
    if(!live())return deny();
    if(writes.has(project)||background&&reading){dirty=true;return}
    reading?.abort();clearTimeout(timer);timer=0;dirty=false;
    const id=project,c=reading=new AbortController(),current=()=>live()&&id===project&&reading===c;
    const get=(path,body)=>api(id,path,body,c.signal);
    desk.setAttribute('aria-busy','true');
    if(!background)put(note,'正在读取…');
    try{
      if(!pageOnly){
        const [caps,index]=await Promise.all([get('capabilities'),tab==='rooms'?get('discuss'):null]);
        if(!current())return;
        const before=roster();members=caps.members;
        if(!Array.isArray(members))throw Error('无法读取能力卡。');
        if(before!==roster())cardPicker?.invalidate();
        if(tab==='cards'){
          $('matchToggle').disabled=false;drawCards()
        }else{
          rooms=index.groups;
          if(!Array.isArray(rooms))throw Error('无法读取讨论列表。');
          if(!rooms.some(g=>g.id===selected)){
            resetRoom();
            selected=rooms.find(included)?.id||''
          }
        }
      }
      if(tab==='rooms'){
        const g=rooms.find(r=>r.id===selected);
        const older=pageOnly==='older';
        if(g){
          // Resume at the acknowledged cursor. Never skip an unread gap
          // just because the show endpoint contains a more recent tail.
          const prefix=older?feed[0].seq-1:0;
          const start=g.last_seq>50?Math.min(g.read_through,g.last_seq-50):0;
          const after=older?Math.max(0,prefix-50):room?cursor:start;
          const result=!room&&g.last_seq<=50?await get('discuss?id='+encodeURIComponent(g.id)):
            await get('discuss',{op:'read',id:g.id,after,limit:older?prefix-after:50});
          if(!current())return;
          merge(result,after,older);
          if(!included(room))filter=state(room)==='open'?'active':'past'
        }
        drawList();drawRoom(older)
      }
      put(note,notice,noticeError);controlsFor()
    }catch(e){
      if(current()){
        clear();$('matchToggle').disabled=true;
        put(note,e.name==='TypeError'?'连接失败，请刷新重试。':e.message,true)
      }
    }finally{
      if(reading===c){
        reading=null;desk.removeAttribute('aria-busy');
        if(dirty)invalidate()
      }
    }
  }
  function invalidate(){
    if(!desk.open)return;
    syncPicker();
    if(!live())return deny();
    if(reading||writes.has(project)){dirty=true;return}
    if(!timer)timer=setTimeout(()=>{timer=0;refresh(true)},230)
  }

  function forgetEditor(){
    editorState?.matcher?.clear();editorState?.controller?.abort();editorState=null;
    fields.replaceChildren();put(error);$('collabSubject').textContent=''
  }
  function edit(base,title,subject,html,actionText){
    if(!live()||writes.has(project)||editor.open)return;
    forgetEditor();
    editorState={op:base.op,base,project,session,roster:roster()};
    $('collabTitle').textContent=title;$('collabSubject').textContent=rowFor(project).name+' · '+subject;
    fields.innerHTML=html;submit.textContent=actionText;controlsFor();editor.showModal()
  }
  function invite(create){
    if(!create&&!have('invite'))return;
    const existing=create?[]:room.members.filter(r=>r!=='operator');
    const manual=members.filter(m=>m.eligible&&m.mode==='native'&&!existing.includes(m.role));
    const checkboxes=manual.map(m=>'<label class="c-check"><input type="checkbox" name="invite" value="'+esc(m.role)+'" '+
      (!m.selectable?'disabled':'')+'>'+esc(label(m))+(!m.selectable?' · '+esc(status(m)):'')+'</label>').join('');
    const html=(create?'<label>讨论主题<input required name="title" maxlength="160" placeholder="要解决的具体问题" autocomplete="off"></label>':'')+
      '<fieldset><legend>指定成员</legend><div class="c-tags">'+(checkboxes||'暂无可邀请的桌面成员')+'</div></fieldset>'+
      '<label class="c-check"><input type="checkbox" id="inviteAuto">按技能另选成员</label><div id="inviteMatch" hidden></div>'+
      '<p>至少选择 1 人，组内最多 8 位桌面成员。邀请默认静默，不占用任务容量。</p>'+
      (create?'<div class="c-form-pair"><label>有效期<select name="ttl"><option value="3600">1 小时</option><option value="21600">6 小时</option><option value="86400" selected>1 天</option><option value="604800">7 天</option></select></label>'+
        '<label>关联任务（可选）<select name="task"><option value="">不关联</option></select></label></div><p id="linkHint">仅关联任务，不转交内容或权限。</p>':'');
    edit(create?{op:'create'}:{op:'invite',id:room.id,version:room.version},create?'新建临时讨论':'邀请成员',create?'本机操作员主持':room.title,html,create?'创建讨论':'静默邀请');
    const context=editorState;
    if(!context)return;
    $('inviteAuto').onchange=()=>{
      const auto=$('inviteAuto').checked;
      $('inviteMatch').hidden=!auto;context.matcher?.clear();
      context.matcher=auto?matcher($('inviteMatch'),project,{many:true,exclude:()=>[...existing.map(name),...checked(fields,'invite')],change:controlsFor}):null;
      controlsFor()
    };
    for(const el of fields.querySelectorAll('input[name=invite]'))el.onchange=()=>context.matcher?.invalidate();
    if(create){
      context.controller=new AbortController();
      api(project,'tasks',undefined,context.controller.signal).then(data=>{
        if(context!==editorState)return;
        for(const t of data.tasks)form.elements.task.add(new Option(t.title+' · '+name(t.owner),t.id))
      }).catch(()=>{if(context===editorState)$('linkHint').textContent='暂时无法读取任务，仍可创建独立讨论。'})
    }
  }
  function finish(op){
    if(!have(op))return;
    const archive=op==='archive';
    const html=archive?'<label>结论<textarea required name="conclusion" rows="3" maxlength="4000"></textarea></label>'+
      '<label>分歧（可选）<textarea name="disagreements" rows="2" maxlength="4000"></textarea></label>'+
      '<label>下一步（可选）<textarea name="next_steps" rows="2" maxlength="4000"></textarea></label>':'';
    edit({op,id:room.id,version:room.version},archive?'归档讨论':'关闭讨论',room.title,
      html+'<p>结束后保留历史和签收，不再允许发言、征询或邀请。关联任务保持原状态。</p>',archive?'确认归档':'确认关闭')
  }
  function payload(){
    const f=form.elements,{op,base,matcher:pick}=editorState;
    const p={...base};
    if(op==='set'){
      p.skills=skills(f.skills.value);p.available=f.available.checked;p.capacity=f.capacity.value?Number(f.capacity.value):null;p.summary=f.summary.value.trim();
      if(p.skills.length>24||p.skills.some(s=>[...s].length>48))throw Error('技能最多 24 项，每项不超过 48 个字符。')
    }else if(op==='create'||op==='invite'){
      const manual=checked(fields,'invite'),total=manual.length+(pick?.choice?.count||0);
      if(!total||pick&&!pick.choice)throw Error('请指定成员或先预览按技能选人的结果。');
      if(total+(op==='create'?0:room.members.filter(r=>r!=='operator').length)>8)throw Error('组内最多 8 位桌面成员，请调整人数。');
      if(manual.length)p.members=manual;
      if(pick)Object.assign(p,pick.choice);
      if(op==='create'){
        p.title=f.title.value.trim();p.ttl_seconds=Number(f.ttl.value);
        if(!p.title)throw Error('请填写讨论主题。');
        if(f.task.value)p.task_id=f.task.value
      }
    }else if(op==='archive'){
      for(const k of ['conclusion','disagreements','next_steps'])if(f[k].value.trim())p[k]=f[k].value.trim();
      if(!p.conclusion)throw Error('请填写归档结论。')
    }
    return p
  }
  function receipt(data,op){
    const states={pending:'待投递',delivery_unknown:'结果待确认，请勿重发',retry_pending:'恢复中',push_failed:'通知失败',
      hook_pending:'等待接收',stale:'通知失效',codex_queued:'已入队',agentapi_accepted:'已通知',read:'已签收'};
    const info=(data.notifications||[]).map(n=>name(n.role)+' '+(states[n.status]||'已登记通知')).join('、');
    const action={set:'能力卡已更新',post:'已静默发言',request:'征询已保存',ack:'已签收',create:'讨论已创建',invite:'已静默邀请',archive:'讨论已归档',close:'讨论已关闭'};
    return [data.duplicate?'该操作已处理，未重复提交':action[op],info,data.notification_warning].filter(Boolean).join(' · ')
  }
  async function write(body,modal=false){
    const id=project,ticket=session,context=editorState,op=body.op;
    if(!live()||writes.has(id)||modal&&(!context||context.session!==ticket||submit.disabled))return;
    const endpoint=op==='set'?'capabilities':'discuss';
    const identity=JSON.stringify([id,endpoint,{...body,version:undefined}]);
    const p=keys.get(identity)||{...body,key:crypto.randomUUID()};
    keys.set(identity,p);
    writes.add(id);reading?.abort();reading=null;clearTimeout(timer);timer=0;
    desk.removeAttribute('aria-busy');put(error);put(note,'正在提交…');controlsFor();
    const controls=modal?[...form.querySelectorAll('input:enabled,select:enabled,textarea:enabled,.c-preview:enabled')]:[];
    controls.forEach(el=>el.disabled=true);
    let success=false;
    try{
      const output=await api(id,endpoint,p);
      keys.delete(identity);
      if(!live()||session!==ticket)return;
      if(modal&&context===editorState&&editor.open)editor.close();
      if(op==='create'){
        resetRoom();selected=output.group.id;filter='active';desk.dataset.detail='true'
      }
      if(op==='archive'||op==='close')filter='past';
      if(op==='post'||op==='request'){composer.reset();$('roomTargets').replaceChildren()}
      notice=receipt(output,op);noticeError=false;put(note,notice);success=true
    }catch(e){
      if(e.confirmed)keys.delete(identity);
      if(!live()||session!==ticket)return;
      if(e.status===403){clear();put(note,'项目访问已失效，请核对工作台连接。',true);return}
      const msg=e.confirmed?e.message:'未能确认提交结果。可用相同内容和原操作键重试，请勿另行重复发送。';
      if(modal&&context===editorState&&editor.open){put(error,msg,true);put(note)}
      else {notice=msg;noticeError=true;put(note,msg,true)}
    }finally{
      writes.delete(id);
      if(desk.open&&project===id){
        controls.forEach(el=>el.disabled=false);
        controlsFor();
        if(success||session!==ticket||dirty)refresh(true)
      }
    }
  }
  function switchTo(id,view){
    clear();project=id;tab=view;syncPicker();
    for(const v of ['rooms','cards']){
      $(v+'View').hidden=v!==tab;$(v+'Tab').setAttribute('aria-selected',v===tab);$(v+'Tab').tabIndex=v===tab?0:-1
    }
    $('matchToggle').disabled=true;
    if(writes.has(project))put(note,'此项目有操作正在提交…');
    else refresh()
  }
  function open(id){
    if(!streamReady||!enabled(rowFor(id)))return;
    desk.showModal();switchTo(id,'rooms')
  }
  function close(){
    clear();project='';picker.replaceChildren();
    if(desk.open)desk.close()
  }
  for(const v of ['rooms','cards']){
    const btn=$(v+'Tab');
    btn.onclick=()=>{if(v!==tab)switchTo(project,v)};
    btn.onkeydown=e=>{
      if(!['ArrowLeft','ArrowRight','Home','End'].includes(e.key))return;
      e.preventDefault();
      const next=e.key==='Home'?'rooms':e.key==='End'?'cards':tab==='rooms'?'cards':'rooms';
      if(next!==tab)switchTo(project,next);
      $(next+'Tab').focus()
    }
  }
  function choose(id,detail){
    if(writes.has(project))return;
    resetRoom();selected=id;notice='';noticeError=false;
    if(detail)desk.dataset.detail='true';
    drawList();
    refresh(false,true).then(()=>{if(detail&&selected===id&&live())head.focus({preventScroll:true})})
  }
  list.onclick=e=>{
    const b=e.target.closest('[data-room]');
    if(b)choose(b.dataset.room,true)
  };
  $('roomFilters').onclick=e=>{
    const b=e.target.closest('[data-scope-room]');
    if(!b||writes.has(project))return;
    filter=b.dataset.scopeRoom;
    choose(rooms.find(included)?.id||'',false)
  };
  desk.addEventListener('click',e=>{
    const action=e.target.closest('[data-c-action]')?.dataset.cAction;
    if(!action||!room||writes.has(project)||!live())return;
    if(action==='more')return refresh(false,true);
    if(action==='older'&&feed[0]?.seq>1)return refresh(false,'older');
    if(action==='task'&&room.task_id)return TaskDesk.open(project,room.task_id);
    if(!have(action))return;
    if(action==='invite')invite(false);
    if(action==='ack'&&cursor>room.read_through)write({op:'ack',id:room.id,version:room.version,through:cursor});
    if(action==='archive'||action==='close')finish(action)
  });
  message.maxLength=4000;
  composer.oninput=controlsFor;
  composer.onsubmit=e=>{
    e.preventDefault();
    if($('roomSend').disabled||!room)return;
    const ask=$('roomRequest').checked,op=ask?'request':'post';
    if(!have(op))return;
    const data={op,id:room.id,version:room.version,text:message.value.trim()};
    if(ask)data.targets=checked($('roomTargets'),'target');
    write(data)
  };
  form.onsubmit=e=>{
    e.preventDefault();
    if(!editorState||!editor.open||submit.disabled)return;
    try{write(payload(),true)}catch(err){put(error,err.message,true)}
  };
  $('collabCancel').onclick=()=>editor.close();
  editor.onclose=()=>{if(!editor.open)forgetEditor()};
  $('newRoom').onclick=()=>invite(true);
  $('roomBack').onclick=()=>{desk.dataset.detail='';(list.querySelector('[aria-pressed=true]')||$('newRoom')).focus()};
  picker.onchange=()=>switchTo(picker.value,tab);
  $('collabRefresh').onclick=()=>{notice='';noticeError=false;refresh()};
  $('collabClose').onclick=close;
  desk.oncancel=e=>{e.preventDefault();close()};
  desk.onclose=()=>{if(!desk.open&&project)close()};
  $('teamCollab').onclick=()=>open(activeProject);
  return {open,close,invalidate,matcher}
})();
