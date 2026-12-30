"use strict";

// The management server appends the same catalogue that Rust deserializes.
// Nothing here depends on user data, a network lookup or a particular host.
function createDeliveryView(catalogue){
  const entries=new Map(Object.entries(catalogue).map(([code,row])=>[code,Object.freeze({...row,code})]));
  const unknown=entries.get('unknown');
  const get=code=>entries.get(code)||unknown;
  const describe=row=>row.label+' · '+row.detail;

  // Group equal outcomes once, preserving all recipients. A successful save
  // does not imply that the host has accepted a notice or that anyone read it.
  function notices(rows,display){
    const groups=new Map();
    for(const item of Array.isArray(rows)?rows:[]){
      if(typeof item?.role!=='string')continue;
      const state=get(item.status),key=state.notification?state:unknown;
      if(!groups.has(key))groups.set(key,[]);
      groups.get(key).push(display(item.role))
    }
    return [...groups].map(([state,roles])=>roles.join('、')+' '+describe(state)).join('\n')
  }
  return Object.freeze({get,notices,describe})
}
