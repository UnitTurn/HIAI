"use strict";

const Gravity=(()=>{
  const streams=new Map(), slots=new Map(), scenes={}, canvases={};
  const reduced=matchMedia('(prefers-reduced-motion: reduce)');
  let directory=[],collection=[],layoutKey='',teamKey='',zoom=1,page=0;
  let frozen=false,collapsed=innerWidth<700,available=false,noticeTimer;
  let replays=[],resizeId=0,replayQueue=false,manualFold=false,glowingRow=0;
  const TAU=Math.PI*2, clamp=(x,min,max)=>Math.min(max,Math.max(min,x));
  const failed=route=>['push_failed','team_failed','delivery_unknown'].includes(route);
  const teamName=p=>p.team_name||p.name;
  const ready=phase=>['ready','verified','reused'].includes(phase);
  const position=(node,p)=>{node.style.left=p.x+'px';node.style.top=p.y+'px'};
  function field(key){
    const node=$(key+'Canvas');
    if(!canvases[key])canvases[key]=new Particles.Field(node);
    const f=canvases[key];f.motion(frozen||reduced.matches);return f
  }
  const stoppedMotion=()=>frozen||reduced.matches;
  function setMotion(){
    Object.values(canvases).forEach(f=>f.motion(stoppedMotion()));
    const b=$('spacePause');b.innerHTML=icon(frozen?'play':'pause');
    b.setAttribute('aria-pressed',frozen);
    b.title=reduced.matches?'系统已开启减弱动态效果':frozen?'继续动态':'暂停动态';
    b.setAttribute('aria-label',b.title);b.disabled=reduced.matches
  }
  function hint(text,ms=2100){
    clearTimeout(noticeTimer);$('spaceHint').textContent=text;$('spaceHint').hidden=!text;
    if(text)noticeTimer=setTimeout(()=>$('spaceHint').hidden=true,ms)
  }
  function slot(id){
    if(!slots.has(id)){
      const used=new Set(slots.values());let i=0;while(used.has(i))i++;slots.set(id,i)
    }
    return slots.get(id)
  }
  const shades=id=>Particles.palettes[slot(id)%Particles.palettes.length];
  const theTeam=(p)=>({id:p.id,project:p,name:teamName(p),index:slot(p.id),pal:shades(p.id),
    members:streams.get(p.id)?.members||[],alpha:p.state==='ready'?1:.52});
  function at(i,n,w,h,detail){
    const small=w<710,portrait=w/h<.93;
    if(detail)return {x:w*.5,y:h*.5,rx:Math.min(w*.445,h*.97),ry:h*.424,angle:-.09};
    if(n===1)return {x:w*.50,y:h*.498,rx:Math.min(w*.424,h*.53),ry:Math.min(w*.368,h*.363),angle:-.24};
    if(n===2){
      if(portrait)return {x:w*(i?.55:.45),y:h*(i?.747:.279),rx:Math.min(w*.376,h*.242),ry:Math.min(w*.252,h*.135),angle:i?.22:-.19};
      const rx=Math.min(w*(small?.206:.182),h*.35),ry=Math.min(h*.233,rx*.835);
      return {x:w*(i?.748:.252),y:h*(i?.599:.387),rx,ry,angle:i?.21:-.22}
    }
    if(portrait&&n>=3){
      const top=n===3?i===0:i<=1,solo=n===3&&i===0;
      return {x:w*(solo?.5:((i+n)%2?.746:.254)),y:h*(top?.295:.738),
        rx:Math.min(w*(solo?.345:.201),h*.18),ry:Math.min(w*(solo?.217:.193),h*.119),angle:i%2?.17:-.21}
    }
    if(n===3){
      const pts=[[.23,.397],[.757,.365],[.53,.778]];
      return {x:w*pts[i][0],y:h*pts[i][1],rx:Math.min(w*.158,h*.238),ry:Math.min(h*(i===2?.144:.179),w*.112),angle:i===1?.21:-.18}
    }
    // Leave a full row between the top and bottom groups on shallow screens.
    // A regular octagon puts its neighbours on top of one another's titles.
    const orbit={
      4:[[.28,.305],[.722,.305],[.72,.733],[.28,.733]],
      5:[[.32,.257],[.695,.263],[.805,.683],[.504,.787],[.182,.645]],
      6:[[.309,.246],[.691,.246],[.866,.523],[.68,.791],[.32,.791],[.134,.523]],
      7:[[.263,.233],[.5,.207],[.737,.233],[.85,.538],[.66,.794],[.34,.794],[.15,.538]],
      8:[[.26,.227],[.5,.22],[.74,.227],[.86,.526],[.738,.80],[.5,.80],[.262,.80],[.14,.526]]
    };
    const [cx,cy]=orbit[n][i],rx=Math.min(w*(n<=4?.17:n<7?.128:.111),h*(n<=4?.208:n<7?.177:.151));
    return {x:w*cx,y:h*cy,rx,ry:rx*.72,angle:i%2?.175:-.175}
  }
  let focusId='',exitTimer,pointerDown='',lastTouch=0;
  const descriptions=new WeakMap();
  function expose(el,own){
    el.classList.toggle('is-hot',own);
    if(el.dataset.cloudId)el.setAttribute('aria-expanded',own);
    if(!el.dataset.cloudRole)return;
    el.tabIndex=own?0:-1;
    if(own){
      el.removeAttribute('aria-hidden');
      el.title=descriptions.get(el);
      el.setAttribute('aria-label',el.title)
    }else{
      if(document.activeElement===el)el.blur();
      el.setAttribute('aria-hidden','true');
      el.removeAttribute('aria-label');
      el.removeAttribute('title')
    }
  }
  $('spaceStage').dataset.focus='';
  function activate(id){
    clearTimeout(exitTimer);
    if(focusId===id)return;
    focusId=id;
    $('spaceStage').dataset.focus=id;
    for(const el of $('spaceNodes').children){
      const own=(el.dataset.projectId||el.dataset.cloudId||el.dataset.cloudHit)===id;
      expose(el,own)
    }
    canvases.space?.focus(id);
    renderFeed();
    if(!$('spaceHint').hidden&&(!replayQueue||!id))hint('')
  }
  function projectFor(el){
    const b=el?.closest?.('#spaceNodes button');return b?.dataset.projectId||b?.dataset.cloudId||b?.dataset.cloudHit||''
  }
  function hideGuide(){
    $('spaceLegend').hidden=true;$('spaceGuide').setAttribute('aria-expanded','false')
  }
  function setupRollovers(){
    const root=$('spaceNodes');
    root.addEventListener('pointerover',e=>{
      if(e.pointerType==='touch')return;
      const id=projectFor(e.target);if(id)activate(id)
    });
    root.addEventListener('pointerout',e=>{
      if(e.pointerType==='touch')return;
      if(!projectFor(e.relatedTarget)){
        clearTimeout(exitTimer);exitTimer=setTimeout(()=>activate(''),145)
      }
    });
    root.addEventListener('focusin',e=>{
      const id=projectFor(e.target);
      if(id&&e.target.matches(':focus-visible'))activate(id)
    });
    root.addEventListener('focusout',e=>{
      if(!projectFor(e.relatedTarget)&&!root.querySelector('button:hover'))activate('')
    });
    root.addEventListener('pointerdown',e=>{
      if(e.pointerType!=='touch'){pointerDown='';return}
      lastTouch=performance.now();
      const id=projectFor(e.target);pointerDown=focusId===id?'':id;activate(id)
    },true);
    root.addEventListener('click',e=>{
      if(pointerDown&&pointerDown===projectFor(e.target)&&performance.now()-lastTouch<1600){
        e.preventDefault();e.stopImmediatePropagation()
      }
      pointerDown=''
    },true);
    document.addEventListener('pointerdown',e=>{
      if(!projectFor(e.target))activate('');
      if(!e.target.closest('#spaceRoster,#spaceCore,#spaceDirectory'))closeDirectory();
      if(!e.target.closest('#spaceGuide,#spaceLegend'))hideGuide()
    });
    $('spaceGuide').onclick=()=>{
      const show=$('spaceLegend').hidden;
      $('spaceLegend').hidden=!show;
      $('spaceGuide').setAttribute('aria-expanded',show)
    };
    window.addEventListener('blur',()=>activate(''))
  }
  // Use compositor offsets from the original label layout. The canvas is the
  // only animation clock, including while a message is in flight.
  function followTeam(t,layer,detail,core,w,h){
    const buttons=[...layer.children],followers=[];
    const follow=(el,p)=>{
      if(el)followers.push({el,p,x:p.x,y:p.y,dx:0,dy:0})
    };
    if(!detail){
      follow(buttons.find(el=>el.dataset.cloudHit===t.id),t);
      follow(buttons.find(el=>el.dataset.cloudId===t.id),t)
    }
    t.members.forEach((p,i)=>follow(buttons.find(el=>detail?el.dataset.idx===String(i):
      el.dataset.cloudRole===p.role&&el.dataset.projectId===t.id),p));
    const labels=positionLabels(t,layer,detail,core,w,h);
    let checkAt=0;
    t.sync=now=>{
      for(const f of followers){
        const dx=Math.round((f.p.x-f.x)*4)/4,dy=Math.round((f.p.y-f.y)*4)/4;
        if(dx===f.dx&&dy===f.dy)continue;
        f.dx=dx;f.dy=dy;
        f.el.style.translate=dx+'px '+dy+'px'
      }
      if((detail||focusId===t.id)&&now>=checkAt){
        checkAt=now+260;
        labels()
      }
    }
  }
  function teamButton(t,w,h,small,around,n,core){
    const b=document.createElement('button');
    b.type='button';b.className='cloud-label';b.dataset.cloudId=t.id;
    b.style.setProperty('--ink',t.pal[3]);
    b.title=t.name+' · '+t.project.name+' · '+phaseLabel(t.project);
    b.setAttribute('aria-expanded',focusId===t.id);
    b.setAttribute('aria-label','进入 '+t.name+' 的协作台');
    const count=t.members.length||t.project.members;
    b.innerHTML='<i></i><strong>'+esc(t.name)+'</strong><span>'+esc(t.project.state==='ready'?count+' 人':phaseLabel(t.project))+'</span>'+icon('right');
    const narrow=w/h<.93;
    const limit=Math.max(1,Math.min(w-12,narrow?w*(n>2?.456:.74):w*(n>4?.225:.33),326));
    b.style.maxWidth=limit+'px';
    const width=Math.min(limit,90+[...t.name].reduce((sum,c)=>sum+(c.charCodeAt(0)<128?9:17),0));
    let x=clamp(t.x,width/2+6,w-width/2-6);
    let top=t.y-t.ry*(around?1.12:1.03)-(small?14:25);
    const header=document.querySelector('.space-heading');
    const bottom=header?header.offsetTop+header.offsetHeight+21:30,right=header?header.offsetLeft+header.offsetWidth+9:0;
    if(narrow)top=Math.max(top,bottom);
    else if(top<bottom&&x-width/2<right){
      if(bottom<t.y-t.ry*.55-27)top=bottom;
      else x=Math.max(x,right+width/2)
    }
    if(t.y>core.y&&Math.abs(x-core.x)<width/2+core.r*1.9){
      top=Math.max(top,core.y+core.r*1.7+36)
    }
    if(narrow&&n===2&&t.y>core.y){
      // On a short phone the leader occupies the gap between the user and
      // the bottom team. Put the title outside the cloud, above the toolbar.
      const clear=y=>!t.members.some(m=>Math.abs(m.x-x)<width/2+17&&Math.abs(m.y-y)<34);
      const below=h-79;
      if(h<650||!clear(top)){
        const candidate=[below,t.y+t.ry*.83,t.y,top].find(y=>y<=below&&y>core.y+75&&clear(y));
        if(candidate!==undefined)top=candidate
      }
    }
    position(b,{x:clamp(x,width/2+6,w-width/2-6),y:clamp(top,29,h-50)});
    b.onclick=()=>openProject(t.id);
    return b
  }
  function memberButton(t,m,index,detail,small){
    const b=document.createElement('button');
    b.type='button';b.className='star-member';
    if(detail)b.dataset.idx=index;
    else {b.dataset.projectId=t.id;b.dataset.cloudRole=m.role}
    b.classList.toggle('quiet',!ready(m.phase));
    b.classList.toggle('primary-star',m.lead);
    const member=(detail?members():streams.get(t.id)?.members)?.find(peer=>peer.role===m.role);
    const state=memberState(member||m)+(sleeping(member)?' · '+wakeHint:'');
    b.title=t.name+' · '+m.title+' @'+m.role+' · '+state;
    descriptions.set(b,b.title);
    b.setAttribute('aria-label',m.title+' @'+m.role+' · '+t.name+' · '+state);
    b.style.setProperty('--ink',t.pal[3]);
    b.style.setProperty('--tint',t.pal[1]);
    b.classList.toggle('dense',small);
    if(detail)b.setAttribute('aria-pressed',selected===m.role);
    b.innerHTML='<i class="star-dot"></i><span>'+esc(m.title)+'</span>';
    position(b,m);
    b.onclick=()=>detail?chooseMember(m.role,true):openProject(t.id,'team','',m.role);
    return b
  }

  // Titles stay legible and do not sit on a neighbouring member, even after
  // the graph pulls two frequent correspondents close together.
  function positionLabels(t,layer,detail,core,w,h){
    const buttons=[...layer.children];
    const targets=t.members.map((member,i)=>{
      const b=buttons.find(el=>detail?el.dataset.idx===String(i):
        el.dataset.cloudRole===member.role&&el.dataset.projectId===t.id);
      const span=b.querySelector('span');
      const half=span.offsetWidth/2+3,high=span.offsetHeight/2+2,row=high+16,col=half+16;
      const options=[[0,row],[0,-row],[col,0],[-col,0],[half,row],[-half,row],
        [half,-row],[-half,-row],[col,-row],[col,row],[-col,-row],[-col,row],[0,2*row],[0,-2*row]];
      return {b,member,half,high,options}
    });
    const title=buttons.find(b=>b.dataset.cloudId===t.id);
    const titleBox=title&&{x:parseFloat(title.style.left)-t.x,y:parseFloat(title.style.top)-t.y,r:title.offsetWidth/2};
    const rect=(x,y,r,s)=>[x-r,y-s,x+r,y+s];
    function locate(){
      if(!targets.some(p=>!p.chosen||Math.abs(p.member.x-p.x)+Math.abs(p.member.y-p.y)>2))return;
      const occupied=targets.map(({member:m})=>rect(m.x,m.y,15,15));
      occupied.push(rect(core.x,core.y,core.r*1.45,core.r*1.39));
      if(titleBox)occupied.push(rect(t.x+titleBox.x,t.y+titleBox.y,titleBox.r,17));
      for(const item of targets){
        const {b,member:m,half,high,options}=item;
        item.x=m.x;item.y=m.y;
        let best=Infinity,chosen,box;
        // Prefer the current side until it genuinely collides. Do not move
        // the label away from a pointer that is about to click it.
        const hold=item.chosen&&b.matches(':hover,:focus-visible');
        for(const option of options){
          if(hold&&option!==item.chosen)continue;
          const [dx,dy]=option;
          const r=rect(m.x+dx,m.y+dy,half,high);
          const [left,top,right,bottom]=r;
          let score=dx*dx+dy*dy+(dy<0?500:0)-(option===item.chosen?900:0);
          if(left<3||right>w-3||top<0||bottom>h)score+=1e7;
          for(const [x,y,u,v] of occupied){
            score+=Math.max(0,Math.min(right,u)-Math.max(left,x))*Math.max(0,Math.min(bottom,v)-Math.max(top,y))*110
          }
          if(score<best){best=score;chosen=option;box=r}
        }
        occupied.push(box);
        if(chosen===item.chosen)continue;
        item.chosen=chosen;
        b.style.setProperty('--dx',chosen[0]+'px');b.style.setProperty('--dy',chosen[1]+'px')
      }
    }
    locate();
    return locate
  }

  function draw(key,force=false){
    const detail=key==='team',on=detail?shownTab==='team'&&mode==='graph':shownTab==='space';
    if(!on)return;
    const stage=$(detail?'field':'spaceStage'),nodeLayer=$(detail?'cards':'spaceNodes');
    const w=stage.clientWidth,h=stage.clientHeight;
    if(w<30||h<30)return;
    const portrait=w/h<.93,small=w<710;
    const pageSize=portrait?4:w<840?6:8;
    const maxPage=Math.max(0,Math.ceil(directory.length/pageSize)-1);
    page=clamp(page,0,maxPage);
    const edit=detail?[{id:activeProject,name:data?.team?.name||'',members:members(),
       index:slot(activeProject),pal:shades(activeProject),alpha:1}]:
       directory.slice(page*pageSize,(page+1)*pageSize);
    const n=edit.length;
    const sig=JSON.stringify([w,h,available,collectionWarning,detail?1:zoom,page,edit.map(p=>[p.id,p.name,p.alpha,p.project?.state,p.project?.sleeping,p.project?.offline,
      streams.get(p.id)?.generation,streams.get(p.id)?.cursor,streams.get(p.id)?.revision,p.members.map(m=>[m.role,m.title,m.phase,m.mode,m.lifecycle])])]);
    if(detail){
      if(!force&&teamKey===sig&&nodeLayer.querySelector('[data-idx]')){
        nodeLayer.querySelectorAll('[data-idx]').forEach(b=>b.setAttribute('aria-pressed',edit[0].members[Number(b.dataset.idx)]?.role===selected));
        field(key).visible(true);return
      }
      teamKey=sig
    }else{
      if(!force&&layoutKey===sig)return;
      layoutKey=sig;
      $('spacePager').hidden=maxPage===0;$('spacePage').textContent=(page+1)+' / '+(maxPage+1);
      if(!manualFold){collapsed=small||n>3;renderFeed()}
      if(focusId&&!edit.some(p=>p.id===focusId))activate('');
      $('spaceEmpty').hidden=n>0||!available;
      $('spaceView').classList.toggle('empty-sky',n===0&&available)
    }
    const core={x:w*.5,y:h*.5,r:detail?clamp(h*.074,20,32):clamp(Math.min(w,h)*.046,24,43)};
    const me=$(key+'Core');position(me,core);me.style.setProperty('--radius',core.r+'px');
    // The pager overlays the bottom of the stage on narrow displays. Keep
    // the full canvas and core, but reserve its toolbar row for hit testing.
    const pager=$('spacePager');
    const floor=detail||pager.hidden?h:clamp(pager.getBoundingClientRect().top-stage.getBoundingClientRect().top-4,64,h);
    const frag=document.createDocumentFragment();
    const teams=edit.map((p,i)=>{
      const spot=at(i,n,w,h,detail);
      const z=detail?1:zoom;
      const stream=streams.get(p.id);
      const links=Relations.weights([],Date.now(),stream?.links);
      const around=detail||n===1;
      const t={...p,...spot,rx:spot.rx*z,ry:spot.ry*z,links,generation:stream?.generation};
      t.members=Relations.arrange(t,core,around,w,Math.min(h,floor+22),scenes[key]?.teams[i]);
      if(!detail){
        const hit=document.createElement('button');
        hit.className='cloud-hit';hit.dataset.cloudHit=t.id;hit.type='button';hit.tabIndex=-1;
        hit.setAttribute('aria-hidden','true');position(hit,t);
        hit.style.width=2.22*t.rx+'px';hit.style.height=2.38*t.ry+'px';
        hit.onclick=()=>activate(t.id);
        frag.append(hit,teamButton(t,w,h,small,around,n,core))
      }
      const dense=t.members.length>(small?5:9)||(!detail&&n>3&&t.members.length>3);
      t.members.forEach((m,j)=>frag.append(memberButton(t,m,j,detail,dense)));
      return t
    });
    if(detail&&!members().length){
      const empty=document.createElement('p');empty.className='blank';empty.textContent='请编辑 team.toml 配置成员';frag.append(empty)
    }
    const focused=document.activeElement;
    let keep=null;
    if(nodeLayer.contains(focused)){
      keep=Array.from(frag.children).find(el=>el.dataset.idx===focused.dataset.idx&&el.dataset.cloudId===focused.dataset.cloudId&&el.dataset.projectId===focused.dataset.projectId&&el.dataset.cloudRole===focused.dataset.cloudRole)
    }
    nodeLayer.replaceChildren(frag);if(keep)keep.focus({preventScroll:true});
    if(!detail)for(const el of nodeLayer.children)expose(el,projectFor(el)===focusId);
    for(const t of teams)followTeam(t,nodeLayer,detail,core,w,floor);
    const f=field(key);
    scenes[key]={w,h,core,teams,detail,pageSize};
    f.layout(scenes[key]);f.visible(true);
  }
  function resize(){
    cancelAnimationFrame(resizeId);
    if(scenes.space&&((scenes.space.w<710)!==($('spaceStage').clientWidth<710)))manualFold=false;
    resizeId=requestAnimationFrame(()=>{draw('space');draw('team')})
  }
  function team(){
    if(shownTab==='team'&&mode==='graph')draw('team')
  }
  function hideTeam(){teamKey='';canvases.team?.visible(false)}
  function cancelReplay(){
    for(const timer of replays)clearTimeout(timer);
    replays=[];replayQueue=false;$('spaceReplay').innerHTML=icon('history')+'回放';
    clearTimeout(glowingRow);$('spaceFeed').querySelector('.is-replaying')?.classList.remove('is-replaying');
    for(const f of Object.values(canvases))f.cancelReplay();
    $('spaceTraffic').classList.remove('replaying')
  }
  function view(name){
    cancelReplay();closeDirectory();hideGuide();activate('');hint('');
    if(name!=='team')hideTeam();
    if(name!=='space'){
      canvases.space?.visible(false);
      if(document.fullscreenElement===$('spaceView'))document.exitFullscreen().catch(()=>{})
    }
    else{layoutKey='';render();resize()}
  }

  function closeDirectory(){
    $('spaceRoster').hidden=true;$('spaceDirectory').setAttribute('aria-expanded','false')
  }
  function toggleDirectory(){
    if(!$('spaceRoster').hidden)return closeDirectory();
    fillRoster();$('spaceRoster').hidden=false;$('spaceDirectory').setAttribute('aria-expanded','true')
  }
  function fillRoster(){
    const roster=$('spaceRoster'),frag=document.createDocumentFragment();
    for(const item of directory){
      const group=document.createElement('div');
      group.style.setProperty('--ink',item.pal[3]);
      const link=document.createElement('button');
      link.innerHTML='<i></i><b>'+esc(item.name)+'</b><small>'+esc(phaseLabel(item.project))+'</small>'+icon('right');
      link.onclick=()=>{closeDirectory();openProject(item.id)};
      group.append(link);
      for(const p of item.members){
        const call=document.createElement('button');
        call.innerHTML='<span>'+esc(p.title)+'</span><small>@'+esc(p.role)+'</small>';
        call.onclick=()=>{closeDirectory();openProject(item.id,'team','',p.role)};
        group.append(call)
      }
      frag.append(group)
    }
    const manage=document.createElement('button');manage.innerHTML=icon('grid')+'管理所有项目';manage.onclick=()=>showLibrary();frag.append(manage);
    roster.replaceChildren(frag)
  }
  const clock=ms=>new Date(ms).toLocaleTimeString('zh-CN',{hourCycle:'h23',hour:'2-digit',minute:'2-digit',second:'2-digit'});
  const who=role=>role==='operator'?'本机':'@'+role;
  let feedKey='';
  function edgeCaption(m){
    if(focusId===m.projectId)return [who(m.from),who(m.to)];
    if(m.from==='operator')return [who(m.from),m.title];
    if(m.to==='operator')return [m.title,who(m.to)];
    return [m.title,'内部通信']
  }
  function timeline(){
    const filter=$('spaceFilter').value;
    return collection.filter(m=>filter==='all'||(filter==='mine')===(m.from==='operator'||m.to==='operator'))
  }
  const feedLabels={
    retry_pending:'恢复中',push_failed:'通知失败',delivery_unknown:'结果待确认',team_failed:'托管失败',
    agentapi_accepted:'已通知',hook_signal:'已通知',hook_notice:'已通知',peer_signal:'已通知',
    codex_queued:'已入队',codex_steered:'已提交',codex_resumed:'已恢复',
    read:'已签收',replied:'已回复',silent:'静默',team_receipt:'已签收',team_replied:'已回复',
    team_queued:'排队中',team_running:'处理中'
  };
  function updateLine(line,m){
    const route=m.route||'unknown';
    if(line.dataset.route===route)return;
    line.dataset.route=route;
    const label=Object.hasOwn(feedLabels,route)?feedLabels[route]:m.reply?'回复':'发送';
    const [sender,dest]=edgeCaption(m);
    line.querySelector('span').textContent=label;
    line.style.setProperty('--ink',m.fail?'#ff866c':shades(m.projectId)[3]);
    line.title=m.title+' · '+stamp(m.ts,true)+(m.reply&&label!=='回复'?' · 回复':'')+' · '+label+' · 回放这条通信';
    line.setAttribute('aria-label',line.title+' '+sender+' → '+dest)
  }
  function renderFeed(){
    $('spaceTraffic').classList.toggle('folded',collapsed);
    $('spaceFold').setAttribute('aria-expanded',!collapsed);
    const visible=timeline();
    const rows=visible.slice(0,4),node=$('spaceFeed');
    const key=JSON.stringify([focusId,$('spaceFilter').value,rows.map(x=>[x.projectId,x.seq,x.ts,x.title,x.generation,x.reply])]);
    // A receipt changes only the label and ink. Keep keyboard focus and
    // any manual replay highlight on the original button.
    if(feedKey===key){
      rows.forEach((m,i)=>updateLine(node.children[i],m));
      return
    }
    feedKey=key;
    node.replaceChildren();
    $('spaceReplay').disabled=!visible.length;
    if(!visible.length){
      const empty=document.createElement('p');empty.textContent=collection.length?'尚无此类通信':'等待团队通信';node.append(empty)
    }
    for(const m of rows){
      const line=document.createElement('button');
      line.dataset.replay=m.seq;line.dataset.projectId=m.projectId;
      const [sender,dest]=edgeCaption(m);
      line.innerHTML='<time>'+esc(clock(m.ts))+'</time><i></i><b>'+esc(sender)+'</b>'+icon(dest==='内部通信'?'relay':m.reply?'sendBack':'flight')+'<b>'+esc(dest)+'</b><span></span>'+icon('play');
      updateLine(line,m);
      line.onclick=()=>{cancelReplay();sendLight(m,true);hint('回放 · '+clock(m.ts)+'   '+edgeCaption(m).join(' → '))};
      node.append(line)
    }
  }
  function sendLight(m,replay=false){
    const stream=streams.get(m.projectId);
    if(!stream||stream.generation!==m.generation)return;
    if(replay)m=stream.latest.find(edge=>edge.seq===m.seq)||m;
    const key=shownTab==='space'?'space':shownTab==='team'&&mode==='graph'&&activeProject===m.projectId?'team':null;
    window.dispatchEvent(new CustomEvent('hiai:signal',{detail:{projectId:m.projectId,seq:m.seq,from:m.from,to:m.to,replay}}));
    if(!key||document.hidden)return;
    if(replay){
      const row=[...$('spaceFeed').children].find(x=>x.dataset.projectId===m.projectId&&Number(x.dataset.replay)===m.seq);
      $('spaceFeed').querySelector('.is-replaying')?.classList.remove('is-replaying');
      row?.classList.add('is-replaying');clearTimeout(glowingRow);
      glowingRow=setTimeout(()=>row?.classList.remove('is-replaying'),1600);
      if(innerWidth<710){collapsed=true;renderFeed()}
    }
    if(key==='space'&&!scenes.space?.teams.some(t=>t.id===m.projectId)){
      const id=directory.findIndex(t=>t.id===m.projectId);
      if(id<0)return;
      if(replay){page=Math.floor(id/(scenes.space?.pageSize||8));draw('space',true)}
      else{hint(edgeCaption(m).join(' → '));return}
    }
    const area=$(key==='space'?'spaceNodes':'cards');
    for(const id of [m.from,m.to]){
      const node=id==='operator'?$(key+'Core'):[...area.children].find(b=>key==='team'?members()[b.dataset.idx]?.role===id:b.dataset.projectId===m.projectId&&b.dataset.cloudRole===id);
      if(node){
        node.classList.add('shining');
        clearTimeout(node.glowEnd);node.glowEnd=setTimeout(()=>node.classList.remove('shining'),stoppedMotion()?700:1450)
      }
    }
    if(!stoppedMotion())canvases[key]?.signal({...m,replay})
  }
  function playLast(){
    if(replayQueue){cancelReplay();hint('');return}
    const play=timeline().slice(0,6).reverse();
    if(!play.length)return;
    if(frozen&&!reduced.matches){frozen=false;setMotion()}
    replayQueue=true;$('spaceTraffic').classList.add('replaying');$('spaceReplay').innerHTML=icon('stop')+'结束回放';
    play.forEach((m,i)=>replays.push(setTimeout(()=>{
      if(streams.get(m.projectId)?.generation!==m.generation)return;
      sendLight(m,true);hint('回放  '+(i+1)+' / '+play.length+'   ·   '+clock(m.ts)+'   '+edgeCaption(m).join(' → '),2000)
    },i*920)));
    replays.push(setTimeout(()=>{cancelReplay();hint('')},play.length*920+900))
  }
  function render(){
    if(shownTab!=='space')return;
    document.title='团队引力场 · HIAI';
    const num=directory.reduce((v,t)=>v+(t.members.length||t.project.members||0),0);
    $('spaceStats').innerHTML='<b>'+directory.length+'</b> 个团队<span></span><b>'+num+'</b> 位成员';
    $('spaceNotice').textContent=collectionWarning;
    $('spaceNotice').hidden=!collectionWarning;
    renderFeed();draw('space')
  }
  let collectionWarning='';
  function connection(live){
    $('spaceNew').disabled=!live;
    if(!live){
      for(const el of all('nav [data-tab="team"],nav [data-tab="log"]'))el.disabled=true
    }
  }
  async function edgePage(p,prev){
    let state=prev;
    const {accept,arrivals:delta}=Relations.traffic(p.id,prev,{
      status:m=>typeof m.route==='string'?{route:m.route,fail:failed(m.route)}:null,
      details:m=>({title:teamName(p),reply:m.reply===true})
    });
    for(let batch=0;batch<32;batch++){
      const h={...headers,'X-HIAI-Project':p.id};
      if(state){h['X-HIAI-After']=String(state.cursor);h['X-HIAI-Generation']=state.generation}
      const res=await fetch('/api/traffic',{headers:h});
      if(!res.ok)throw Error('通信元数据暂不可用');
      const next=await res.json();
      state=accept(next);
      if(!next.more)return {state,delta};
    }
    throw Error('增量跨度过大，已停止读取')
  }
  let queued,reading;
  async function collect(next){
    const projects=next.projects||[],known=new Set(projects.filter(configured).map(p=>p.id));
    const oldGeneration=[...streams].map(([id,s])=>[id,s.generation]);
    let warn=0;
    for(const id of streams.keys())if(!known.has(id))streams.delete(id);
    for(const id of slots.keys())if(!known.has(id))slots.delete(id);
    const list=projects.filter(configured).sort((a,b)=>(b.members||0)-(a.members||0)||a.id.localeCompare(b.id));
    list.forEach(p=>slot(p.id));
    const queue=list.slice(),incoming=[];
    async function worker(){
      while(queue.length){
        const p=queue.shift(),prev=streams.get(p.id);
        try{
          const result=await edgePage(p,prev);
          if(!rowFor(p.id))continue;
          streams.set(p.id,result.state);incoming.push(...result.delta)
        }catch{streams.delete(p.id);warn++}
      }
    }
    await Promise.all(Array.from({length:Math.min(5,queue.length)},worker));
    if(oldGeneration.some(([id,g])=>streams.get(id)?.generation!==g)){
      closeDirectory();cancelReplay();hint('');activate('')
    }
    for(const f of Object.values(canvases))if(f.pulses.length)f.pulses=Relations.syncPulses(f.pulses,streams);
    directory=list.filter(p=>p.members||p.team_name||streams.get(p.id)?.members.length).map(theTeam).sort((a,b)=>a.index-b.index);
    collection=directory.flatMap(p=>streams.get(p.id)?.latest||[]).sort((a,b)=>b.ts-a.ts||b.seq-a.seq);
    const missing=projects.filter(p=>!enabled(p)).length;
    collectionWarning=warn?'部分团队暂时无法读取通信记录':next.watch_errors?'部分项目未能开启实时通知':missing?missing+' 个项目暂不可用':'';
    available=true;
    $('version').textContent='v'+next.version;
    if(shownTab==='space'){
      if(!enabled(rowFor(highlight)))highlight=directory[0]?.id||projects.find(enabled)?.id||'';
      for(const el of all('nav [data-tab="team"],nav [data-tab="log"]'))el.disabled=!enabled(rowFor(highlight))||!streamReady;
      render()
    }
    if(shownTab==='team'&&mode==='graph')team();
    if(incoming.length){
      if(replayQueue){cancelReplay();hint('')}
      incoming.sort((a,b)=>a.ts-b.ts||a.seq-b.seq).forEach(edge=>sendLight(edge))
    }
  }
  // Drain invalidations serially. The cursor belongs to the accepted generation,
  // never to the current tab. No timers or endpoint polling drive the feed.
  function refresh(catalogue){
    queued=catalogue;
    if(!reading)reading=(async()=>{
      try{while(queued){const batch=queued;queued=null;await collect(batch)}}
      finally{reading=null}
    })();
    return reading
  }
  function setZoom(n){
    zoom=clamp(Math.round(n*10)/10,.6,1.4);
    $('spaceScale').textContent=Math.round(zoom*100)+'%';
    $('spaceMinus').disabled=zoom<=.6;$('spacePlus').disabled=zoom>=1.4;
    draw('space',true)
  }
  $('spaceDirectory').onclick=$('spaceCore').onclick=toggleDirectory;
  $('teamCore').onclick=()=>showSpace();
  $('spaceNew').onclick=$('spaceCreate').onclick=()=>showProjectForm('create');
  $('spaceAttach').onclick=()=>showProjectForm('attach');
  setupRollovers();
  $('spacePause').onclick=()=>{frozen=!frozen;setMotion();if(frozen)cancelReplay()};
  $('spaceFold').onclick=()=>{manualFold=true;collapsed=!collapsed;renderFeed()};
  $('spaceReplay').onclick=playLast;
  $('spaceFilter').onchange=()=>{cancelReplay();hint('');renderFeed()};
  $('spaceReset').onclick=()=>{page=0;setZoom(1);closeDirectory()};
  $('spacePlus').onclick=()=>setZoom(zoom+.1);
  $('spaceMinus').onclick=()=>setZoom(zoom-.1);
  $('spaceScale').onclick=()=>setZoom(1);
  $('spacePrev').onclick=()=>{page=page>0?page-1:Math.ceil(directory.length/scenes.space.pageSize)-1;draw('space')};
  $('spaceNext').onclick=()=>{page=(page+1)%Math.ceil(directory.length/scenes.space.pageSize);draw('space')};
  $('spaceExpand').onclick=async()=>{
    try{if(document.fullscreenElement)await document.exitFullscreen();else await $('spaceView').requestFullscreen()}
    catch{hint('当前窗口不支持全屏')}
  };
  document.addEventListener('fullscreenchange',()=>{
    const expanded=!!document.fullscreenElement;
    $('spaceExpand').innerHTML=icon(expanded?'shrink':'expand');
    $('spaceExpand').title=expanded?'退出全屏':'全屏';resize()
  });
  document.addEventListener('keydown',e=>{
    if(e.key==='Escape'&&!document.querySelector('dialog[open]')){
      if(!$('spaceLegend').hidden)hideGuide();
      else if(focusId)activate('');
      else if(!$('spaceRoster').hidden)closeDirectory();
      else if(replayQueue){cancelReplay();hint('')}
      else if(shownTab==='team'&&!e.target.closest('input,textarea,select'))showSpace()
    }
  });
  document.addEventListener('visibilitychange',()=>{
    for(const f of Object.values(canvases))if(f.enabled){f.last=0;f.dirty=true;f.schedule()}
  });
  const watcher=new ResizeObserver(resize);watcher.observe($('spaceStage'));watcher.observe($('field'));
  reduced.addEventListener('change',setMotion);setMotion();
  return {refresh,render,view,resize,connection,team,hideTeam}
})();
