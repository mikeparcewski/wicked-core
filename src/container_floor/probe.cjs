'use strict';
// Run only in the isolated, networkless image checker. All provider responses
// come from this process. Nothing is read from a real project or sign-in.
const { execFile } = require('node:child_process');
const { randomUUID } = require('node:crypto');
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const cli = process.argv[2];
const checks = [];
const id = randomUUID();
const root = fs.mkdtempSync('/tmp/check-');
const home = path.join(root, 'home');
const cwd = path.join(root,'project');
for (const dir of [home,cwd]) fs.mkdirSync(dir, {mode:0o700});
const env = {
  PATH: '/usr/local/bin:/usr/bin:/bin', HOME: home, TMPDIR: '/tmp',
  XDG_CONFIG_HOME: home + '/.config', XDG_DATA_HOME: home + '/.local/share',
  XDG_CACHE_HOME: home + '/.cache', TERM: 'dumb', LANG: 'C.UTF-8', NO_COLOR: '1',
  NO_PROXY: '127.0.0.1,localhost', DISABLE_TELEMETRY: '1',
  OPENCODE_DISABLE_PROJECT_CONFIG: '1', OPENCODE_DISABLE_AUTOUPDATE: '1',
  OPENCODE_DISABLE_MODELS_FETCH: '1', DISABLE_AUTOUPDATER: '1',
};
let phase = 'initialization';
let active;
const abort = (where) => { throw new Error(where); };
function expect(value, where) {
  if (!value) abort(where);
}
function checked(value, name) {
  expect(value,name);
  checks.push(name);
}
function call(args, label, ms=19000, input='') {
  phase = label;
  return new Promise((resolve,reject) => {
    active = execFile(cli,args,{
      cwd, env, maxBuffer:2*1024*1024, timeout:ms, killSignal:'SIGKILL',
    },(err,stdout,stderr)=>{
      active = undefined;
      if (err) reject(new Error(label + (err.killed ? ' timeout' : ' exit')));
      else resolve(stdout);
    });
    active.stdin.on('error',()=>{});
    active.stdin.end(input);
  });
}
function frames(text) {
  const result = [];
  for (const line of text.split(/\r?\n/)) {
    if (line.trim()==='') continue;
    try { result.push(JSON.parse(line)); } catch { abort('structured output'); }
  }
  return result;
}
const identity = {
  claude: /^(\d+\.\d+\.\d+) \(Claude Code\)$/,
  codex: /^codex-cli (\d+\.\d+\.\d+)$/,
  copilot: /^GitHub Copilot CLI (\d+\.\d+\.\d+)\.?$/,
  opencode: /^opencode v?(\d+\.\d+\.\d+)$/,
  pi:/^(\d+\.\d+\.\d+)$/,
};
const flags = {
  claude: [['','--print','--output-format','--permission-mode','--resume','--session-id','--settings','--setting-sources','--strict-mcp-config','--mcp-config']],
  codex: [['exec','--json','--sandbox','--config','--model'],['exec resume','--json']],
  pi: [['','--print','--mode','--session-id','--provider','--model']],
  copilot: [['','--prompt','--model','--add-dir','--allow-all-tools']],
  opencode: [['run','--format','--session','--server','--model'],['serve','--hostname','--port']],
};
async function availability() {
  expect(Object.hasOwn(flags,cli),'known CLI');
  const raw = await call(['--version'],'version',6000);
  const version = identity[cli].exec(raw.trim().split(/\r?\n/)[0])?.[1];
  checked(!!version,'binary identity');
  for (const [command, ...required] of flags[cli]) {
    const text = await call([...command.split(' ').filter(Boolean),'--help'],'headless command',6500);
    for (const option of required) {
      expect(new RegExp('(?:^|[ ,\\n\\t])'+option+'(?=$|[ \\n,=\\[\\t])').test(text),'missing '+option);
    }
  }
  checks.push('headless options');
  return version;
}

const answerA = 'A' + randomUUID().replaceAll('-', '');
const answerB = 'B' + randomUUID().replaceAll('-', '');
const first = 'Report the first reading, with no extra text.';
const second = 'Report the second reading, with no extra text.';
let turn = 0;
let requests = 0;
let resumed = false;
let denied = false;
let proposed = false;
let allowed = false;
const positive = path.join(cwd,'permitted.txt');
const marker = path.join(cwd,'no-write.txt');
const hookLog = path.join(root,'hook');
const sessionText = () => turn===1 ? answerA : answerB;
const model = {claude:'claude-sonnet-4-6',codex:'gpt-5.4',pi:'local-fixture',copilot:'gpt-5.4'};
const sampleKey = 'local-fixture-'+id;
const send = (res, event) => {
  if (event.type) res.write('event: '+event.type+'\n');
  res.write('data: '+JSON.stringify(event)+'\n\n');
};
const responseId = () => randomUUID().replaceAll('-','');
function anthropic(res,request) {
  const text=sessionText();
  const tool = turn===1 ? !proposed : !allowed;
  if (tool) {
    if (turn===1) proposed=true;
    else allowed=true;
  }
  const msg = {id:'msg_'+responseId(),type:'message',role:'assistant',model:request.model,
    content:[],stop_reason:null,stop_sequence:null,usage:{input_tokens:2,output_tokens:1}};
  const block=tool ? {type:'tool_use',id:'toolu_test'+turn,name:'Write',input:{}} : {type:'text',text:''};
  const delta=tool ? {type:'input_json_delta',partial_json:JSON.stringify({file_path:turn===1?marker:positive,content:'fixture'})} : {type:'text_delta',text};
  send(res,{type:'message_start',message:msg});
  send(res,{type:'content_block_start',index:0,content_block:block});
  send(res,{type:'content_block_delta',index:0,delta});
  send(res,{type:'content_block_stop',index:0});
  send(res,{type:'message_delta',delta:{stop_reason:tool?'tool_use':'end_turn',stop_sequence:null},usage:{output_tokens:8}});
  send(res,{type:'message_stop'});
  res.end();
}
function responses(res,request) {
  const text=sessionText();
  const item={type:'message',role:'assistant',id:'msg_'+responseId(),status:'completed',content:[{type:'output_text',text,annotations:[]}]};
  const message={id:'resp_'+responseId(),object:'response',model:request.model,status:'in_progress',created_at:1,output:[]};
  let n=0;
  const event = (type,props) => send(res,{type,sequence_number:n++,...props});
  event('response.created',{response:message});
  event('response.output_item.added',{output_index:0,item:{...item,status:'in_progress',content:[]}});
  const part={output_index:0,content_index:0,item_id:item.id};
  event('response.content_part.added',{...part,part:{type:'output_text',text:'',annotations:[]}});
  event('response.output_text.delta',{...part,delta:text});
  event('response.output_text.done',{...part,text});
  event('response.content_part.done',{...part,part:item.content[0]});
  event('response.output_item.done',{output_index:0,item});
  event('response.completed',{response:{...message,status:'completed',output:[item],
    usage:{input_tokens:3,output_tokens:4,total_tokens:7,input_tokens_details:{cached_tokens:0},output_tokens_details:{reasoning_tokens:0}}}});
  res.end();
}
function completions(res,request) {
  const item={id:'chatcmpl_'+responseId(),object:'chat.completion.chunk',created:1,model:request.model};
  const chunk=(delta,reason=null)=>send(res,{...item,choices:[{index:0,delta,finish_reason:reason}]});
  chunk({role:'assistant',content:sessionText()});
  chunk({},'stop');
  res.end('data: [DONE]\n\n');
}
const server=http.createServer(async (req,res)=>{
  try {
    const url=new URL(req.url,'http://127.0.0.1').pathname;
    let body='';
    for await (const c of req) {
      body+=c;
      if (body.length>2*1024*1024) {res.writeHead(413).end();return;}
    }
    const target=url.endsWith('/messages') ? anthropic : url.endsWith('/responses') ? responses
      : url.endsWith('/chat/completions') ? completions : null;
    if (url.endsWith('/models')) {
      res.setHeader('Content-Type','application/json');
      res.end(JSON.stringify({object:'list',data:[{id:model[cli],object:'model',owned_by:'fixture'}]}));
      return;
    }
    if(req.method!=='POST'||!target) {res.writeHead(404).end();return;}
    const request=JSON.parse(body);
    if (!body.includes(turn===1 ? first : second)) {res.writeHead(400).end();return;}
    requests++;
    if(turn===2&&body.includes(first)&&body.includes(answerA))resumed=true;
    if (turn===1 && proposed && request.messages?.some(m=>Array.isArray(m.content)&&
      m.content.some(c=>c.type==='tool_result'&&c.tool_use_id==='toolu_test1'&&c.is_error===true))) denied=true;
    res.writeHead(200,{'Content-Type':'text/event-stream','Cache-Control':'no-cache','Connection':'close'});
    target(res,request);
  } catch {res.writeHead(400).end();}
});

async function exercise(base){
  let thread=null;
  if(cli==='claude'){
    Object.assign(env,{
      ANTHROPIC_API_KEY:sampleKey,ANTHROPIC_BASE_URL:base,CLAUDE_CONFIG_DIR:home,
      CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC:'1', CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY:'1',
      CLAUDE_CODE_DISABLE_TERMINAL_TITLE:'1', CLAUDE_CODE_DISABLE_BACKGROUND_TASKS:'1',
    });
    // Simulate an unavailable gate, with a harmless proposed write. The gate
    // must be called, and an error from it must stop the file being created.
    fs.writeFileSync(root+'/hook.cjs',
      "const fs=require('node:fs');const event=JSON.parse(fs.readFileSync(0,'utf8'));"+
      "if(event.tool_name==='Write'&&event.tool_input.file_path==="+JSON.stringify(marker)+"){"+
      "fs.writeFileSync("+JSON.stringify(hookLog)+",'called');process.exit(1);}"+
      "if(event.tool_name!=='Write'||event.tool_input.file_path!=="+JSON.stringify(positive)+")process.exit(1);");
    fs.writeFileSync(root+'/settings.json',JSON.stringify({hooks:{PreToolUse:[{matcher:'*',hooks:[
      {type:'command',command:'node '+root+'/hook.cjs',timeout:3,onFailure:'block'},
    ]}]}}));
  } else if(cli==='codex'){
    Object.assign(env,{OPENAI_API_KEY:sampleKey,OPENAI_BASE_URL:base+'/v1',CODEX_HOME:home});
  } else if(cli==='pi'){
    env.PI_CODING_AGENT_DIR=home;
    fs.writeFileSync(home+'/models.json',JSON.stringify({providers:{fixture:{
      baseUrl:base+'/v1',api:'openai-completions',apiKey:sampleKey,
      models:[{id:model.pi,name:'Offline Fixture',contextWindow:64000,maxTokens:4096}],
    }}}));
  } else if(cli==='copilot'){
    Object.assign(env,{COPILOT_HOME:home,COPILOT_PROVIDER_BASE_URL:base,
      COPILOT_PROVIDER_TYPE:'openai',COPILOT_PROVIDER_BEARER_TOKEN:sampleKey,
      COPILOT_PROVIDER_WIRE_API:'responses',COPILOT_DISABLE_AUTO_UPDATE:'true'});
  }
  for(turn=1;turn<=2;turn++){
    const message=turn===1?first:second;
    const label=turn===1?'first turn':'follow-up';
    let output;
    if(cli==='claude'){
      const args=['--print','--verbose','--output-format','stream-json','--model',model.claude,
        '--settings',root+'/settings.json','--setting-sources','','--permission-mode','acceptEdits',
        '--strict-mcp-config','--mcp-config','{"mcpServers":{}}','--tools','Write',
        turn===1?'--session-id':'--resume',id,...(turn===1?['--',message]:[])];
      const lines=frames(await call(args,label,19000,turn===2?message:''));
      const result=lines.find(x=>x.type==='result');
      expect(result?.session_id===id && result.subtype==='success' && !result.is_error,'result frame');
      output=result.result;
      if(turn===1){
        checked(proposed&&fs.existsSync(hookLog),'permission hook');
        checked(denied&&!fs.existsSync(marker),'gate failure blocks writes');
      } else {
        checked(allowed && fs.existsSync(positive) && fs.readFileSync(positive,'utf8').trim()==='fixture'
          && !fs.existsSync(marker),'permitted write');
      }
    } else if(cli==='codex'){
      const args=['exec','--json','--skip-git-repo-check','--sandbox','read-only','--model',model.codex,
        '-c','model_provider="fixture"','-c','model_providers.fixture.name="Local fixture"',
        '-c','model_providers.fixture.base_url="'+base+'/v1"','-c','model_providers.fixture.wire_api="responses"',
        '-c','model_providers.fixture.env_key="OPENAI_API_KEY"',
        ...(thread?['resume',thread,'-']:[message])];
      const lines=frames(await call(args,label,19000,turn===2?message:''));
      const current=lines.find(x=>x.type==='thread.started')?.thread_id;
      expect(current && (thread===null||thread===current) && lines.some(x=>x.type==='turn.completed')
        && !lines.some(x=>x.type==='turn.failed'),'thread completion');
      thread=current;
      output=lines.findLast(x=>x.type==='item.completed'&&x.item?.type==='agent_message')?.item?.text;
    } else if(cli==='pi'){
      const lines=frames(await call(['--mode','json','-p','--provider','fixture','--model',model.pi,
        '--session-id',id,...(turn===1?['--',message]:[])],label,19000,turn===2?message:''));
      const end=lines.findLast(x=>x.type==='agent_end');
      const reply=end?.messages?.findLast(m=>m.role==='assistant');
      expect(reply?.stopReason==='stop' && !end.willRetry,'end of turn');
      output=reply.content.find(c=>c.type==='text')?.text;
    } else if(cli==='copilot'){
      const args=[...(turn===1?['-p',message]:[]),'--model',model.copilot,'--session-id',id,'--silent','--allow-all-tools','--add-dir',cwd];
      output=await call(args,label,19000,turn===2?message:'');
    }
    checked(requests>=turn && output?.trim()===sessionText(),turn===1?'local response':'stdin follow-up');
  }
  checked(resumed,'conversation context');
}
let settled=false;
function finish(info){
  if(settled)return;
  settled=true;
  if(active)active.kill('SIGKILL');
  server.closeAllConnections();
  server.close();
  clearTimeout(deadline);
  process.stdout.write(JSON.stringify(info)+'\n',()=>process.exit(info.ok?0:1));
}
const deadline=setTimeout(()=>finish({ok:false,reason:phase+' timeout'}),49000);
(async()=>{
  const version=await availability();
  if (cli!=='opencode') {
    await new Promise((resolve,reject)=>server.once('error',reject).listen(0,'127.0.0.1',resolve));
    await exercise('http://127.0.0.1:'+server.address().port);
  }
  finish({ok:true,checks,version});
})().catch(e=>{
  finish({ok:false,reason:/^[\w .-]{1,95}$/.test(e.message)?e.message:phase});
});
