import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {mkdirSync,readFileSync,writeFileSync} from 'node:fs';
import {join} from 'node:path';
import {setup,until} from './harness.mjs';
import {registry} from './fixtures/registry.mjs';

const h=await setup();
const {serverDir,serverUrl,agentDir,cli}=h;
const overview=()=>cli('extension-overview');
async function browserCheck(){
  if(!process.env.SMELTER_RUNS_BROWSER) return;
  const {chromium}=createRequire(import.meta.url)('playwright-core');
  const browser=await chromium.launch({executablePath:process.env.SMELTER_CHROME,headless:true});
  try {
    for(const role of ['reader','admin']){
      const page=await browser.newPage({ignoreHTTPSErrors:true});
      const errors=[],methods=[];
      page.on('pageerror',err=>errors.push(err.message));
      page.on('request',req=>{if(req.url().endsWith('/extensions'))methods.push(req.method())});
      page.setDefaultTimeout(10000);
      await page.goto(serverUrl);
      await page.locator('#token').fill(readFileSync(join(serverDir,role+'.token'),'utf8').trim());
      await page.locator('#token').press('Enter');
      await page.locator('.tabs').getByText(role,{exact:true}).waitFor();
      const tab=page.getByRole('button',{name:'Modules',exact:true});
      if(role==='reader'){
        assert.equal(await tab.count(),0);
        assert.deepEqual(methods,[]);
      }else{
        await tab.click();
        await page.getByText('Disabled',{exact:true}).waitFor();
        await page.getByText('Independent publisher inventory',{exact:false}).waitFor();
        await page.getByRole('searchbox').fill('example.step');
        for(const width of [390,1440]){
          await page.setViewportSize({width,height:900});
          assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth),width);
        }
        assert.deepEqual(methods,['GET']);
      }
      assert.deepEqual(errors,[]);
      await page.close();
    }
  }finally{await browser.close()}
}
try{
  const save=(file,data)=>writeFileSync(join(serverDir,file),JSON.stringify(data));
  save('projects.json',{projects:[{name:'game',file:'private-file.yml'}]});
  save('private-file.yml',{version:1,jobs:{
    build:{command:[process.execPath,'-e',"require('fs').writeFileSync('input.txt','private-payload')"],artifacts:['input.txt']},
    convert:{needs:['build'],inputs:[{from:'build',path:'input.txt'}],
      step:{extension:'example.step',recipe:'uppercase'},artifacts:['result']},
  }});
  writeFileSync(join(serverDir,'extensions.json'),registry('step',2));
  mkdirSync(agentDir,{recursive:true});
  writeFileSync(join(agentDir,'extensions.json'),registry('step',1));
  await h.startServer();
  for (const role of ['reader','operator','publisher'])
    assert.throws(()=>cli('--role',role,'extension-overview'),/403/);
  h.startAgent();
  const peer=h.startAgent('empty');
  await until(()=>overview().agents.filter(a=>a.online).length===2);
  const plan=cli('start','game');
  const pin=plan.plan.jobs.convert.step.pin;
  await until(()=>cli('queue').waiting.some(item=>item.reasons.includes('extension')));
  assert.deepEqual(overview().projects[0].modules[0].pin,pin);
  cli('extension','disable','example.step','--confirm');
  const result=overview();
  assert.equal(result.agents.flatMap(a=>a.modules).length,1);
  assert.equal(result.server[0].enabled,false);
  assert.equal(result.projects[0].modules[0].pin,null);
  assert.equal(result.history[0].latest,plan.pipeline_id);
  assert.deepEqual(result.history[0].pin,pin);
  assert.equal(result.history[0].available,false);
  assert.equal(result.jobs[0].agents.reason,'missing_pin_or_wire');
  assert.equal(result.publisher.inventory,'unknown');
  assert.doesNotMatch(JSON.stringify(result),/private-|\.token|node\.exe|workspace.read.*function|const extension|extension-sources/);
  await h.stop(peer);
  await until(()=>overview().agents.some(a=>!a.online));
  await browserCheck();
  console.log('Admin overview passed: read-only roles, offline node, missing exact pin, disabled registry and retry impact');
}finally{await h.cleanup()}
