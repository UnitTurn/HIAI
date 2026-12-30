'use strict';
const assert=require('node:assert/strict');
const {randomUUID}=require('node:crypto');
module.exports=function coordFixture(project,desk){
  const blank=!desk.tasks.length;
  const items=[],events=[],reports=[],history=new Map(),operations=new Map(),reads=[];
  let seq=0;
  const time=Date.UTC(2030,2,8,8);
  const task=desk.tasks.find(t=>t.title==='移动端协作流程');
  function log(kind,item,actor='operator',action=false){
    events.push({seq:++seq,at_ms:time,kind,actor,id:item.id,task_id:item.task_id||null,action});
    return seq
  }
  function save(p){
    const old=items.find(m=>m.id===p.id),id=old?.id||randomUUID();
    const row={...old,id,author:old?.author||p.author||'operator',version:(old?.version||0)+1,state:'active',
      created_ms:time,updated_ms:time,scope:p.scope||old?.scope,role:p.role?.replace(/^@/,'')||old?.role,task_id:p.task_id||old?.task_id,
      title:p.title,text:p.text,source:p.source,allowed:['history','revise','revoke']};
    row.seq=log(p.op||'remember',row,row.author);
    if(old){
      assert.equal(old.version,p.version);
      items.splice(items.indexOf(old),1);
      old.state='superseded';old.allowed=[]
    }
    if(p.op==='revoke'){
      row.state='revoked';row.allowed=['history'];
      for(const prior of [...history.get(id),row])Object.assign(prior,{title:null,text:null,source:null,state:'revoked'})
    }
    if(row.author!=='operator')row.allowed=row.allowed.filter(s=>s!=='revise');
    items.push(row);
    if(!history.has(id))history.set(id,[]);
    history.get(id).push(row);
    return row
  }
  if(!blank){
    save({scope:'project',title:'导出文件采用统一的列顺序',text:'所有导出使用用户保存的列顺序。隐藏列不参与导出，空值保留为空单元格。\n\n交付前请核对预览与最终文件的首行。',source:'产品评审 · 导出与预览规范'});
    save({scope:'role',role:'@dev',title:'兼容历史表头',text:'导入时保留旧版别名映射。',source:'兼容性检查表'});
    save({scope:'task',task_id:task.id,title:'移动端验收范围',text:'覆盖窄屏、横屏和键盘导航。',source:'首轮验证记录'});
    save({scope:'project',title:'默认展示本机时间',author:'lead',text:'展示时间随本机设置变化。',source:'交互规范'});
    const record={id:randomUUID(),task_id:task.id,task_title:task.title,author:task.owner,to:'operator',version:1,
      kind:'decision',summary:'窄屏下是否优先保留当前筛选条件？',evidence:'两组样本显示切换详情后筛选条件会丢失。',state:'open',
      allowed:['answer'],created_ms:time,updated_ms:time};
    record.seq=log('decision',record,record.author,true);
    reports.push(record);
    const progress={...record,id:randomUUID(),kind:'progress',summary:'布局验证已完成，等待交互复核。',evidence:null,state:'posted',allowed:[]};
    progress.seq=log('progress',progress,progress.author);reports.push(progress)
  }
  const base=()=>({actor:'operator',project_id:project,next_after:0,has_more:false,duplicate:false});
  function handle(method,url,p){
    if(method==='POST'){
      assert.ok(['remember','revise','revoke','answer'].includes(p.op));
      assert.ok(p.key);assert.ok(!('actor'in p));
      if(operations.has(p.key)){const prior=operations.get(p.key);assert.deepEqual(prior.body,p);return {...prior.out,duplicate:true}}
      const out=base();
      if(p.op==='answer'){
        const r=reports.find(v=>v.id===p.id);
        assert.ok(r.allowed.includes('answer'));assert.equal(r.version,p.version);
        Object.assign(r,{answer:p.answer,state:'answered',version:r.version+1,allowed:[]});
        r.seq=log('answer',r);out.report=r;out.notifications=[{role:'lead',status:'delivery_unknown'}]
      }else out.memory=save(p);
      operations.set(p.key,{body:p,out});return out
    }
    assert.equal(method,'GET');
    const query=Object.fromEntries(url.searchParams);
    reads.push(query);assert.ok(!query.wait&&!query.actor);
    const after=Number(query.after||0),limit=Math.min(15,Number(query.limit||50));
    const page=(name,all)=>{
      const data=all.filter(m=>m.seq>after).sort((a,b)=>a.seq-b.seq),chunk=data.slice(0,limit);
      return {...base(),[name]:chunk,has_more:data.length>limit,next_after:chunk.at(-1)?.seq||after}
    };
    const selected=desk.tasks.find(t=>t.id===query.task_id);
    if(query.op==='memories')return page('memories',items.filter(m=>(!query.scope||m.scope===query.scope)&&
      (!query.query||[m.title,m.text,m.source].some(s=>s?.includes(query.query)))));
    if(query.op==='history')return page('memories',history.get(query.id)||[]);
    if(query.op==='events')return page('events',events);
    if(query.op==='reports'){
      const pending=query.pending==='true';
      assert.ok(pending||selected);
      const matching=reports.filter(r=>pending?r.state==='open':r.task_id===selected.id);
      return {...page('reports',matching),task:pending?null:selected,children:[]}
    }
    assert.equal(query.op,'context');assert.ok(selected);
    const cap=Number(query.budget),sections=[];
    let left=cap;
    const all=[{seq:0,layer:'task',kind:'requirements',title:selected.title,source:selected.creator,text:'🧭 '+selected.criteria},
      ...reports.filter(r=>r.task_id===selected.id&&r.seq>after).map(r=>({seq:r.seq,layer:'report',kind:r.kind,text:r.summary,title:r.task_title,source:r.author})),
      ...items.filter(m=>m.state==='active'&&m.seq>after&&(m.scope==='project'||m.task_id===selected.id)).map(m=>({...m,layer:m.scope,kind:'memory'}))];
    for(const s of all){
      if(!left)break;
      for(const key of ['text','title','source']){
        const chars=Array.from(s[key]||'');
        s.truncated=!!s.truncated||chars.length>left;
        s[key]=chars.slice(0,left).join('');left-=Array.from(s[key]).length
      }
      sections.push(s)
    }
    return {...base(),task:selected,sections,budget:cap,used:cap-left,omitted:all.length-sections.length,
      next_after:seq,partial:sections.length<all.length||sections.some(s=>s.truncated)}
  }
  return {handle,items,history,save,events,reports,reads,task,log}
};
