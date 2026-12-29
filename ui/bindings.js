"use strict";

const nativeHost=host=>({codex:'Codex',agy:'AGY 桌面版','agy-cli':'AGY CLI'})[host]||host;
function routeText(route){
  return ({
    silent:'已静默存入收件箱',
    hook_signal:'已通知原会话，等待回复',peer_signal:'已通知原会话，等待回复',
    hook_notice:'已通知原会话，等待回复',codex_queued:'已进入 Codex 队列，等待接收',
    waking:'正在唤醒原会话',wake_pending:'等待唤醒确认',wake_queued:'已进入原生队列，等待唤醒',
    wake_deferred:'已保存，等待原会话接收',codex_resumed:'原会话已恢复，等待签收',
    wake_attention:'已唤醒，需在原会话确认',
    steering:'正在通知当前轮次',codex_steered:'已提交至当前轮次，等待签收',
    agentapi_accepted:'AGY 已接收通知，等待回复',hook_pending:'已保存，等待原会话在安全点接收',
    stored_offline:'会话离线，已保存消息',push_failed:'已保存消息，原会话通知失败',
    retry_pending:'已保存消息，通知自动恢复中，请勿重复发送',
    delivery_unknown:'已保存消息，通知结果待确认，请勿重复发送',
    team_failed:'托管处理失败',read:'已签收',replied:'已回复'
  })[route]||'已存入原会话收件箱'
}
function sessionState(p){
  if(p.sleeping||p.lifecycle==='sleeping')return '休眠';
  return ({active:'工作中',present:'已登记',idle:'空闲',ended:'已离线',known:'已知',waiting:'等待中',busy:'忙碌'})[p.lifecycle]||p.lifecycle
}
let bindingView=null,sessionTicket=0;
function bindingError(text){$('bindingError').textContent=text;$('bindingError').hidden=!text}
function roleChoice(){return bindingView?.team.members.find(m=>m.role===$('bindingRole').value)}
function fitsRole(m,s){return m.harness===s.host||(m.harness==='agy-cli'&&s.host==='agy')}
function showBinding(peer=null){
  if(!activeProject||!data||busy()||!streamReady)return;
  if(!data.config||!members().length){
    ask('先保存角色清单','请先在团队配置中保存角色，再选择「绑定原会话」。保存配置不会启动模型。',()=>$('edit').click());
    return
  }
  // Keep the exact roster seen at selection time, even across SSE refreshes.
  bindingView={id:activeProject,config:data.config,team:data.team,sessions:[]};
  const best=peer?(members().find(m=>m.role===peer.role)||members().find(m=>fitsRole(m,peer))):current();
  $('bindingProject').textContent=data.project+'  /  '+data.team.name;
  $('bindingRole').replaceChildren(...members().map(m=>new Option(
    m.title+'  ·  @'+m.role+'  /  '+(m.harness==='codex'?'Codex':'AGY'),m.role)));
  if(best)$('bindingRole').value=best.role;
  $('bindingSessions').replaceChildren();$('existingBinding').replaceChildren();
  $('bindingNote').textContent='';bindingError('');
  $('bindingDialog').showModal();
  fetchSessions(peer?.address)
}
async function fetchSessions(preselect){
  const ticket=++sessionTicket, view=bindingView;
  $('refreshSessions').disabled=$('confirmBinding').disabled=$('bindingRole').disabled=true;
  $('unbindNative').hidden=true;
  $('bindingSessions').textContent='正在读取当前项目的会话…';
  try{
    const result=await request('details',undefined,view.id);
    if(sessionTicket!==ticket||bindingView!==view||view.id!==result.id)return;
    view.sessions=result.sessions;
    drawSessions(preselect);
  }catch(e){
    if(ticket===sessionTicket){$('bindingSessions').textContent='';bindingError(e.message)}
  }finally{
    if(ticket===sessionTicket)$('refreshSessions').disabled=$('bindingRole').disabled=false
  }
}
function drawSessions(preselect){
  bindingError('');
  const m=roleChoice(), native=m.mode==='native';
  const peers=bindingView.sessions.filter(p=>fitsRole(m,p)&&(p.eligible||p.address===m.address))
    .sort((a,b)=>Number(b.address===m.address)-Number(a.address===m.address)||Number(b.current)-Number(a.current)||b.touched_ms-a.touched_ms);
  $('existingBinding').innerHTML='<div><span>'+(native?'当前绑定 · 原会话':m.address?'当前绑定 · 托管会话':'尚未分配会话')+'</span>'+
    (native?'<span>'+esc(stamp(m.bound_ms,true))+'</span>':'')+'</div>'+
    (m.address?'<code>'+esc(m.address)+'</code>':'');
  $('unbindNative').hidden=!m.binding_token;
  $('unbindNative').disabled=false;
  $('confirmBinding').textContent=native?'更换绑定':'绑定会话';
  $('bindingNote').textContent='原会话继续通过宿主钩子或队列收信，保留原有上下文和权限，不会由 HIAI 接管。'+
    (bindingView.team.state==='ready'?'绑定后立即生效。':'绑定后请启动团队使角色寻址生效。')+
    (m.address&&!native?'原托管成员将停用，历史保留。':'');
  const selected=preselect??(native?m.address:null);
  $('bindingSessions').innerHTML=peers.map(p=>{
    const same=p.address===m.address, disabled=!p.eligible||!!(p.role&&p.role!==m.role);
    return '<label class="session-choice'+(disabled?' unavailable':'')+'"><input type="radio" name="existing-session" value="'+esc(p.address)+'" '+
        (p.address===selected?'checked ':'')+(disabled?'disabled':'')+'><span class="session-text">'+
        '<span><b>'+esc(nativeHost(p.host))+'</b>'+(p.current?'<span class="current-session">启动工作台的会话</span>':'')+
        (p.role?'<span class="session-role">@'+esc(p.role)+'</span>':'')+'</span>'+
        '<code>'+esc(p.address)+'</code><small>'+esc(sessionState(p))+' · '+esc(stamp(p.touched_ms,true))+
        (same?' · 当前绑定':disabled?' · 请先解除原绑定':'')+'</small></span></label>'
  }).join('')||'<p class="no-sessions">暂无符合条件的 '+(m.harness==='codex'?'Codex':'AGY')+' 原会话。请在对应宿主中打开这个项目，开始一轮对话后点击刷新。</p>';
  checkBinding()
}
function checkBinding(){
  const input=$('bindingSessions').querySelector('input:checked');
  $('confirmBinding').disabled=!input||input.disabled||input.value===roleChoice()?.address
}
function changeBinding(remove){
  const view=bindingView, m=roleChoice();
  if(!view||view.id!==activeProject||!m||busy())return;
  const target=remove?null:$('bindingSessions').querySelector('input:checked:not(:disabled)')?.value;
  if(!remove&&!target)return;
  const args={action:remove?'unbind':'bind',role:m.role,config:view.config,revision:view.team.revision,token:m.binding_token};
  if(!remove)args.address=target;
  const question=remove?'解除 @'+m.role+' 的原会话绑定？':'将 @'+m.role+' 分配给此原会话？';
  const note=remove?(m.has_fallback?'将优先恢复仍匹配的原托管成员。':'该角色可能需要重新启动团队。'):
    '此地址将接收发送给该角色的消息。不会导入或转发原会话的历史。';
  ask(question,data.project+' · '+m.title+'\n'+(target||m.address||'')+'\n'+note,()=>{
    if(view!==bindingView||activeProject!==view.id)return;
    bindingError('');
    action(args,result=>{
      if(view===bindingView)$('bindingDialog').close();
      toast(result.detail||'角色绑定已更新')
    })
  })
}
$('bindingDialog').onclose=()=>{++sessionTicket;bindingView=null;$('bindingSessions').replaceChildren()};
$('assignNative').onclick=()=>showBinding();
$('bindFromProfile').onclick=()=>{$('profile').close();showBinding()};
$('refreshSessions').onclick=()=>fetchSessions();
$('bindingRole').onchange=()=>drawSessions();
$('bindingSessions').onchange=checkBinding;
$('confirmBinding').onclick=()=>changeBinding(false);
$('unbindNative').onclick=()=>changeBinding(true);
$('cancelBinding').onclick=()=>$('bindingDialog').close();
