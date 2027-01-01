import {test} from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';

function viewer(search='') {
  const html=fs.readFileSync(new URL('./watch-web.html',import.meta.url),'utf8');
  const script=html.split('<script>')[1].split('</script>')[0].replace('refresh();setInterval(refresh,3000);','');
  const elements=new Map();
  const context=vm.createContext({URLSearchParams,Intl,Date,location:{search},document:{
    getElementById(id){if(!elements.has(id))elements.set(id,{style:{}});return elements.get(id)},addEventListener(){}}});
  vm.runInContext(script,context);
  return (code)=>vm.runInContext(code,context);
}

test('completion uses requirements, not blended score; keeps setup and repair separate',()=>{
  const run=viewer();
  run(`globalThis.slot={live:{stages:{setup:{checks:[{check:'crew_spec_match',raw:{satisfied:90,total:100}}]},repair:{checks:[{check:'crew_spec_match',raw:{satisfied:100,total:100}}]}}},score_bp:9800};`);
  assert.match(run("scoreCell(slot,'setup')"),/90\.0%/);
  assert.match(run("scoreCell(slot,'repair')"),/100\.0%/);
  assert.equal(run("configurationScore({live:{},verdicts:[]},'setup')"),null);
  assert.match(run("scoreCell({live:{},verdicts:[{stage_id:'setup',check:'crew_spec_match',detail:'186 of 187 requirements met'}]},'setup')"),/99\.5%/);
});

test('retained completion combines the same requirements as the live stage',()=>{
  const run=viewer();
  run(`globalThis.slot={live:{},verdicts:[
    {stage_id:'setup',check:'crew_spec_match',detail:'2 of 2 requirements met'},
    {stage_id:'setup',check:'schema_matches',detail:'1 of 4 requirements met'},
    {stage_id:'repair',check:'schema_matches',detail:'1 of 1 requirements met'}
  ]}`);
  assert.match(run("scoreCell(slot,'setup')"),/50\.0%/);
  run("slot.verdicts[0].detail='0 of 0 requirements met'");
  assert.match(run("scoreCell(slot,'setup')"),/25\.0%/);
  run("slot.verdicts.pop(); slot.verdicts.pop()");
  assert.equal(run("configurationScore(slot,'setup')"),null);
});

test('object progress caps extras, preserves unknowns and escapes table content',()=>{
  const run=viewer();
  run(`globalThis.slot={key:'x',run:{key:'r',home:'/workstation-1',cases:[{case_id:'<script>',stages:['setup','repair']}]},case_id:'<script>',trial_index:0,state:'abandoned',worker_unobserved:true,live:{documents:{Agent:10},schemas:[],tool_calls:70,failed_tool_calls:20},goal:[{collection:'Agent',min:7},{collection:'schemas',min:6}]};`);
  assert.equal(run('objectProgress(slot)'),100*7/13);
  const table=run('trialTable([slot])');
  assert.match(table,/<table/);assert.match(table,/Incomplete attempt/);assert.match(table,/Worker unavailable/);assert.match(table,/10 \/ 7/);assert.match(table,/20 \/ 70/);
  assert.match(table,/&lt;script&gt;/);assert.doesNotMatch(table,/<script>/);
  assert.equal(run('objectProgress({...slot,live:{}})'),null);
});

test('active view follows current runs; selected batch retains only its explicit members',()=>{
  const run=viewer('?runs=old-a,old-b');
  run(`globalThis.items=[{key:'old-a',counts:{pass:16}},{key:'old-b',counts:{fail:16}},{key:'new-a',counts:{running:16}},{key:'new-b',counts:{running:16}}]`);
  assert.equal(run("JSON.stringify(selectedRunKeys(items,'active'))"),'["new-a","new-b"]');
  assert.equal(run("JSON.stringify(selectedRunKeys(items,'batch'))"),'["old-a","old-b"]');
  assert.equal(run("JSON.stringify(selectedRunKeys(items,'old-b'))"),'["old-b"]');
  run("items[2].counts={pass:16};items[3].counts={fail:16}");
  assert.equal(run("JSON.stringify(selectedRunKeys(items,'active'))"),'[]');
  assert.equal(run("JSON.stringify(selectedRunKeys(items,'batch'))"),'["old-a","old-b"]');
});

test('failure distribution counts affected trials and keeps execution failures separate',()=>{
 const run=viewer();
 run(`globalThis.sample={live:{stages:{setup:{checks:[{check:'crew_spec_match',raw:{satisfied:9,total:10,categories:{automation:{satisfied:4,total:5},permissions:{satisfied:5,total:5}}}}]},repair:{checks:[{check:'crew_spec_match',raw:{satisfied:10,total:10,categories:{automation:{satisfied:5,total:5},permissions:{satisfied:5,total:5}}}}]}}},latest:{stages:[]}}`);
 run(`globalThis.result=failureDistribution([sample,{...sample,live:{stages:{}},latest:{stages:[{stage_id:'setup',failure_kind:'tool'},{stage_id:'repair',failure_kind:'skipped_prerequisite'}]}}])`);
 assert.equal(run('result.improved'),1);
 assert.equal(run("result.categories.find(c=>c.stage==='setup'&&c.category==='automation').affected"),1);
 assert.equal(run("result.categories.find(c=>c.stage==='setup'&&c.category==='permissions').affected"),0);
 assert.equal(run('result.endings.length'),1);
 assert.equal(run('result.endings[0].reason'),'tool');
});

test('pending calls preserve reported token lower bounds without claiming exact totals',()=>{
 const run=viewer();
 run(`globalThis.slots=[{live:{input_tokens:100}},{live:{input_tokens:null,reported_input_tokens:50}},{live:{}}]`);
 assert.equal(run("readingText(tokenReading(slots[0].live,'input_tokens'))"),'100');
 assert.equal(run("readingText(tokenReading(slots[1].live,'input_tokens'))"),'≥50');
 assert.equal(run("readingText(tokenReading(slots[2].live,'input_tokens'))"),'pending');
 assert.equal(run("readingText(tokenSummary(slots,'input_tokens'))"),'≥150');
 assert.equal(run("readingText(tokenMean(slots,'input_tokens'))"),'≥50');
 assert.equal(run("tokenSummary(slots,'input_tokens').reporting"),2);
 assert.equal(run("tokenMean([],'input_tokens').value"),null);
 run('slots[1].live.input_tokens=60;slots[2].live.input_tokens=80');
 assert.equal(run("readingText(tokenSummary(slots,'input_tokens'))"),'240');
 assert.equal(run("readingText(tokenMean(slots,'input_tokens'))"),'80');
});

test('context separates missing measurements, peak input and the two compaction kinds',()=>{
 const run=viewer();
 assert.equal(run('contextCell({})'),'—');
 run(`globalThis.live={session_contexts:[{session_id:'<s>',last_prompt_tokens:null,peak_prompt_tokens:8000,last_estimated_input_tokens:7000,context_window:128000,session_compactions:0,provider_reductions:2}]}`);
 assert.match(run('contextCell(live)'),/— \/ 8K/);
 assert.match(run('contextCell(live)'),/0 session \+ 2 in-request/);
 assert.match(run('contextDetail(live)'),/&lt;s&gt;/);
 assert.match(run('contextDetail(live)'),/Last input \(estimated\)/);
 assert.doesNotMatch(run('contextDetail(live)'),/<s>/);
});

test('schema completion appears under its actual stage name',()=>{
 const run=viewer();
 run(`globalThis.slot={key:'schema',run:{home:'/workstation-2',cases:[{case_id:'search',stages:['configure','use']}]},case_id:'search',trial_index:0,state:'pass',goal:[],live:{stages:{configure:{checks:[{check:'schema_matches',raw:{satisfied:7,total:8}}]}}}}`);
 assert.match(run("scoreCell(slot,'configure')"),/87\.5%/);
 const table=run('trialTable([slot])');
 assert.match(table,/<th>configure<\/th>/);
 assert.match(table,/<th>use<\/th>/);
 assert.match(table,/87\.5%/);
 assert.doesNotMatch(table,/<th>Initial<\/th>/);
});

test('run evidence uses frozen identities and preserves missing and zero settings',()=>{
 const run=viewer();
 run(`globalThis.selected=[{run:{run_id:'<first>',split:'held_out',source_commit:'abc123',source_dirty:true,definition:{definition_id:'suite',digest:'sha256:definition',comparability_version:2},seed_base:0,max_infra_retries:0},subjects:[{label:'<subject>',subject:{agent_slot:'engineer',pack_digest:'sha256:pack'}}],slots:[{case_id:'setup'},{case_id:'setup'},{case_id:'repair'}]},{run:{run_id:'older',definition:{definition_id:'older suite'}}}]`);
 const table=run('evidenceTable(selected)');
 assert.match(table,/&lt;first&gt;<br>held_out/);
 assert.match(table,/abc123<\/code> \(modified\)/);
 assert.match(table,/suite<br>Version 2<br><code>sha256:definition/);
 assert.match(table,/setup, repair/);
 assert.match(table,/&lt;subject&gt; · engineer/);
 assert.match(table,/sha256:pack/);
 assert.match(table,/Trials per case —<br>Seed base 0<br>Concurrency —<br>Infrastructure retries 0/);
 assert.doesNotMatch(table,/<first>|<subject>|—<\/code> \(clean\)/);
});

test('tool call totals show reporting coverage and detail preserves unknown counts',()=>{
 const run=viewer();
 run(`globalThis.current={key:'r',home:'/station',run:{definition:{}},cases:[],slots:[
  {cell_id:'engineer',case_id:'observed',trial_index:0,state:'pass',goal:[],live:{tool_calls:14,failed_tool_calls:0}},
  {cell_id:'engineer',case_id:'missing',trial_index:0,state:'pass',goal:[],live:{}}]};
  runs=[current];render();
  selectedTrial='r:engineer:missing:0';renderDetail();`);
 assert.match(run("$('stats').innerHTML"),/≥14.*≥0 rejected or failed.*1\/2 trials reporting calls/);
 assert.match(run("$('detailBody').innerHTML"),/<b>—<\/b><small>failed tool calls/);
 run("selectedTrial='r:engineer:observed:0';renderDetail();");
 assert.match(run("$('detailBody').innerHTML"),/<b>0<\/b><small>failed tool calls/);
 run("current.slots.shift();selectedTrial=null;render();");
 assert.match(run("$('stats').innerHTML"),/Tool calls.*pending.*0\/1 trials reporting calls/);
});
