import { mkdtemp, writeFile, readFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { randomBytes, randomUUID } from 'node:crypto';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from '/Volumes/CORSAIR/projects/openmuse/verification/upstream-source.mjs';
import { removeTempDir } from '/Volumes/CORSAIR/projects/openmuse/server/testing/cleanup.ts';
const root = await mkdtemp(join(tmpdir(), 'omb-cursor-audit-'));
const owner = randomBytes(32).toString('base64url');
let node;
try {
  await promisify(execFile)(process.execPath, [upstreamPath('backend/rust/tests/fixtures/task-rollback.mjs'), root, 'seed-http', randomUUID()], {
    env: { HOME:root, OMB_DATA_DIR:root, OMB_THREAD_ROWS:'off', PATH:process.env.PATH }, timeout:15000,
  });
  await writeFile(join(root,'environment-id'),randomUUID());
  node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN:owner, OMB_DEV_TRUST_LOCAL_BROWSER:'0' },
    undefined,undefined,undefined,undefined,undefined,[],undefined,undefined,(_config,copy)=>copyVerificationWorkspace(root,copy));
  const base = node.info.url;
  const post = async (path,body,headers={}) => {
    const r = await fetch(base+path,{method:'POST',headers:{'content-type':'application/json',...headers},body:JSON.stringify(body),signal:AbortSignal.timeout(5000)});
    if(r.status!==200)throw new Error(`${path}: ${r.status}`);
    return r.json();
  };
  const invite = await post('/api/auth/pairing',{scopes:['client']},{origin:base,'x-openmausbot-desktop-owner':owner});
  const paired = await post('/api/auth/pair',{code:invite.code,cookie:false,label:'Cursor audit',attemptId:randomUUID()});
  const headers = {authorization:`Bearer ${paired.token}`};
  const snapshot = await (await fetch(base+'/api/bots?messages=50',{headers})).json();
  const epoch = snapshot.cursor.slice(0,snapshot.cursor.lastIndexOf(':'));
  const controller = new AbortController();
  const r = await fetch(base+'/api/events?since='+encodeURIComponent(epoch+':0'),{headers,signal:controller.signal});
  const reader = r.body.getReader();
  const timer = setTimeout(()=>controller.abort(),1000);
  let body='';
  try { for(;;){const {done,value}=await reader.read();if(done)break;body+=new TextDecoder().decode(value);} }catch(e){if(e.name!=='AbortError')throw e;}finally{clearTimeout(timer);}
  const frames=body.split('\n\n').filter(Boolean).map(chunk=>{
    const data=chunk.split('\n').find(line=>line.startsWith('data: '));
    return data?{id:chunk.split('\n').find(line=>line.startsWith('id: '))?.slice(4),frame:JSON.parse(data.slice(6))}:null;
  }).filter(Boolean);
  const result={reference:'0674580efe916bd6853dcaa52ec452f4b052f10b',snapshotCursor:snapshot.cursor,replayRequested:epoch+':0',status:r.status,observationMilliseconds:1000,frames};
  await writeFile('/private/tmp/omb-cursor-audit.json',JSON.stringify(result,null,2)+'\n');
  console.log(JSON.stringify({snapshotCursor:snapshot.cursor,frames:frames.map(({id,frame})=>({id,kind:frame.kind,keys:Object.keys(frame)}))}));
}finally{if(node)await node.close();await removeTempDir(root);}
