"use strict";

// This viewer has no management client, no controls and no names. The server
// supplies local aliases only. Nothing is posted, including on shutdown.
(()=>{
  const root=document.body, canvas=document.getElementById('boardCanvas');
  const field=new Particles.Field(canvas);
  const reduced=matchMedia('(prefers-reduced-motion: reduce)');
  const aliases=new Map();
  let teams=[], cached=new Map(), version='', connected=false, resizeFrame=0;
  let timer=0, backoff=750, stream=null, suspended=false;
  const forbidden=new Error('unavailable');
  const requested=Number(root.dataset.fps);
  const fixed=Number.isInteger(requested)&&requested>=1&&requested<=120;
  if(fixed)field.setFps(requested);
  let paused=false;
  // An explicit standalone rate also works in URL hosts that do not
  // forward Wallpaper Engine settings. Browser tabs otherwise stay adaptive.
  window.wallpaperPropertyListener={
    applyGeneralProperties(props){
      const fps=props?.fps;
      if(!fixed&&Number.isInteger(fps)&&fps>0)field.setFps(Math.min(fps,120))
    },
    setPaused(value){
      if(typeof value!=='boolean'||paused===value)return;
      paused=value;
      if(!paused&&!suspended)paint();
      motion()
    }
  };

  function access(){
    const fragment=location.hash.slice(1);
    if(location.hash)history.replaceState(null,'',location.pathname);
    let value=fragment;
    try{
      if(!value)value=sessionStorage.getItem('board-access')||'';
      if(!/^[a-f0-9]{32,128}$/i.test(value)){
        sessionStorage.removeItem('board-access');return ''
      }
      sessionStorage.setItem('board-access',value)
    }catch{
      if(!/^[a-f0-9]{32,128}$/i.test(value))return ''
    }
    return value
  }
  let key=access();

  // No HUD, labels, pagination, or peripheral controls. Larger collections
  // grow out from the centre in concentric bands, without losing any team.
  function place(i,n,w,h){
    const tall=w<h;
    if(n===1){
      return {x:w/2,y:h/2,rx:Math.min(w*.374,h*.53),ry:Math.min(w*.329,h*.354),angle:-.22}
    }
    if(n===2){
      const side=i?1:-1;
      if(tall)return {x:w*(.5+side*.046),y:h*(.5+side*.238),
                        rx:Math.min(w*.348,h*.24),ry:Math.min(w*.24,h*.153),angle:side*.19};
      const rx=Math.min(w*.165,h*.307);
      return {x:w*(.5+side*.224),y:h*(.5+side*.113),rx,ry:Math.min(h*.205,rx*.79),angle:side*.20}
    }
    const bands=Math.ceil((Math.sqrt(n+1)-1)/2);
    let start=0;
    for(let ring=1;ring<=bands;ring++){
      const end=Math.round(n*ring*(ring+1)/(bands*(bands+1)));
      if(i>=end){start=end;continue}
      const size=end-start;
      const theta=2*Math.PI*(i-start)/size-Math.PI/2+(size%2===0?Math.PI/size:0)+.12*(ring-1);
      const dist=(ring+.22)/(bands+.22);
      const x=w*(.5+Math.cos(theta)*.329*dist);
      const y=h*(.5+Math.sin(theta)*.315*dist);
      const rx=Math.min(w*.164,h*.221,Math.min(w,h)*1.03*dist/size,Math.min(w,h)*.238/bands);
      return {x,y,rx,ry:rx*(tall?.91:.75),angle:.23*Math.sin(theta+1.2)}
    }
  }

  function paint(){
    const w=root.clientWidth,h=root.clientHeight;
    if(!w||!h||document.hidden||paused)return;
    const core={x:w/2,y:h/2,r:Math.max(15,Math.min(56,Math.min(w,h)*.046))};
    const clouds=teams.map(({id},i)=>{
      const data=cached.get(id), index=aliases.get(id);
      const pos=place(i,teams.length,w,h);
      const links=Relations.weights([],Date.now(),data.links);
      const t={...pos,id,index,links,alpha:.95,pal:Particles.palettes[index%Particles.palettes.length],
        seed:Particles.hash('orbit-'+index),generation:data.generation,
        ambient:true,members:data.members};
      t.members=Relations.arrange(t,core,teams.length===1,w,h,field.scene?.teams[i]);
      return t
    });
    canvas.dataset.teams=String(clouds.length);
    field.layout({w,h,core,teams:clouds,ambient:true,detail:false})
  }
  function motion(){
    field.motion(reduced.matches||!connected);
    field.visible(!document.hidden&&!suspended&&!paused)
  }
  function resize(){
    cancelAnimationFrame(resizeFrame);
    resizeFrame=requestAnimationFrame(paint)
  }
  function state(next){
    const before=connected;
    connected=next==='live';
    root.dataset.state=next;
    if(before!==connected||next==='invalid')motion()
  }
  const api=async(path,abort,extra={})=>{
    const res=await fetch(path,{headers:{Authorization:'Bearer '+key,...extra},
      method:'GET',cache:'no-store',credentials:'omit',redirect:'error',signal:abort.signal});
    if(res.status===401||res.status===403)throw forbidden;
    if(path==='/api/board/traffic'&&res.status===400)return null;
    if(!res.ok)throw Error('offline');
    return res
  };

  async function pull(id,abort){
    let previous=cached.get(id), arrivals=[];
    for(let batch=0;batch<32;batch++){
      const headers={'X-HIAI-Project':id};
      if(previous){
        headers['X-HIAI-After']=String(previous.cursor);
        headers['X-HIAI-Generation']=previous.generation
      }
      const response=await api('/api/board/traffic',abort,headers);
      if(!response)return null;
      const data=await response.json();
      if(data.project_id!==id||!Number.isSafeInteger(data.cursor)||!Array.isArray(data.members)||!Array.isArray(data.messages))throw Error('invalid snapshot');
      const reset=!previous||data.reset||data.generation!==previous.generation;
      if(reset)arrivals=[];
      let last=reset?0:previous.cursor;
      const edges=[];
      for(const m of data.messages){
        if(!Number.isSafeInteger(m.seq)||m.seq<=last||m.seq>data.cursor)continue;
        const edge={from:m.from,to:m.to,ts:m.ts,fail:m.fail===true};
        last=m.seq;edges.push(edge);
        if(!reset&&arrivals.length<512)arrivals.push({...edge,projectId:id,generation:data.generation})
      }
      if(!reset&&data.cursor<previous.cursor||data.more&&data.cursor<=(previous?.cursor||0))throw Error('invalid cursor');
      const links=Relations.weights(edges,Date.now(),reset?null:previous.links,reset?data.gravity:null);
      previous={cursor:data.cursor,generation:data.generation,members:data.members,links};
      if(!data.more)return {previous,arrivals}
    }
    return null
  }

  async function refresh(abort){
    const roster=await (await api('/api/board',abort)).json();
    if(!Array.isArray(roster.teams))throw Error('no roster');
    const queue=roster.teams.slice(), results=new Map();
    async function worker(){
      while(queue.length){
        const {id}=queue.shift();
        const data=await pull(id,abort);
        if(data)results.set(id,data)
      }
    }
    await Promise.all(Array.from({length:Math.min(4,queue.length)},worker));
    if(abort.signal.aborted||stream!==abort)return;
    const current=roster.teams.filter(t=>results.has(t.id));
    for(const id of aliases.keys())if(!results.has(id))aliases.delete(id);
    const used=new Set(aliases.values());
    let candidate=0;
    for(const t of current){
      if(!aliases.has(t.id)){
        while(used.has(candidate))candidate++;
        aliases.set(t.id,candidate);used.add(candidate)
      }
    }
    teams=current.sort((a,b)=>aliases.get(a.id)-aliases.get(b.id));
    cached=new Map(teams.map(({id})=>[id,results.get(id).previous]));
    const signature=JSON.stringify(teams.map(({id})=>[id,cached.get(id).generation,cached.get(id).cursor]));
    if(signature!==version){
      field.pulses=field.pulses.filter(m=>cached.get(m.projectId)?.generation===m.generation);
      version=signature;paint()
    }
    state('live');backoff=750;
    if(!document.hidden&&!reduced.matches){
      for(const {arrivals} of results.values())for(const edge of arrivals)field.signal(edge)
    }
  }

  // Subscribe before reading the initial snapshot. Retry broken streams with
  // backoff, never poll the data endpoints. The last valid frame stays dimmed.
  async function connect(){
    if(suspended||!key||stream)return;
    clearTimeout(timer);
    const abort=stream=new AbortController();
    let denied=false;
    try{
      const res=await api('/api/events',abort);
      const reader=res.body.getReader(),decoder=new TextDecoder();
      let tail='';
      for(;;){
        const {value,done}=await reader.read();
        if(done)break;
        tail+=decoder.decode(value,{stream:true});
        const parts=tail.split(/\r?\n\r?\n/);tail=parts.pop();
        if(tail.length>8192)throw Error('invalid stream');
        if(parts.some(p=>/^data:\s*(?:ready|update)\s*$/m.test(p)))await refresh(abort)
      }
    }catch(error){denied=error===forbidden}
    finally{
      abort.abort();
      if(stream!==abort)return;
      stream=null;
      if(denied){
        key='';
        try{sessionStorage.removeItem('board-access')}catch{}
        teams=[];cached.clear();aliases.clear();version='';state('invalid');paint()
      }else if(!suspended){
        state('offline');
        if(!document.hidden){timer=setTimeout(connect,backoff);backoff=Math.min(backoff*2,30000)}
      }
    }
  }
  window.addEventListener('resize',resize);
  reduced.addEventListener('change',motion);
  document.addEventListener('visibilitychange',()=>{
    if(document.hidden){clearTimeout(timer);field.visible(false)}
    else{paint();motion();if(!stream&&root.dataset.state!=='invalid')connect()}
  });
  window.addEventListener('pagehide',()=>{
    suspended=true;clearTimeout(timer);field.visible(false);stream?.abort();stream=null
  });
  window.addEventListener('pageshow',()=>{
    if(suspended){
      suspended=false;paint();motion();
      if(root.dataset.state!=='invalid')connect()
    }
  });
  paint();motion();
  if(key)connect();else state('invalid')
})();
