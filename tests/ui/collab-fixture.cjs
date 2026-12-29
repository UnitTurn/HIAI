'use strict';
const assert=require('node:assert/strict');
const {randomUUID}=require('node:crypto');
module.exports=function collabFixture(project,empty=false){
  const rows=[
    ['lead','项目负责人',['规划','评审'],2,1,5],
    ['dev','开发工程师',['Rust','SQLite','评审'],1,0,3],
    ['review','质量工程师',['评审','回归'],0,0,3],
    ['design','交互设计师',['交互','视觉'],1,0,1],
    ['research','用户研究员',['交互'],0,0,2],
    ['writer','文档编辑',[],1,0,null]
  ];
  const cards=rows.map(([role,title,skills,load,reserved,capacity],i)=>({
    role,title,skills,load,reserved,capacity,host:i===2?'agy':'codex',mode:i===5?'managed':'native',
    summary:['整理交付范围与验收节点','数据存储与桌面工具开发','回归测试与变更核对','交互原型与视觉验收','可用性研究',''][i],
    available:i!==4,eligible:i!==5,editable:i!==5,version:i+2
  }));
  const rooms=[],posts=new Map(),seen=new Map(),now=Date.now();
  function group(title,members,state='open'){
    const g={id:randomUUID(),title,state,creator:'operator',version:1,created_ms:now,updated_ms:now,
      expires_ms:now+3600000,task_id:null,members:['operator',...members],asked:[],last_seq:0,read_through:0,
      unread:0,conclusion:null,disagreements:null,next_steps:null};
    posts.set(g.id,[]);rooms.unshift(g);return g
  }
  function add(g,author,text,targets=[]){
    g.last_seq++;g.version++;
    g.asked.push(...targets);
    posts.get(g.id).push({seq:g.last_seq,author,text,targets,created_ms:now,kind:targets.length?'request':'post'})
  }
  if(!empty){
    group('交付范围确认',['lead'],'closed');
    const many=group('长记录与分页',['lead']);
    for(let i=1;i<=55;i++)add(many,'lead','意见 '+i);
    const first=group('离线导出方案评审',['lead','dev','review']);
    add(first,'operator','这轮只讨论离线导出。哪些场景需要特别验证？',['dev']);
    add(first,'dev','建议先跑空表、中文列名和大文件，再核对列顺序。');
    add(first,'review','还要覆盖导出取消和路径不可用两种情况。验收记录应保留失败原因。')
  }
  function result(g,p={},duplicate=false){
    const view=r=>{
      const allowed=['ack','read'];
      if(r.state==='open'){
        allowed.push('archive','close','post','invite');
        if(r.members.some(m=>m!=='operator'&&!r.asked.includes(m)))allowed.push('request')
      }
      return {...r,allowed,unread:posts.get(r.id).filter(m=>m.seq>r.read_through&&m.author!=='operator').length}
    };
    const after=p.after??Math.max(0,(g?.last_seq||0)-50);
    const messages=g?posts.get(g.id).filter(m=>m.seq>after).slice(0,p.limit||50):[];
    const cursor=messages.at(-1)?.seq||after;
    return {actor:'operator',project_id:project,group:g?view(g):null,groups:g?[view(g)]:rooms.map(view),
      messages,next_after:cursor,has_more:cursor<g?.last_seq,duplicate,notifications:p.targets?.map(role=>({role:role.slice(1),status:'delivery_unknown'}))||[]}
  }
  function capabilities(p){
    const members=cards.map(c=>{
      const status=!c.eligible?'unsupported':!c.available?'paused':c.load+c.reserved>=c.capacity?'full':'available';
      const missing=(p.skills||[]).filter(s=>!c.skills.includes(s));
      const excluded=p.exclude?.includes('@'+c.role);
      const reason=excluded?'已选或已参与':status!=='available'?({paused:'暂停新分配',unsupported:'不参与自动选人',full:'已达容量'})[status]:
        missing.length?'缺少技能 '+missing.join('、'):p.skills?'符合全部技能':'可以接收新工作';
      return {...c,status,reason,selectable:!excluded&&!missing.length&&status==='available'}
    });
    const count=p.count||1;
    let selected=p.op==='pick'?members.filter(m=>m.selectable).sort((a,b)=>a.load+a.reserved-b.load-b.reserved).slice(0,count).map(m=>m.role):[];
    if(selected.length!==count)selected=[];
    return {actor:'operator',project_id:project,members,selected,reason:selected.length?'优先选择当前占用较少的成员':'没有足够的符合条件的成员'}
  }
  function handle(method,url,p){
    assert.ok(!['actor','as','address','project_id','permission'].some(key=>Object.hasOwn(p,key)));
    if(method==='POST'&&!['read','pick'].includes(p.op))assert.ok(p.key);
    if(url.pathname==='/api/capabilities'){
      if(p.op==='set'){
        const c=cards.find(m=>'@'+m.role===p.to);assert.equal(c.version,p.version);
        Object.assign(c,{skills:p.skills,version:c.version+1,summary:p.summary,available:p.available,capacity:p.capacity})
      }
      return capabilities(p)
    }
    let g=rooms.find(r=>r.id===(p.id||url.searchParams.get('id')));
    if(method==='GET'||p.op==='read')return result(g,p);
    if(seen.has(p.key)){
      const prior=seen.get(p.key);assert.deepEqual(p,prior.p);return result(prior.g,p,true)
    }
    if(p.op==='create'){
      g=group(p.title,[]);g.task_id=p.task_id||null
    }else{
      assert.equal(p.version,g.version);
      assert.ok(result(g).group.allowed.includes(p.op))
    }
    if(['create','invite'].includes(p.op)){
      const picked=p.skills?capabilities({...p,op:'pick',exclude:[...(p.members||[]),...g.members.map(r=>'@'+r)]}).selected:[];
      g.members.push(...(p.members||[]).map(r=>r.slice(1)),...picked);
      if(p.op==='invite')g.version++
    }else if(p.op==='ack')g.read_through=p.through;
    else if(p.op==='post'||p.op==='request'){
      assert.equal(!!p.targets,p.op==='request');
      add(g,'operator',p.text,p.targets?.map(r=>r.slice(1)))
    }else if(p.op==='archive')Object.assign(g,{state:'archived',version:g.version+1,conclusion:p.conclusion,disagreements:p.disagreements,next_steps:p.next_steps});
    else if(p.op==='close')Object.assign(g,{state:'closed',version:g.version+1});
    else throw Error('unexpected op');
    seen.set(p.key,{g,p});return result(g,p)
  }
  return {handle,add,rooms,cards,capabilities}
};
