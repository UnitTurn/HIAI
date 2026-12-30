'use strict';
// Mirror the management origin's embedded script. No second status table.
const fs=require('node:fs');
const path=require('node:path');
const source=name=>fs.readFileSync(path.join(__dirname,'../../ui',name),'utf8');
const catalogue=source('delivery-status.json');
const states=JSON.parse(catalogue);
const script=source('delivery.js')+'\nconst Delivery = createDeliveryView('+catalogue+');\n';
// A single synthetic mixed result exercises each notification surface without
// submitting nineteen mutations. Keep the scenario's original row as well.
const publicStates=Object.entries(states).filter(([,row])=>row.notification);
function mixedNotices(){
  return [...publicStates.map(([status],i)=>({status,role:'sample'+i})),
    {role:'future',status:'untrusted-example'}, {role:'missing',status:'__proto__'}]
}
async function checkNotices(node){
  const assert=require('node:assert/strict');
  const text=await node.innerText();
  assert.equal(publicStates.length,19);
  for(const [,row] of publicStates){
    assert.ok(text.includes(row.label)&&text.includes(row.detail),'missing '+row.label)
  }
  assert.ok(text.includes(states.unknown.label));
  assert.doesNotMatch(text,/已登记通知|untrusted-example|__proto__/);
  assert.ok(await node.evaluate(el=>el.scrollWidth<=el.clientWidth+1&&el.tabIndex===0))
}
module.exports={states,script,mixedNotices,checkNotices};
