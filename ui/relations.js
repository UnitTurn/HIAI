"use strict";

// Affinity is computed locally from the most recent visible edges. Message text,
// thread identity and absolute paths never enter the layout.
const Relations=(()=>{
  const key=(a,b)=>JSON.stringify(a<b?[a,b]:[b,a]);
  // Edges are symmetric. Operator activity fades faster than peer exchanges.
  const operatorHalfLife=10*60_000,roleHalfLife=60*60_000;
  const halfLife=(a,b)=>a==='operator'||b==='operator'?operatorHalfLife:roleHalfLife;
  const decay=(ms,period)=>.5**(Math.max(0,ms)/period);
  // A snapshot includes the current bindings' entire history as pair totals.
  // Deltas add new edges and adjust only edges whose failure flag flipped.
  // The replay buffer is never added to a snapshot's pair totals.
  function weights(history=[],now=Date.now(),previous=null,gravity=null,corrections=[]){
    if(!Number.isFinite(now))now=Date.now();
    const pairs=new Map();
    if(gravity){
      if(!Number.isFinite(gravity.at)||!Array.isArray(gravity.pairs))throw Error('invalid gravity snapshot');
      for(const p of gravity.pairs){
        if(!Number.isFinite(p.mass)||p.mass<0||p.from===p.to)throw Error('invalid gravity pair');
        const period=halfLife(p.from,p.to);
        pairs.set(key(p.from,p.to),{period,mass:p.mass*decay(now-gravity.at,period)})
      }
    }else{
      if(previous){
        for(const [k,{mass,period}] of previous.pairs){
          pairs.set(k,{period,mass:mass*decay(now-previous.now,period)})
        }
      }
      function adjust(m,sign){
        if(m.from===m.to||!Number.isFinite(m.ts))return;
        const id=key(m.from,m.to),period=halfLife(m.from,m.to);
        const mass=Math.max(0,(pairs.get(id)?.mass||0)+sign*decay(now-m.ts,period));
        pairs.set(id,{period,mass})
      }
      for(const m of corrections)adjust(m,m.fail?-1:1);
      for(const m of history)if(!m.fail)adjust(m,1)
    }
    return {now,pairs,pair:(a,b)=>pairs.get(key(a,b))?.mass||0}
  }
  // Stage one pull privately. A later page can correct an earlier arrival
  // before it animates, without mutating the last committed frame on abort.
  function traffic(id,previous,{status,details,limit=Infinity}){
    const arrivals=[];
    let latest=previous?previous.latest.map(m=>({...m})):[];
    function accept(page){
      const {generation,cursor,members,messages}=page;
      if(page.project_id!==id||!Number.isSafeInteger(cursor)||!Array.isArray(members)||!Array.isArray(messages))throw Error('invalid traffic snapshot');
      const reset=!previous||page.reset||generation!==previous.generation;
      let last=reset?0:previous.cursor;
      if(cursor<last||page.more&&cursor===last)throw Error('invalid traffic cursor');
      const corrections=[],fresh=[];
      if(reset){latest=[];arrivals.length=0}
      else if(Array.isArray(page.updates)&&page.updates.length){
        const updates=new Map(page.updates.map(u=>[u.seq,u]));
        for(const edge of latest){
          const row=updates.get(edge.seq);
          if(!row)continue;
          const patch=status(row);
          if(!patch)continue;
          if(patch.fail!==edge.fail)corrections.push(edge);
          Object.assign(edge,patch)
        }
      }
      for(const m of messages){
        const {seq,ts,from,to}=m;
        if(!Number.isSafeInteger(seq)||seq<=last||seq>cursor)continue;
        last=seq;
        const edge={projectId:id,generation,seq,ts,from,to,fail:false,...details?.(m),...status(m)};
        fresh.push(edge);
        if(!reset&&arrivals.length<limit)arrivals.push(edge)
      }
      const links=weights(fresh,Date.now(),reset?null:previous.links,reset?page.gravity:null,corrections);
      // A correction can change the layout even at an unchanged cursor.
      const revision=(previous?.revision||0)+Number(reset||corrections.length>0);
      latest=latest.concat(fresh).slice(-64);
      previous={members,cursor,generation,latest,links,revision};
      return previous
    }
    return {accept,arrivals}
  }
  function syncPulses(pulses,streams){
    return pulses.filter(pulse=>{
      const stream=streams.get(pulse.projectId);
      if(!stream||stream.generation!==pulse.generation)return false;
      const edge=stream.latest.find(m=>m.seq===pulse.seq);
      if(edge)pulse.fail=edge.fail;
      return true
    })
  }
  function leader(members){
    const marked=members.findIndex(m=>m.lead===true);
    if(marked>=0)return marked;
    const tests=[
      m=>m.role.toLowerCase()==='lead',
      m=>['leader','owner','team_lead','team-lead'].includes(m.role.toLowerCase()),
      m=>/总负责人|项目负责人|团队负责人|项目统筹|团队统筹/.test(m.title),
      m=>/负责人|统筹|项目经理|主编|组长/.test(m.title),
      m=>['coord','manager','coordinator','editor'].includes(m.role.toLowerCase())
    ];
    for(const test of tests){
      const found=members.findIndex(test);if(found>=0)return found
    }
    return -1
  }
  // Use neutral seeds and soft tethers, with no reserved places. The black
  // hole shares the pair potential and stays at the origin of the scene.
  function arrange(t,core,around,w,h,previous){
    const lead=leader(t.members),n=t.members.length;
    if(!n)return [];
    const x0=t.x,y0=t.y,rx=t.rx,ry=t.ry;
    const size=Math.sqrt(rx*ry);
    const old=previous?.motion;
    const reuse=old&&previous.id===t.id&&previous.generation===t.generation&&
      old.around===around&&old.w===w&&old.h===h&&old.x0===x0&&old.y0===y0&&previous.rx===rx&&previous.ry===ry&&
      previous.members.length===n&&t.members.every((p,i)=>previous.members[i].role===p.role&&previous.members[i].lead===(i===lead));
    const gap=t.ambient?Math.max(19,Math.min(42,size*.094)):Math.min(36,Math.max(29,size*.37));
    // Increase personal space only at close range. Keep gap as the length
    // scale for the message spring and the long-range part of the pressure.
    const spacing=1.5*gap;
    const horizon=core.r*1.57+spacing/2;
    const drift=Math.max(2.4,Math.min(20,Math.min(rx,ry)*.056));
    const nodes=t.members.map((m,i)=>{
      const phase=(i+1)*2.39996+(t.index||0)*1.731;
      const angle=i*2.39996-1.19+.13*Math.sin(phase);
      const radial=Math.sqrt((i+.5)/n);
      const radius=(around?.58+.2*radial:.76*radial)*(1+.08*Math.cos(phase));
      const ax=x0+rx*radius*Math.cos(angle),ay=y0+ry*radius*Math.sin(angle);
      const prev=reuse&&previous.members[i];
      return {role:m.role,title:m.title,phase:m.phase,lead:i===lead,ax,ay,seed:phase,
        x:prev?prev.x:ax,y:prev?prev.y:ay,vx:prev?prev.vx:0,vy:prev?prev.vy:0,fx:0,fy:0,light:prev?prev.light:0,driftX:0,driftY:0}
    });
    const motion=t.motion={w,h,x0,y0,around,seconds:reuse?old.seconds:0,advance};
    t.x=reuse?previous.x:x0;t.y=reuse?previous.y:y0;t.scale=reuse?previous.scale:1;
    previous=null;
    const edges=[];
    for(let i=0;i<n;i++){
      const a=nodes[i];
      for(let j=i+1;j<=n;j++){
        const b=j===n?core:nodes[j],fixed=b===core;
        const mass=t.links.pair(a.role,fixed?'operator':b.role);
        const contact=fixed?horizon:spacing;
        edges.push({a,b,mass,fixed,contact,bias:fixed&&a.lead?.21:0})
      }
    }
    let age=0;
    // Settle the initial snapshot without animating old traffic. Subsequent
    // snapshots inherit position and velocity, never a list of groups.
    if(!reuse)for(let i=0;i<100;i++)integrate(1/60,1,1,true);
    function advance(dt,now){
      if(!(dt>0)||!Number.isFinite(dt))return;
      age=Math.max(age+dt*1000,Number.isFinite(now)?now-t.links.now:0);
      const operatorCool=decay(age,operatorHalfLife),roleCool=decay(age,roleHalfLife);
      const elapsed=Math.min(.25,dt);
      const steps=Math.ceil(elapsed*60),step=elapsed/steps;
      for(let i=0;i<steps;i++){
        motion.seconds+=step;integrate(step,operatorCool,roleCool,false)
      }
    }
    function integrate(dt,operatorCool,roleCool,initial){
      const s=motion.seconds;
      for(const p of nodes){
        const k=p.seed,amp=initial?0:drift;
        const dx=amp*(.8*Math.sin(s*.427+k)+.36*Math.cos(s*.211+k*1.7));
        const dy=amp*(.74*Math.cos(s*.372+k*1.31)+.35*Math.sin(s*.191+k));
        p.fx=0;p.fy=0;p.light=0;p.driftX=dx;p.driftY=dy
      }
      let activity=0;
      for(const e of edges){
        const {a,b,fixed}=e;
        const dx=b.x-a.x,dy=b.y-a.y,d2=dx*dx+dy*dy;
        const weight=e.mass*(fixed?operatorCool:roleCool);
        // A softened spring with short-range pressure. Pair forces add; they
        // are never divided by the number of partners. No component sorting.
        const pull=(1.4*weight+e.bias)/Math.sqrt(1+d2/(1.6*gap*gap));
        // Multiplying by the displacement gives inverse-distance and
        // inverse-cube pressure. Physical overlap is handled below.
        const inv=1/Math.max(1,d2),near=spacing*spacing*inv;
        const push=1.25*gap*gap*inv+3.6*near*near;
        const f=pull-push;
        a.fx+=dx*f;a.fy+=dy*f;a.light+=weight;
        if(!fixed){b.fx-=dx*f;b.fy-=dy*f;b.light+=weight}
        activity=Math.max(activity,weight)
      }
      // Semi-implicit damped integration, capped for a long gap between frames.
      const drag=Math.exp(-6.5*dt),accel=6.5*dt;
      for(const p of nodes){
        const tether=.06+.94/(1+p.light*.8);
        const wall=8*Math.max(0,Math.hypot((p.x-x0)/rx,(p.y-y0)/ry)-.82)**2;
        // Inertia damps high-degree nodes without altering force balance.
        const step=accel/(1+p.light*.21);
        p.fx+=tether*(p.ax+p.driftX-p.x)+wall*(x0-p.x);
        p.fy+=tether*(p.ay+p.driftY-p.y)+wall*(y0-p.y);
        p.vx=(p.vx+p.fx*step)*drag;p.vy=(p.vy+p.fy*step)*drag;
        const limit=Math.min(1,1.8*size/(Math.hypot(p.vx,p.vy)||1));
        p.vx*=limit;p.vy*=limit;
        p.x+=p.vx*dt;p.y+=p.vy*dt
      }
      // Only project actual overlap. No nearest-to-core ranking, including
      // for the lead. Cancel closing velocity along the collision normal.
      for(let pass=0;pass<3;pass++){
        for(const {a,b,contact,fixed} of edges){
          let dx=b.x-a.x,dy=b.y-a.y;
          if(dx*dx+dy*dy>=contact*contact)continue;
          if(!dx&&!dy){dx=.001*Math.sin(a.seed);dy=.001*Math.cos(a.seed)}
          const d=Math.hypot(dx,dy),nx=dx/d,ny=dy/d;
          const share=fixed?1:.5,move=(contact-d)*share;
          const close=Math.max(0,(a.vx-(fixed?0:b.vx))*nx+(a.vy-(fixed?0:b.vy))*ny)*share;
          a.x-=nx*move;a.y-=ny*move;a.vx-=nx*close;a.vy-=ny*close;
          if(!fixed){
            b.x+=nx*move;b.y+=ny*move;b.vx+=nx*close;b.vy+=ny*close
          }
        }
        for(const p of nodes){
          p.x=Math.max(26,Math.min(w-26,p.x));p.y=Math.max(22,Math.min(h-42,p.y))
        }
      }
      // The envelope follows the net displacement of its members, including
      // communications with the central operator, rather than a separate pull.
      let dx=0,dy=0;
      for(const p of nodes){dx+=p.x-p.ax;dy+=p.y-p.ay}
      const ratio=.55/n,blend=initial?1:1-Math.exp(-dt*3.4);
      t.x+=(x0+dx*ratio-t.x)*blend;t.y+=(y0+dy*ratio-t.y)*blend;
      t.scale+=(1-.065*(1-Math.exp(-activity/3))-t.scale)*blend
    }
    return nodes
  }
  return {weights,traffic,syncPulses,arrange,leader}
})();
