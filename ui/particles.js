"use strict";

// All geometry is generated locally. The colour and phase of a team are stable
// across catalogue updates. Only actual member anchors can emit a message.
const Particles=(()=>{
  const TAU=Math.PI*2, {cos,sin,pow,min,max,sqrt,abs}=Math;
  const palettes=[
    ['#59ffde','#17bff3','#5247fa','#76f4ed'],
    ['#ffdda1','#ff7663','#d9379a','#ffb987'],
    ['#d5c4ff','#a786ff','#5f4beb','#baa4ff'],
    ['#d9ff89','#67da91','#12ad94','#abef9b'],
    ['#ffc8eb','#f47ccb','#9950d7','#ffa1d9'],
    ['#c7e6ff','#6a9cff','#475be3','#a7c8ff'],
    ['#effd9b','#ffc251','#e77935','#ffda75'],
    ['#b8ffe1','#33eeb6','#158dcc','#7af6c4']
  ];
  function hash(v){let h=2166136261;for(const c of v)h=Math.imul(h^c.charCodeAt(0),16777619);return h>>>0}
  function rng(seed){let n=seed;return ()=>{n=(Math.imul(1664525,n)+1013904223)>>>0;return n/4294967296}}
  const rgb=hex=>[1,3,5].map(i=>parseInt(hex.slice(i,i+2),16));
  const rgba=(hex,a)=>'rgba('+rgb(hex).join(',')+','+a+')';
  function ring(c,x,y,r,color,width=1){
    c.beginPath();c.arc(x,y,r,0,TAU);c.lineWidth=width;c.strokeStyle=color;c.stroke()
  }
  function flare(c,x,y,r,col,a){
    const g=c.createRadialGradient(x,y,0,x,y,r);
    g.addColorStop(0,rgba(col,a));g.addColorStop(.22,rgba(col,a*.54));g.addColorStop(.57,rgba(col,a*.14));g.addColorStop(1,rgba(col,0));
    c.fillStyle=g;c.fillRect(x-r,y-r,2*r,2*r)
  }
  // A folded, tilted toroidal shell, with a diffuse volume and narrow streams
  // of ejecta. Particles are independent 3D vertices, not rotated bitmaps.
  function cloud(seed,n,palette,kind){
    const rand=rng(seed),noise=()=>rand()+rand()+rand()-1.5;
    const out=new Float32Array(n*9);
    const col=palette.map(rgb),phase=(seed%71)/71*TAU;
    const dir=kind%2?1:-1;
    for(let i=0;i<n;i++){
      const u=rand()*TAU,group=rand(),dust=group<.18, filament=group>.61;
      let v=rand()*TAU;
      if(filament)v=(i%7)*TAU/7+noise()*.095;
      const wave=u*2+phase;
      const beta=v+u*2*dir+.68*sin(wave+.45*v);
      const fuzz=dust?.31:filament?.012:.042;
      const ridge=.5+.5*cos(wave+v);
      const tube=.30+.09*sin(wave+1.3)+.035*sin(5*u+phase);
      let r=.58+tube*cos(beta)+.10*sin(3*u+phase)+.075*cos(2*u-phase)+noise()*fuzz;
      let z=tube*sin(beta)+.21*sin(wave+.18)+.12*cos(3*u+v)+noise()*fuzz*.8;
      if(dust&&rand()<.48){r*=rand()*1.32;z+=noise()*.35}
      let theta=u+.66*z*dir+.14*cos(2*beta-3*u);
      let x=r*cos(theta)+.055*sin(3*u+v)+noise()*fuzz*.51;
      let y=r*sin(theta)+.33*z+.065*cos(wave+v)+noise()*fuzz*.69;
      // Long, fine striations retain gaps between folds in the luminous surface.
      if(filament){
        const arm=i%3, k=(i%37)/37, a=u/TAU;
        const bend=(arm*TAU/3+dir*(a*4.64+phase+k*.42)+.10*sin(u*3+phase)+noise()*.027);
        r=.12+.94*a+.053*cos(bend*3+phase)+.128*(k-.5)*sin(u*2.5+arm)+noise()*.035;
        z=.24*sin(u+phase+arm)+.10*cos(2*bend)+.12*(k-.5);
        x=r*cos(bend)+.085*cos(bend*2+arm);y=r*sin(bend)+.25*z;
        theta=bend
      }
      x*=1+z*.12;y*=1+z*.12;
      const brightness=min(1,max(.04,.50+.37*z+.13*sin(u+phase)+noise()*.18));
      const blend=min(1,max(0,.4+.31*sin(theta+.75*dir)+.12*cos(2*v-u+phase)-.32*z+.41*(r-.48)+noise()*.11))*1.999;
      const base=Math.floor(blend), f=blend-base,bright=rand();
      const size=(.60+pow(rand(),3)*1.11+(bright>.99?.86:0))*(1+z*.34);
      let alpha=(dust?.45:filament?.97:.68)*(.55+brightness*.96)*(.57+.68*rand())*(.72+.39*ridge);
      alpha*=.105+.895*min(1,max(0,(1.19-Math.hypot(x,y))/.24));
      if(bright>.975)alpha*=1.65;
      const off=i*9;out[off]=x;out[off+1]=y;out[off+2]=z;out[off+3]=size;
      for(let j=0;j<3;j++)out[off+4+j]=(col[base][j]*(1-f)+col[base+1][j]*f)/255+.12*pow(bright,11);
      out[off+7]=min(.96,alpha);out[off+8]=filament?theta*1.9:u+v*.6;
    }
    return out
  }
  const vertex=`
    attribute vec4 shape;
    attribute vec4 pigment;
    attribute float phase;
    uniform vec2 viewport, center, scale;
    uniform float time,angle,pointSize,opacity;
    varying vec4 colour;
    void main(){
      vec3 p=shape.xyz;
      float drift=sin(time*.39+phase*.37+p.x*2.5);
      float a=angle+.10*sin(time*.245+p.z*2.3)+.049*drift;
      float c=cos(a),s=sin(a);
      p.xy *= 1.+.026*sin(time*.61+p.z*3.);
      p.y+=p.z*.145*cos(time*.33)+.016*drift;
      p.x+=p.z*.11*sin(time*.42);
      vec2 pos=p.xy*scale;
      pos=vec2(c*pos.x-s*pos.y,s*pos.x+c*pos.y)+center;
      gl_Position=vec4(pos/viewport*vec2(2.,-2.)+vec2(-1.,1.),0.,1.);
      gl_PointSize=max(1.,shape.w*pointSize);
      colour=vec4(pigment.rgb,pigment.a*opacity*(.91+.09*sin(phase*17.+time*.9)));
    }`;
  const fragment=`
    precision mediump float;
    varying vec4 colour;
    void main(){
      float d=length(gl_PointCoord-.5)*2.;
      float a=(1.-smoothstep(.02,1.,d))*.78+.22*(1.-smoothstep(.12,.45,d));
      gl_FragColor=vec4(colour.rgb,colour.a*a);
    }`;
  function webgl(canvas){
    const g=canvas.getContext('webgl',{alpha:true,premultipliedAlpha:true,antialias:false,powerPreference:'low-power',depth:false,stencil:false,preserveDrawingBuffer:false});
    if(!g)return null;
    function shader(type,source){
      const s=g.createShader(type);g.shaderSource(s,source);g.compileShader(s);
      if(!g.getShaderParameter(s,g.COMPILE_STATUS))throw Error(g.getShaderInfoLog(s));return s
    }
    const prog=g.createProgram();
    for(const s of [shader(g.VERTEX_SHADER,vertex),shader(g.FRAGMENT_SHADER,fragment)]){g.attachShader(prog,s);g.deleteShader(s)}
    g.linkProgram(prog);if(!g.getProgramParameter(prog,g.LINK_STATUS))throw Error('WebGL link');
    g.useProgram(prog);g.enable(g.BLEND);g.blendFuncSeparate(g.SRC_ALPHA,g.ONE,g.ONE,g.ONE);
    const uni={};for(const k of ['viewport','center','scale','time','angle','pointSize','opacity'])uni[k]=g.getUniformLocation(prog,k);
    const attr=[['shape',4,0],['pigment',4,16],['phase',1,32]].map(([name,n,ofs])=>{
      const a=g.getAttribLocation(prog,name);g.enableVertexAttribArray(a);return [a,n,ofs]
    });
    return {
      upload(buf){const b=g.createBuffer();g.bindBuffer(g.ARRAY_BUFFER,b);g.bufferData(g.ARRAY_BUFFER,buf,g.STATIC_DRAW);return b},
      drop(b){g.deleteBuffer(b)},
      start(w,h){g.viewport(0,0,canvas.width,canvas.height);g.clearColor(0,0,0,0);g.clear(g.COLOR_BUFFER_BIT);g.uniform2f(uni.viewport,w,h)},
      draw(t,mesh,time,dpr,level){
        g.bindBuffer(g.ARRAY_BUFFER,mesh.buffer);
        for(const [a,n,ofs] of attr)g.vertexAttribPointer(a,n,g.FLOAT,false,36,ofs);
        const scale=t.scale||1;
        g.uniform2f(uni.center,t.x,t.y);g.uniform2f(uni.scale,t.rx*scale,t.ry*scale);
        g.uniform1f(uni.angle,t.angle);g.uniform1f(uni.time,time+mesh.seed%23);
        g.uniform1f(uni.pointSize,dpr*min(1.54,max(.98,t.rx/152))*1.24);
        g.uniform1f(uni.opacity,level);g.drawArrays(g.POINTS,0,mesh.count)
      }
    }
  }
  // Same parametric cloud on systems without WebGL. Batch the vertices by
  // colour and depth and do the projection at a lower frame rate.
  function cpu(canvas){
    const c=canvas.getContext('2d');
    return {
      upload(points){
        const buckets=Array.from({length:36},()=>[]);
        for(let i=0;i<points.length;i+=9){
          const light=min(3,Math.floor(points[i+7]*4)),k=light+4*min(8,Math.floor((points[i+4]*.28+points[i+5]*.19+points[i+6]*.51)*9));
          const a=buckets[k];a.push(points[i],points[i+1],points[i+2],points[i+3]);
          if(!a.colour)a.colour='rgba('+[4,5,6].map(j=>Math.round(255*points[i+j])).join(',')+','+(.11+.105*light)+')'
        }
        return buckets
      },
      drop(){},
      start(w,h){const k=canvas.width/w;c.setTransform(k,0,0,k,0,0);c.clearRect(0,0,w,h);c.globalCompositeOperation='lighter'},
      draw(t,mesh,time,dpr,level){
        c.save();c.translate(t.x,t.y);c.rotate(t.angle+.05*sin(time*.25));
        const r=(1+.028*sin(time*.56))*(t.scale||1),tilt=.16*cos(time*.32),pan=.1*sin(time*.37);
        c.globalAlpha=level;
        for(const a of mesh.buffer){
          if(!a.length)continue;c.fillStyle=a.colour;
          for(let i=0;i<a.length;i+=4){
            const s=a[i+3]*.98;c.fillRect(t.rx*(a[i]*r+pan*a[i+2]),t.ry*(r*a[i+1]+a[i+2]*tilt),s,s)
          }
        }
        c.restore()
      }
    }
  }
  function sky(c,scene){
    const {w,h,core,teams,detail}=scene;
    const rand=rng(117);
    c.clearRect(0,0,w,h);
    c.save();c.globalCompositeOperation='lighter';
    // Stars and a minute coordinate reticle make empty portions readable
    // without a visible rectangular grid.
    const ambient=scene.ambient;
    if(ambient)c.globalAlpha=.48;
    for(let i=0,n=Math.round(w*h/(ambient?1350:640));i<n;i++){
      const x=rand()*w,y=rand()*h,r=rand(),v=.4+r**5*1.3;
      c.fillStyle='rgba(168,193,239,'+(.11+rand()*.52)+')';c.fillRect(x,y,v,v);
      if(r>.988){flare(c,x,y,6,'#a8c5fc',.26);c.fillStyle='#e7efffa1';c.fillRect(x-2,y+.6,5,.45);c.fillRect(x+.3,y-2,.45,5)}
    }
    const m=min(w,h);
    c.translate(core.x,core.y);
    const rr=detail?max(52,m*.25):max(65,m*.245);
    for(let i=0;i<(ambient?0:4);i++){
      const r=rr*(.85+.51*i);
      c.setLineDash(i===1?[2,6]:[]);
      ring(c,0,0,r,'rgba(166,198,243,'+(i===2?.105:.064)+')',.8);
      if(!detail&&i===2){
        c.setLineDash([]);
        for(let j=0;j<144;j++){
          const a=j*TAU/144;
          const d=(j%12===0)?8:3;
          c.beginPath();c.moveTo(cos(a)*r,sin(a)*r);c.lineTo(cos(a)*(r+d),sin(a)*(r+d));
          c.strokeStyle=j%12===0?'#b8d8ff39':'#b8d8ff1b';c.stroke()
        }
      }
    }
    c.setLineDash([]);
    if(!detail&&!ambient){
      for(const [skew,size,depth] of [[-.31,.53,.234],[.21,.60,.295],[-.49,.78,.438]]){
        c.save();c.rotate(skew);
        const x=w*size,y=h*depth;
        c.beginPath();c.ellipse(0,0,x,y,0,0,TAU);
        const line=c.createLinearGradient(-x,0,x,0);
        line.addColorStop(0,'#98bdff09');line.addColorStop(.38,'#accaf12b');line.addColorStop(.57,'#b1ccff1c');line.addColorStop(1,'#a5c1fa0c');
        c.lineWidth=.85;c.strokeStyle=line;c.stroke();
        for(let j=0;j<7;j++){
          const a=rand()*TAU;c.beginPath();c.arc(cos(a)*x,sin(a)*y,j%3===0?1.8:1.15,0,TAU);c.fillStyle='#c9dfff66';c.fill()
        }
        c.restore()
      }
    }
    c.restore();
    c.save();c.globalCompositeOperation='lighter';
    for(const a of teams){
      c.save();c.translate(a.motion?.x0??a.x,a.motion?.y0??a.y);c.rotate(a.angle);c.scale(1,a.ry/a.rx);
      flare(c,-a.rx*.09,a.rx*.12,a.rx*1.56,a.pal[1],.114*a.alpha);
      flare(c,.04*a.rx,-.24*a.rx,a.rx*1.05,a.pal[2],.074*a.alpha);
      c.restore();
    }
    c.restore()
  }

  // Keep the star field cached. Member lights and flight endpoints share
  // the foreground canvas so moving stars leave no ghosts on the backdrop.
  function memberLights(c,teams,ambient){
    c.save();c.globalCompositeOperation='lighter';
    for(const a of teams){
      const size=ambient?min(1.6,max(1,a.ry/270)):1;
      for(const b of a.members){
        // Individual light fields overlap naturally as their sources approach.
        const energy=b.light/(4+b.light);
        flare(c,b.x,b.y,(32+14*energy)*size,a.pal[0],(.24+.18*energy)*a.alpha);
        flare(c,b.x,b.y,14*size,a.pal[1],(.46+.13*energy)*a.alpha);
        if(ambient){
          c.beginPath();c.arc(b.x,b.y,((b.lead?2.3:1.85)+.52*energy)*size,0,TAU);
          c.fillStyle='#e8faff';c.fill();
        }
      }
    }
    c.restore()
  }

  // Build the accretion disc once at high resolution. The far side bends up
  // around the shadow, while the nearer, inclined sheet crosses in front.
  let horizon;
  function blackHole(){
    const disk=document.createElement('canvas'),scale=80;
    disk.width=8*scale;disk.height=5*scale;
    const ctx=disk.getContext('2d'),pixels=ctx.createImageData(disk.width,disk.height);
    const noise=rng(904),exp=Math.exp;
    const glow=(d,width)=>exp(-abs(d)/width);
    for(let j=0;j<disk.height;j++)for(let i=0;i<disk.width;i++){
      const x=(i+.5)/scale-4,y=(j+.5)/scale-2.5;
      const distance=Math.hypot(x,y),angle=Math.atan2(y,x);
      const shadow=min(1,max(0,(.99-distance)*90));
      const fade=min(1,max(0,4-abs(x)),max(0,2.5-abs(y)));
      const lens=Math.hypot(x,y*(y<0?.85:.96));
      const warp=lens-1.12;
      const grain=.8+.4*noise();
      const bands=.68+.16*sin(warp*123+angle*3)+.09*sin(warp*244-angle*4)+.07*sin(warp*56);
      const side=1-.36*cos(angle);
      const arch=side*(y<0?1:.48)*bands*grain*
        (1.42*glow(warp,.084)+.62*glow(warp,.27)+1.65*glow(warp+.047,.022));
      const rim=glow(distance-.991,.015)*2.25+glow(distance-1,.059)*.62;
      const near=.13+.38/(1+x*x*.76);
      const v=(y-near)/(.97+abs(x)*.27);
      const filaments=.72+.17*sin(132*v+cos(2*x))+.10*sin(263*v-x*3)+.13*sin(60*v+x);
      const taper=exp(-pow(abs(x)/2.28,3.45))*(1-.20*x);
      const flow=taper*(.72+.4*min(1,abs(x)))*grain*
        (filaments*(1.5*glow(v,.070)+.44*glow(v,.18))+2.6*glow(v+.036,.018));
      const luminosity=fade*((1-shadow)*(arch+rim)+flow);
      const heat=min(1,luminosity*.75);
      const strength=1-exp(-luminosity*1.65);
      const a=shadow+(1-shadow)*strength, k=(j*disk.width+i)*4;
      if(a>0){
        const light=strength/a;
        pixels.data[k]=255*light;
        pixels.data[k+1]=(143+112*heat)*light;
        pixels.data[k+2]=(79+165*heat)*light;
        pixels.data[k+3]=255*a
      }
    }
    ctx.putImageData(pixels,0,0);return disk
  }
  function drawCore(c,point,time,energy){
    const {x,y,r}=point,unit=r*.94;
    horizon??=blackHole();
    c.save();c.translate(x,y);c.rotate(-.19);
    c.globalCompositeOperation='lighter';
    flare(c,0,0,r*3.85,'#637cff',.24);
    flare(c,-r*.55,0,r*2.65,'#ff9e58',.19+energy*.12);
    c.globalCompositeOperation='source-over';
    c.drawImage(horizon,-4*unit,-2.5*unit,8*unit,5*unit);
    // Differential motion makes the inner filaments orbit more quickly.
    c.globalCompositeOperation='lighter';
    for(let i=0;i<42;i++){
      const u=i/42,orbital=1.1+1.88*u,theta=i*2.397+time*1.5/pow(orbital,1.5);
      const start=theta%TAU;
      const xx=cos(start)*orbital;
      const yy=sin(start)*(.17+.135*u)+.26/(1+xx*xx);
      if(start>Math.PI&&abs(xx)<1.08)continue;
      c.beginPath();
      for(let k=0;k<=13;k++){
        const a=start+.018*k,dx=cos(a)*orbital;
        const dy=.13+.38/(1+dx*dx*.76)+sin(a)*(.045+.19*u)-.065;
        if(dy<0&&abs(dx)<1)break;
        c.lineTo(dx*unit,dy*unit)
      }
      c.strokeStyle=rgba('#ffebbe',(.12+.18*energy)*(1-u));c.lineWidth=.7;c.stroke();
      if(abs(xx)>1.19&&abs(yy)<.28)flare(c,xx*unit,yy*unit,unit*.17,'#ffc374',.16)
    }
    for(let i=0;i<3;i++){
      const a=i*TAU/3+time*.64;
      c.beginPath();c.arc(0,0,unit*(.993+i*.014),a,a+.8);
      c.strokeStyle=rgba('#fff4d9',.39+energy*.35);c.lineWidth=.86;c.stroke()
    }
    if(energy>0)ring(c,0,0,unit,rgba('#ffddb3',energy),1.6);
    c.restore()
  }

  function flight(c,a,b,color,f,taper,still,replay){
    const dx=b.x-a.x,dy=b.y-a.y,len=Math.hypot(dx,dy)||1;
    const lift=min(138,max(35,len*.31))*taper;
    const mid={x:(a.x+b.x)/2-dy/len*lift,y:(a.y+b.y)/2+dx/len*lift};
    function pos(t){const u=1-t;return {x:u*u*a.x+2*u*t*mid.x+t*t*b.x,y:u*u*a.y+2*u*t*mid.y+t*t*b.y}}
    const t=min(1,f/.77),v=.5-.5*cos(t*Math.PI),p=pos(v);
    c.save();c.globalCompositeOperation='lighter';
    c.globalAlpha=min(1,(1-f)*3.7);
    c.beginPath();c.moveTo(a.x,a.y);c.quadraticCurveTo(mid.x,mid.y,b.x,b.y);
    if(replay)c.setLineDash([5,5]);
    c.strokeStyle=rgba(color,still?.9:.62);c.lineWidth=still?2.2:1.2;c.stroke();c.setLineDash([]);
    if(!still){
      for(let i=21;i>0;i--){
        const p0=pos(max(0,v-i*.018)),p1=pos(max(0,v-(i-1)*.018)),alpha=1-(i-1)/21;
        c.beginPath();c.moveTo(p0.x,p0.y);c.lineTo(p1.x,p1.y);
        c.lineWidth=alpha*9;c.strokeStyle=rgba(color,alpha*.14);c.stroke();
        c.lineWidth=alpha*2.9;c.strokeStyle=rgba(color,alpha*.98);c.stroke()
      }
      flare(c,p.x,p.y,39,color,.86);flare(c,p.x,p.y,15,color,.95);
      c.beginPath();c.arc(p.x,p.y,4.05,0,TAU);c.fillStyle='white';c.fill();
      if(t<.4)ring(c,a.x,a.y,4+t*56,rgba(color,.8-1.8*t),1);
      if(f>.70){ring(c,b.x,b.y,4+(f-.70)*113,rgba(color,.97-(f-.70)*3),1.55);flare(c,b.x,b.y,52,color,.77)}
    }else{
      ring(c,a.x,a.y,12,color,1.4);ring(c,b.x,b.y,20,color,1.4)
    }
    c.restore()
  }
  class Field{
    constructor(canvas){
      this.canvas=canvas;this.ctx=canvas.getContext('2d');this.meshes=new Map();this.pulses=[];
      this.stars=document.createElement('canvas');this.stars.className='backdrop';
      this.particles=document.createElement('canvas');this.particles.className='grains';
      canvas.before(this.stars,this.particles);
      for(const layer of [this.stars,this.particles])layer.setAttribute('aria-hidden','true');
      this.time=0;this.frame=0;this.timer=0;this.last=0;this.lastDust=0;this.enabled=false;this.dirty=true;
      this.frameMs=0;this.nextAt=null;
      this.tick=this.tick.bind(this);this.initGraphics();
      this.particles.addEventListener('webglcontextlost',e=>{e.preventDefault();this.lost=true});
      this.particles.addEventListener('webglcontextrestored',()=>{this.lost=false;this.meshes.clear();this.initGraphics();if(this.scene)this.layout(this.scene)})
    }
    initGraphics(){
      try{this.graphics=webgl(this.particles)}
      catch{
        const other=this.particles.cloneNode();this.particles.replaceWith(other);this.particles=other
      }
      this.gpu=!!this.graphics;
      if(!this.graphics)this.graphics=cpu(this.particles);
      this.canvas.dataset.renderer=this.gpu?'webgl':'canvas2d';this.canvas.dataset.activePulses='0'
    }
    layout(scene){
      const {w,h,teams}=this.scene=scene;if(!w||!h)return;
      const dpr=this.dpr=min(scene.ambient?1.5:2,window.devicePixelRatio||1,Math.sqrt((scene.ambient?3200000:4600000)/(w*h)));
      for(const node of [this.stars,this.particles,this.canvas]){
        if(node.width!==Math.round(w*dpr)||node.height!==Math.round(h*dpr)){
          node.width=Math.round(w*dpr);node.height=Math.round(h*dpr)
        }
      }
      // Incoming edges change the moving lights, never the distant stars.
      const backdrop=JSON.stringify([w,h,dpr,scene.ambient,scene.detail,scene.core,
        teams.map(t=>[t.motion?.x0??t.x,t.motion?.y0??t.y,t.rx,t.ry,t.angle,t.alpha,t.index])]);
      if(this.backdrop!==backdrop){
        this.backdrop=backdrop;
        const c=this.stars.getContext('2d');c.setTransform(dpr,0,0,dpr,0,0);sky(c,scene)
      }
      const live=new Set(teams.map(x=>x.id));
      for(const [id,mesh] of this.meshes)if(!live.has(id)){this.graphics.drop(mesh.buffer);this.meshes.delete(id)}
      for(const team of teams){
        const budget=scene.ambient?(this.gpu?128000:30000):(this.gpu?168000:46800);
        const count=Math.round(min(this.gpu?105000:36500,max(5200,team.rx*team.ry*1.06),budget/teams.length));
        const key=team.pal[0]+':'+Math.ceil(count/1000);
        const prev=this.meshes.get(team.id);if(prev?.key===key)continue;
        if(prev)this.graphics.drop(prev.buffer);
        const seed=team.seed??hash(team.id),vertices=cloud(seed,count,team.pal,team.index);
        this.meshes.set(team.id,{key,seed,count,buffer:this.graphics.upload(vertices)})
      }
      this.dirty=true;this.schedule()
    }
    setFps(fps){
      if(!Number.isInteger(fps)||fps<1||fps>120)throw new RangeError('Invalid board frame rate');
      if(this.frameMs===1000/fps)return;
      this.frameMs=1000/fps;this.nextAt=null;
      this.canvas.dataset.targetFps=String(fps);
      clearTimeout(this.timer);this.timer=0;
      this.dirty=true;this.schedule()
    }
    visible(on){
      if(on===this.enabled)return;
      this.nextAt=null;
      this.enabled=on;
      if(!on){cancelAnimationFrame(this.frame);clearTimeout(this.timer);this.frame=this.timer=0;this.pulses.length=0;this.canvas.dataset.activePulses='0'}
      else {this.last=0;this.dirty=true;this.schedule()}
    }
    motion(stop){
      if(this.still!==stop){this.nextAt=null;this.last=0}
      if(stop&&!this.still){this.pulses=[];this.canvas.dataset.activePulses='0'}
      this.still=stop;this.dirty=true;this.schedule()
    }
    focus(id){if(this.focusId!==id){this.focusId=id;this.dirty=true;this.schedule()}}
    cancelReplay(){this.pulses=this.pulses.filter(m=>!m.replay);this.dirty=true;this.schedule()}
    signal(message){
      if(!this.enabled||!this.scene)return;
      const now=performance.now();
      // Concurrent messages on one path need separation. Use bounded lanes so
      // a burst cannot keep the display busy long after the final delivery.
      const last=this.pulses.findLast(m=>m.projectId===message.projectId&&m.from===message.from&&m.to===message.to);
      const delta=last?max(0,last.start+170-now):0;
      const lane=delta>1800?((last.lane+1)%5):(last?.lane||0);
      if(this.pulses.length>=512)this.pulses.shift();
      this.pulses.push({...message,start:now+(delta>1800?0:delta),lane,duration:1350+min(350,this.scene.w*.17)});
      this.canvas.dataset.activePulses=this.pulses.length;
      this.schedule()
    }
    schedule(){
      if(this.frame||!this.enabled||!this.scene||document.hidden)return;
      if(this.timer){
        if(!this.pulses.length&&!this.dirty)return;
        clearTimeout(this.timer);this.timer=0
      }
      // A passive wallpaper does not need a permanent display-rate frame loop.
      // The first real message interrupts the idle timeout immediately.
      if(!this.frameMs&&this.scene.ambient&&!this.dirty){
        const interval=this.pulses.length?1000/30:(this.gpu?160:230);
        const wait=interval-(performance.now()-this.last)-8;
        if(wait>9){
          this.timer=setTimeout(()=>{
            this.timer=0;
            if(!this.frame&&this.enabled&&!document.hidden)this.frame=requestAnimationFrame(this.tick)
          },wait);
          return
        }
      }
      this.frame=requestAnimationFrame(this.tick)
    }
    tick(now){
      this.frame=0;if(!this.enabled||document.hidden||!this.scene)return;
      const ms=this.still?0:this.frameMs;
      const step=this.last===0||(ms&&this.nextAt===null)?0:now-this.last;
      if(ms){
        // Keep the cadence across non-divisible refresh rates. Skip missed
        // deadlines after a stall instead of drawing a burst of catch-up frames.
        const due=this.nextAt??now, tolerance=min(1.5,ms*.15);
        if(now+tolerance<due){this.schedule();return}
        this.nextAt=(now+tolerance>=due+ms?now:due)+ms
      }else if(!this.dirty&&step<(this.pulses.length?14:30)){this.schedule();return}
      const {ctx:c,scene,dpr,graphics:g}=this;
      if(!this.still)this.time+=this.scene.ambient?min(max(240,ms+17),step)*.00052:min(70,step)*.001;
      this.last=now;
      const {w,h,teams,core}=scene;
      if(!this.still&&step>0&&teams.length){
        const at=Date.now();
        for(const team of teams){
          team.motion?.advance(step/1000,at);
          team.sync?.(now)
        }
      }
      if(!this.lost&&(this.dirty||(!this.still&&(ms>0||now-this.lastDust>(this.gpu?29:72))))){
        g.start(w,h);this.lastDust=now;
        for(const t of teams){
          g.draw(t,this.meshes.get(t.id),this.time,dpr,t.alpha*(this.focusId&&t.id!==this.focusId?.52:1))
        }
      }
      this.dirty=false;c.setTransform(dpr,0,0,dpr,0,0);c.clearRect(0,0,w,h);
      if(teams.length)memberLights(c,teams,scene.ambient);
      let energy=0;
      this.pulses=this.pulses.filter(m=>{
        const f=(now-m.start)/m.duration;if(f>=1)return false;
        if(f<0)return true;
        const t=teams.find(z=>z.id===m.projectId);
        if(!t)return false;
        const endpoint=role=>role==='operator'?core:t.members.find(x=>x.role===role);
        const a=endpoint(m.from),b=endpoint(m.to);
        if(!a||!b)return false;
        if(a===core||b===core)energy=max(energy,a===core?max(0,1-3*f):max(0,1-abs(f-.8)*4));
        flight(c,a,b,m.fail?'#ff756f':t.pal[3],f,1+m.lane*.27,this.still,m.replay);return true
      });
      drawCore(c,core,this.time,energy);
      if(Number(this.canvas.dataset.activePulses)!==this.pulses.length)this.canvas.dataset.activePulses=this.pulses.length;
      if(!this.still||this.pulses.length)this.schedule()
    }
  }
  return {Field,palettes,hash}
})();
