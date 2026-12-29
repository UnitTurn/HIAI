'use strict';
// Synthetic counts only. The two windows have different starts and shares.
const sample=require('./usage-fixture.cjs');
module.exports=function workloadSample(hours=168,variant='full'){
  const data=sample(hours);
  if(variant==='legacy')return data;
  const end=data.as_of_ms,hour=3600000;
  function window(common){
    const latest=variant==='short'?.5:48;
    const elapsed=common?Math.min(latest,hours||360):hours||400;
    const rows=[
      ['lead','项目负责人','codex',96,1860000,42000,27,19,42,24,24,10,3],
      ['dev','工程开发','codex',44,1210000,26000,13,12,22,28,12,16,3],
      ['design','交互设计','agy',40,890000,18000,11,10,18,26,8,13,3],
      ['review','独立审查','agy',20,440000,10000,6,7,14,18,6,11,3]
    ];
    const roles=rows.map(([role,title,host,calls,total,output,turns,active,sent,received,requests,incoming,partners],i)=>{
      const factor=common?(i===0?.25:.5):1;
      const coverage=i===1?'bound_session':'exact',cached=total*.6;
      return {role,title,host,coverage,status:'ok',partial:false,bound_ms:end-[400,240,150,latest][i]*hour,
        first_ms:end-(Math.min(elapsed,8)-1)*hour,last_ms:end-hour,calls:calls*factor,total_tokens:total*factor,
        input_tokens:(total-output-cached)*factor,output_tokens:output*factor,cached_tokens:cached*factor,
        observed_turns:i===2?null:Math.ceil(turns*factor),active_hours:Math.min(active,elapsed,7),
        sent:common?sent/2:sent,received:common?received/2:received,
        requests_sent:common?requests/2:requests,requests_received:common?Math.floor(incoming/2)+(i===2?1:0):incoming,partners}
    });
    const w={from_ms:!hours&&!common?0:end-elapsed*hour,to_ms:end,roles,partial:false,messages:common?48:96,
      lead_messages:common?33:66,lateral_messages:common?15:30};
    if(variant==='short'){
      for(const [i,r] of roles.entries()){
        const total=[600000,90000,80000,30000][i],output=[400,1800,1200,600][i];
        Object.assign(r,{calls:[4,8,4,4][i],total_tokens:total,output_tokens:output,
          input_tokens:total*.4-output,cached_tokens:total*.6,observed_turns:2,active_hours:1,
          first_ms:end-.4*hour,last_ms:end-.1*hour})
      }
    }else if(variant==='noLead'){
      w.roles[0].role='owner';w.lead_messages=null;w.lateral_messages=null
    }else if(variant==='partial'){
      w.partial=true;
      for(const [i,coverage] of ['membership_unverified','binding_conflict','unavailable'].entries()){
        Object.assign(roles[i+1],{status:'unavailable',coverage,partial:true,calls:null,total_tokens:null,
          input_tokens:null,output_tokens:null,cached_tokens:null,observed_turns:null,active_hours:null})
      }
    }else if(variant==='zero'){
      Object.assign(roles[0],{calls:0,total_tokens:0,output_tokens:0,input_tokens:0,cached_tokens:0,active_hours:null,
        status:'empty',observed_turns:null});
      for(const r of roles)r.requests_sent=0
    }else if(variant==='empty')w.roles=[];
    return w
  }
  data.workload={window:window(false),common:window(true)};
  data.roles=data.workload.window.roles.map((r,i)=>({...r,reasoning_tokens:null,
    costs:i===0?[{unit:'USD',amount:.025}]:[],priced_calls:i===0?3:0}));
  const available=data.roles.filter(r=>r.status!=='unavailable');
  data.totals={partial:data.workload.window.partial,reasoning_tokens:null,priced_calls:data.roles[0]?.priced_calls||0,
    costs:data.roles[0]?.costs||[]};
  for(const key of ['calls','input_tokens','cached_tokens','output_tokens','total_tokens'])
    data.totals[key]=available.reduce((sum,r)=>sum+r[key],0);
  data.models=[];data.trend=[];
  return data
};
