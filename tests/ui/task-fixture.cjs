'use strict';
const assert=require('node:assert/strict');
const {randomUUID}=require('node:crypto');

// The browser has no member-identity API. Changes performed by a member
// in these scenarios are fixture events, never workbench POSTs.
module.exports=function taskFixture(project,empty=false){
  const members=[
    ['lead','项目负责人','native'],['dev','开发工程师','native'],['review','独立审查员','native'],
    ['writer','文档编辑','managed'],['offline','暂不可用','native']
  ].map(([role,title,mode])=>({role,title,mode,host:'codex',eligible:role!=='offline'}));
  const tasks=[],events=[],seen=new Map();
  const now=Date.now();
  const build=(title,owner,state='working',extra={})=>{
    const t={id:randomUUID(),title,owner,state,creator:'operator',reviewer:'operator',version:2,
      created_ms:now-7200000,updated_ms:now-300000,parent_id:null,depends_on:[],result:null,evidence:null,
      criteria:'检查桌面与手机端的展示，记录验证结果。',context:'仅在合成样本中验证。',handoff:null,stale:false,
      allowed:['takeover','cancel'],...extra};
    tasks.push(t);return t
  };
  const event=(t,kind,detail,actor='operator')=>events.push({id:randomUUID(),task_id:t.id,at_ms:t.updated_ms,actor,kind,detail});
  if(!empty){
    const review=build('导出预览与验收清单','dev','review',{
      version:4,criteria:'筛选后的列与导出预览一致，空值和中文列名需保留。',context:'请核对本轮导出结果和验收记录。',
      result:'已完成三组样本的逐列比对，中文列名与空值均正确保留。',evidence:'常规导出、部分列隐藏、空表三组验证通过。',
      allowed:['approve','rework','takeover','cancel']
    });
    event(review,'submit','已提交验证结果。','dev');
    const parent=build('移动端协作流程','lead');
    const first=build('整理交互说明','writer','done',{creator:'lead',reviewer:'lead',parent_id:parent.id,
      allowed:[],managed:{role:'writer',version:2,status:'applied',detail:'托管步骤已完成。'}});
    const second=build('校对窄屏信息层级','dev','working',{creator:'lead',reviewer:'lead',parent_id:parent.id,depends_on:[first.id],
      handoff:{to:'review',reason:'交互稿已就绪，需要独立复核。',context:'关注筛选条与卡片层级。',expires_ms:now+3600000}});
    event(second,'handoff','请独立复核窄屏交互。','dev');
    build('完成窄屏回归','writer','blocked',{parent_id:parent.id,creator:'lead',reviewer:'lead',depends_on:[second.id]});
    build('重新核对发布说明','dev','ready',{stale:true});
    build('补齐验收依据','review','working',{feedback_kind:'rework',feedback:'请补交复测记录。',evidence:'首轮记录'});
    build('归档上轮样本','lead','cancelled',{allowed:[]})
  }
  function output(selected,extra={}){
    return {version:1,project_id:project,actor:'operator',members,tasks,task:selected||null,events:selected?events:[],duplicate:false,...extra}
  }
  function handle(method,url,body,collab){
    assert.equal(url.searchParams.size<=1,true);
    if(method==='GET'){
      const id=url.searchParams.get('id'),task=tasks.find(t=>t.id===id);
      if(id)assert.ok(task);
      return output(task)
    }
    assert.equal(method,'POST');assert.ok(body.key);
    assert.ok(!['actor','as','address','owner','project_id','role'].some(k=>Object.hasOwn(body,k)));
    if(seen.has(body.key)){
      const prior=seen.get(body.key);assert.deepEqual(prior.body,body);
      return output(prior.task,{duplicate:true})
    }
    const op=body.op;
    let task;
    if(op==='create'){
      const match=body.to==='auto'?collab.capabilities({op:'pick',skills:body.skills}):null;
      const owner=match?match.selected[0]:body.to.slice(1);
      assert.ok(members.some(m=>m.eligible&&m.role===owner));
      task=build(body.title,owner,'ready',{criteria:body.criteria,context:body.context||'',version:1,
        selection:match?{skills:body.skills,reason:match.reason}:null})
    }else{
      task=tasks.find(t=>t.id===body.id);assert.ok(task);
      assert.equal(task.version,body.version);assert.ok(task.allowed.includes(op));
      if(op!=='approve')assert.ok(body.reason);
      if(op==='rework')Object.assign(task,{state:'working',feedback:body.reason,feedback_kind:op,allowed:['takeover','cancel']});
      else if(op==='takeover')Object.assign(task,{owner:body.to.slice(1),stale:false,handoff:null,allowed:['takeover','cancel']});
      else Object.assign(task,{state:op==='approve'?'done':'cancelled',allowed:[]});
      task.version++
    }
    task.updated_ms=Date.now();
    if(task.owner==='writer')task.managed={role:'writer',version:task.version,status:'pending',detail:'等待独立后台执行。'};
    event(task,op,body.reason||'已更新任务。');seen.set(body.key,{task,body});
    return output(task,{notifications:[{task_id:task.id,role:task.owner,version:task.version,status:'retry_pending'}]})
  }
  return {members,tasks,events,handle}
};
