'use strict';
// Synthetic aggregates shared by the Node and browser tests.
module.exports=function usageSample(hours=168,variant='mixed'){
  const as_of_ms=Date.UTC(2030,5,18,12),bucket_ms=hours===24?3600000:hours===168?21600000:86400000;
  const blank={calls:null,input_tokens:null,cached_tokens:null,output_tokens:null,reasoning_tokens:null,
    total_tokens:null,priced_calls:0,costs:[],partial:true};
  const a={calls:4,input_tokens:100,cached_tokens:400,output_tokens:120,reasoning_tokens:40,
    total_tokens:620,reported_total:4,reported_reasoning:4,priced_calls:3,
    costs:[{unit:'USD',amount:.025,input_amount:.008,cached_amount:.0075,output_amount:.0095}],partial:false};
  const b={calls:2,input_tokens:50,cached_tokens:0,output_tokens:30,reasoning_tokens:10,
    total_tokens:80,reported_total:2,reported_reasoning:2,priced_calls:1,
    costs:[{unit:'CNY',amount:.1,input_amount:.04,cached_amount:0,output_amount:.06}],partial:false};
  const c={calls:3,input_tokens:90,cached_tokens:310,output_tokens:60,reasoning_tokens:null,
    total_tokens:460,reported_total:3,reported_reasoning:0,priced_calls:2,
    costs:[{unit:'credits',amount:1.25,input_amount:.2,cached_amount:.7,output_amount:.35}],partial:variant!=='reasoning'};
  let totals={calls:9,input_tokens:240,cached_tokens:710,output_tokens:210,reasoning_tokens:50,
    total_tokens:1160,reported_total:9,reported_reasoning:6,cache_share:710/950,
    priced_calls:6,costs:[...a.costs,...b.costs,...c.costs],partial:true};
  let roles=[
    {role:'alpha',title:'甲',host:'codex',status:'ok',observed_turns:2,...a},
    {role:'beta',title:'乙',host:'codex',status:'ok',...b},
    {role:'gamma',title:'丙',host:'agy',status:'partial',...c},
    {role:'delta',title:'丁',host:'agy',status:'unavailable',...blank}
  ];
  const rate={source:'local',per_tokens:1000000,unit:'USD',input:100,cached:25,output:100};
  let models=[{host:'codex',model:'sample-a',rate,...a},{host:'codex',model:'sample-b',...b},{host:'agy',model:'sample-c',...c}];
  let series=[a,b,c];
  if(variant==='reasoning'){
    roles=roles.slice(0,3);roles[2].status='ok'
  }else if(variant==='solo'){
    totals={...b,costs:[],priced_calls:0};
    roles=[{role:'solo',title:'独立样本',host:'codex',status:'ok',...totals}];
    models=[{host:'codex',model:'sample-d',...totals}];series=[totals]
  }else if(variant==='empty'||variant==='unbound'||variant==='unavailable'){
    totals=variant==='unavailable'?blank:{...blank,calls:0,partial:false};
    roles=variant==='unbound'?[]:[{role:'sample',title:'样本',host:'agy',status:variant,...totals}];
    models=[];series=[]
  }
  const trend=series.map((s,i)=>({...s,start_ms:as_of_ms-(series.length-i)*bucket_ms}));
  return {version:1,as_of_ms,hours,bucket_ms,totals,roles,models,trend}
};
