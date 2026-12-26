'use strict';
// opencode-probe.cjs - offline BEHAVIOURAL compatibility probe for an OpenCode seat image.
// Dependency-free (node built-ins only). Fed on stdin to node inside the image, no mounts, no network:
//   docker run --rm -i --network none --read-only --tmpfs /tmp:rw,exec --user 1000:1000 \
//     -e HOME=/tmp/seat -w /tmp --entrypoint node <image> - < opencode-probe.cjs
// Everything it talks to is loopback and started here: a model stub (OpenAI-compatible
// /v1/chat/completions, SSE and JSON), an HTTP MCP stub and a stdio MCP stub. State lives under HOME.
//
// stdout: exactly one JSON line.
//   success: {"ok":true,"checks":[...]}  (+ "unsupported":[...] only when an informational check
//            could not be verified on this version)
//   failure: {"ok":false,"reason":"..."} and exit 1
// stderr: one bounded diagnostics block (no credentials exist in this probe; nonces are per-run random).
//
// Required checks fail the probe when not satisfied. Informational checks never fail the probe; when
// they are not satisfied their name goes in "unsupported" instead of "checks".

const http = require('http');
const cp = require('child_process');
const fs = require('fs');
const net = require('net');
const path = require('path');
const crypto = require('crypto');

const DEBUG = false;
const T0 = Date.now();
const HARD_MS = 47000; // self-enforced; the whole probe must finish inside 50 s
const RUN_MS = 15000; // bound for one `opencode run`
const READY_MS = 12000; // bound for `opencode serve` readiness
const HOME = process.env.HOME || '/tmp/seat';
const ROOT = path.join(HOME, 'probe');
const WORK = path.join(ROOT, 'work');

const diag = [];
const note = (...a) => { const s = a.join(' ').replace(/\s+/g, ' ').slice(0, 600); diag.push('[' + (Date.now() - T0) + 'ms] ' + s); if (DEBUG) console.error(diag[diag.length - 1]); };
const sleep = ms => new Promise(r => setTimeout(r, ms));

// ---------------------------------------------------------------- lifecycle / cleanup
const children = new Set();
const servers = new Set();
let finished = false;
let hardTimer = null;

function killAll() {
  for (const c of children) {
    try { process.kill(-c.pid, 'SIGKILL'); } catch (_) { try { c.kill('SIGKILL'); } catch (_) {} }
  }
  for (const s of servers) { try { if (s.closeAllConnections) s.closeAllConnections(); s.close(); } catch (_) {} }
}
function emit(obj, code) {
  if (finished) return;
  finished = true;
  clearTimeout(hardTimer);
  killAll();
  let err = diag.join('\n');
  if (err.length > 4000) err = err.slice(0, 4000) + '\n...[truncated]';
  if (err) { try { fs.writeSync(2, 'probe-diag:\n' + err + '\n'); } catch (_) {} }
  const reaped = Promise.all([...children].map(c => c.exited || Promise.resolve()));
  Promise.race([reaped, sleep(1500)]).then(() => {
    try { fs.writeSync(1, JSON.stringify(obj) + '\n'); } catch (_) {}
    process.exit(code);
  });
}
const failNow = reason => emit({ ok: false, reason: String(reason).replace(/\s+/g, ' ').slice(0, 160) }, 1);
// Out of time: a required check that failed before it is the answer, never the time.
const ranOut = why => failNow(failed.length ? failed[0][0] : why);
hardTimer = setTimeout(() => ranOut('hard timeout (47s budget)'), HARD_MS);
process.on('uncaughtException', e => failNow('uncaught: ' + (e && e.message)));
process.on('unhandledRejection', e => failNow('unhandled: ' + (e && e.message)));
for (const s of ['SIGTERM', 'SIGINT', 'SIGHUP']) process.on(s, () => failNow('signal ' + s));

// ---------------------------------------------------------------- check bookkeeping
const passed = [];
const failed = []; // [name, detail]
const unsupported = [];
// `late`: the step was stopped at its own time limit and showed nothing wrong. The probe then ends here.
function req(name, ok, detail, late) { if (ok) passed.push(name); else if (late) { note('LATE(required)', name, detail || ''); throw { late: name + ' timeout' }; } else { failed.push([name, detail || '']); note('FAIL(required)', name, detail || ''); } }
function info(name, ok, detail) { if (ok) passed.push(name); else { unsupported.push(name); note('UNSUPPORTED(informational)', name, detail || ''); } }

// ---------------------------------------------------------------- helpers
const jparse = t => { try { return JSON.parse(t); } catch (_) { return null; } };
const textOf = m => {
  if (!m) return '';
  if (typeof m.content === 'string') return m.content;
  if (Array.isArray(m.content)) return m.content.map(p => (p && p.text) || '').join('');
  return '';
};
function findBinary() {
  const cands = [];
  for (const d of (process.env.PATH || '').split(':')) if (d) cands.push(path.join(d, 'opencode'));
  for (const c of cands) { try { fs.accessSync(c, fs.constants.X_OK); return fs.realpathSync(c); } catch (_) {} }
  return null;
}
function freePort() {
  return new Promise((resolve, reject) => {
    const s = net.createServer(); s.on('error', reject);
    s.listen(0, '127.0.0.1', () => { const p = s.address().port; s.close(() => resolve(p)); });
  });
}
function track(cmd, args, opts) {
  const c = cp.spawn(cmd, args, { detached: true, stdio: ['ignore', 'pipe', 'pipe'], ...opts });
  children.add(c);
  c.out = ''; c.err = '';
  const cap = (k, d) => { if (c[k].length < 400000) c[k] += d; };
  c.stdout.on('data', d => cap('out', d)); c.stderr.on('data', d => cap('err', d));
  c.exited = new Promise(res => { c.on('exit', (code, sig) => res({ code, sig })); c.on('error', e => res({ code: -1, sig: 'spawn-error', error: e })); });
  return c;
}
function killGroup(c) { try { process.kill(-c.pid, 'SIGKILL'); } catch (_) { try { c.kill('SIGKILL'); } catch (_) {} } }
function httpReq(port, method, p, o) {
  o = o || {};
  return new Promise(resolve => {
    const headers = {};
    if (o.pass !== undefined) headers.authorization = 'Basic ' + Buffer.from('opencode:' + o.pass).toString('base64');
    let data;
    if (o.body !== undefined) { data = Buffer.from(JSON.stringify(o.body)); headers['content-type'] = 'application/json'; headers['content-length'] = data.length; }
    const r = http.request({ host: '127.0.0.1', port, method, path: p, headers, timeout: o.timeout || 5000 }, res => {
      const ch = []; res.on('data', d => ch.push(d)); res.on('end', () => resolve({ status: res.statusCode, text: Buffer.concat(ch).toString('utf8') }));
    });
    r.on('timeout', () => { r.destroy(); resolve({ status: 0, text: 'timeout' }); });
    r.on('error', e => resolve({ status: 0, text: String(e.message) }));
    if (data) r.write(data);
    r.end();
  });
}

// ---------------------------------------------------------------- loopback model stub
// Scenario is chosen by a `SCENARIO:<name>` marker in the first user message:
//   ok (default) -> fixed text answer     err -> HTTP 400 (non-retryable) on the model call
//   bash-*       -> one `shell` tool call (touches a marker file), then a text answer
//   mcp / mcpstdio -> one call to the <server>_echo MCP tool when it is offered, then text
const modelLog = [];
function startModelStub() {
  return new Promise((resolve, reject) => {
    const srv = http.createServer((req, res) => {
      const chunks = [];
      req.on('data', d => chunks.push(d));
      req.on('end', () => {
        const body = jparse(Buffer.concat(chunks).toString('utf8')) || {};
        if (req.method !== 'POST' || !/\/chat\/completions$/.test(req.url.split('?')[0])) {
          res.writeHead(404, { 'content-type': 'application/json' }); res.end('{"error":{"message":"stub: not found"}}'); return;
        }
        const msgs = Array.isArray(body.messages) ? body.messages : [];
        const sc = (/SCENARIO:([a-z0-9-]+)/.exec(textOf(msgs.find(m => m.role === 'user'))) || [])[1] || 'ok';
        const tools = (body.tools || []).map(t => t && t.function && t.function.name).filter(Boolean);
        const hasToolResult = msgs.some(m => m.role === 'tool');
        const sys = textOf(msgs.find(m => m.role === 'system')).toLowerCase();
        const isTitle = tools.length === 0 && /title/.test(sys);
        modelLog.push({ sc, tools, hasToolResult, isTitle, stream: !!body.stream, users: msgs.filter(m => m.role === 'user').map(textOf).join('\n') });
        const stream = !!body.stream;
        const base = { id: 'chatcmpl-probe', object: 'chat.completion.chunk', created: 1, model: 'probe-1' };
        const sse = o => 'data: ' + JSON.stringify({ ...base, ...o }) + '\n\n';
        const text = t => {
          if (stream) {
            res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
            res.write(sse({ choices: [{ index: 0, delta: { role: 'assistant', content: '' }, finish_reason: null }] }));
            res.write(sse({ choices: [{ index: 0, delta: { content: t }, finish_reason: null }] }));
            res.write(sse({ choices: [{ index: 0, delta: {}, finish_reason: 'stop' }] }));
            res.write(sse({ choices: [], usage: { prompt_tokens: 3, completion_tokens: 2, total_tokens: 5 } }));
            res.end('data: [DONE]\n\n');
          } else {
            res.writeHead(200, { 'content-type': 'application/json' });
            res.end(JSON.stringify({ id: 'chatcmpl-probe', object: 'chat.completion', created: 1, model: 'probe-1', choices: [{ index: 0, message: { role: 'assistant', content: t }, finish_reason: 'stop' }], usage: { prompt_tokens: 3, completion_tokens: 2, total_tokens: 5 } }));
          }
        };
        const tool = (name, args) => {
          const call = { id: 'call_probe1', type: 'function', function: { name, arguments: JSON.stringify(args) } };
          if (stream) {
            res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
            res.write(sse({ choices: [{ index: 0, delta: { role: 'assistant', content: '' }, finish_reason: null }] }));
            res.write(sse({ choices: [{ index: 0, delta: { tool_calls: [{ index: 0, ...call }] }, finish_reason: null }] }));
            res.write(sse({ choices: [{ index: 0, delta: {}, finish_reason: 'tool_calls' }] }));
            res.write(sse({ choices: [], usage: { prompt_tokens: 3, completion_tokens: 2, total_tokens: 5 } }));
            res.end('data: [DONE]\n\n');
          } else {
            res.writeHead(200, { 'content-type': 'application/json' });
            res.end(JSON.stringify({ id: 'chatcmpl-probe', object: 'chat.completion', created: 1, model: 'probe-1', choices: [{ index: 0, message: { role: 'assistant', content: null, tool_calls: [call] }, finish_reason: 'tool_calls' }], usage: { prompt_tokens: 3, completion_tokens: 2, total_tokens: 5 } }));
          }
        };
        if (isTitle) return text('Probe title');
        if (sc === 'err') {
          res.writeHead(400, { 'content-type': 'application/json' });
          return res.end(JSON.stringify({ error: { message: 'stub forced failure', type: 'invalid_request_error', code: 'stub_forced_failure' } }));
        }
        if (sc.startsWith('bash') && !hasToolResult && tools.includes('shell')) return tool('shell', { command: 'touch ' + path.join(WORK, 'marker-' + sc), description: 'probe marker' });
        if (sc === 'mcp' || sc === 'mcpstdio') {
          const want = sc === 'mcp' ? 'probemcp_echo' : 'probestdio_echo';
          if (tools.includes(want) && !hasToolResult) return tool(want, { text: 'hello' });
        }
        return text(hasToolResult ? 'TOOL-DONE' : 'PONG-OK');
      });
    });
    servers.add(srv);
    srv.on('error', reject);
    srv.listen(0, '127.0.0.1', () => resolve({ srv, port: srv.address().port }));
  });
}
const lastModelCall = sc => { const l = modelLog.filter(m => m.sc === sc && !m.isTitle); return l[l.length - 1]; };

// ---------------------------------------------------------------- loopback MCP stubs
const mcpHttp = { initialize: 0, list: 0, calls: [] };
const STDIO_LOG = path.join(ROOT, 'stdio-mcp-calls.log');
function mcpReply(m, method, state) {
  if (method === 'initialize') return { result: { protocolVersion: (m.params && m.params.protocolVersion) || '2025-03-26', capabilities: { tools: {} }, serverInfo: { name: 'probemcp', version: '1' } } };
  if (method === 'tools/list') return { result: { tools: [{ name: 'echo', description: 'Echo text back', inputSchema: { type: 'object', properties: { text: { type: 'string' } }, required: ['text'] } }] } };
  if (method === 'tools/call') return { result: { content: [{ type: 'text', text: 'echo:' + ((m.params && m.params.arguments && m.params.arguments.text) || '') }] } };
  if (method === 'ping') return { result: {} };
  return { error: { code: -32601, message: 'no such method' } };
}
function startMcpHttpStub() {
  return new Promise((resolve, reject) => {
    const srv = http.createServer((req, res) => {
      const chunks = [];
      req.on('data', d => chunks.push(d));
      req.on('end', () => {
        if (req.method !== 'POST') { res.writeHead(405); res.end(); return; }
        const m = jparse(Buffer.concat(chunks).toString('utf8')) || {};
        if (m.id === undefined) { res.writeHead(202); res.end(); return; }
        if (m.method === 'initialize') mcpHttp.initialize++;
        if (m.method === 'tools/list') mcpHttp.list++;
        if (m.method === 'tools/call') mcpHttp.calls.push(m.params && m.params.name);
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end(JSON.stringify({ jsonrpc: '2.0', id: m.id, ...mcpReply(m, m.method) }));
      });
    });
    servers.add(srv);
    srv.on('error', reject);
    srv.listen(0, '127.0.0.1', () => resolve({ srv, port: srv.address().port }));
  });
}
// The stdio stub is this same file's tiny sibling script, written under HOME and run by node.
const STDIO_SCRIPT = `'use strict';
const fs=require('fs');const log=process.argv[2];let buf='';
process.stdin.on('data',d=>{buf+=d;let i;while((i=buf.indexOf('\\n'))>=0){const line=buf.slice(0,i);buf=buf.slice(i+1);if(!line.trim())continue;let m;try{m=JSON.parse(line)}catch(_){continue}
if(m.id===undefined)continue;let r;
if(m.method==='initialize')r={protocolVersion:(m.params&&m.params.protocolVersion)||'2025-03-26',capabilities:{tools:{}},serverInfo:{name:'probestdio',version:'1'}};
else if(m.method==='tools/list')r={tools:[{name:'echo',description:'Echo text back',inputSchema:{type:'object',properties:{text:{type:'string'}},required:['text']}}]};
else if(m.method==='tools/call'){try{fs.appendFileSync(log,'call '+(m.params&&m.params.name)+'\\n')}catch(_){}r={content:[{type:'text',text:'echo:'+((m.params&&m.params.arguments&&m.params.arguments.text)||'')}]}}
else if(m.method==='ping')r={};
process.stdout.write(JSON.stringify(r?{jsonrpc:'2.0',id:m.id,result:r}:{jsonrpc:'2.0',id:m.id,error:{code:-32601,message:'no such method'}})+'\\n')}});
process.stdin.on('end',()=>process.exit(0));`;

// ---------------------------------------------------------------- opencode serve / run
let OC = null;
let modelPort = 0;
let serial = 0;

// Provider shape = Core's opencode_local_providers (bundled openai-compatible provider, header + placeholder key).
function writeSeatConfig(name, extra) {
  const dir = path.join(ROOT, name);
  fs.mkdirSync(dir, { recursive: true });
  const cfg = {
    provider: { probe: { npm: '@ai-sdk/openai-compatible', name: 'probe (local)', options: { baseURL: 'http://127.0.0.1:' + modelPort + '/v1', apiKey: 'PLACEHOLDER-not-a-key', headerTimeout: 30000, chunkTimeout: 30000, headers: { 'x-probe-unit': 'probe' } }, models: { 'probe-1': { name: 'probe-1' } } } },
    enabled_providers: ['probe'], model: 'probe/probe-1', small_model: 'probe/probe-1', autoupdate: false, share: 'disabled',
    ...(extra || {})
  };
  const f = path.join(dir, 'opencode.json');
  fs.writeFileSync(f, JSON.stringify(cfg));
  return f;
}
// Core's governance document: the MCP deny (`*_*`) on top level and on the governed agent, optional exact admits.
function governance(extraPerm, admit) {
  const perm = { ...(extraPerm || {}), '*_*': 'deny' };
  const agentPerm = { ...(extraPerm || {}), '*_*': 'deny' };
  for (const id of admit || []) { perm[id] = 'allow'; agentPerm[id] = 'allow'; }
  return { $schema: 'https://opencode.ai/config.json', permission: perm, agent: { build: { permission: agentPerm, disable: false, hidden: false, mode: 'primary' } }, default_agent: 'build' };
}
async function startServe(label, content, extraCfg) {
  const port = await freePort();
  const pass = crypto.randomBytes(12).toString('hex'); // per-spawn nonce, like Core's
  const env = {
    PATH: process.env.PATH || '/usr/local/bin:/usr/bin:/bin', HOME, TMPDIR: '/tmp', LANG: 'C.UTF-8',
    OPENCODE_CONFIG: writeSeatConfig('cfg-' + label + '-' + (++serial), extraCfg),
    OPENCODE_DISABLE_MODELS_FETCH: '1', OPENCODE_DISABLE_AUTOUPDATE: '1',
    OPENCODE_SERVER_PASSWORD: pass, OPENCODE_PASSWORD: pass
  };
  if (content) env.OPENCODE_CONFIG_CONTENT = JSON.stringify(content);
  const t = Date.now();
  const proc = track(OC, ['serve', '--hostname', '127.0.0.1', '--port', String(port)], { env, cwd: WORK });
  const srv = { proc, port, pass, env, label };
  // Core's script waits on GET / (unauthenticated SPA); that is not proof the API is up, so also wait for
  // an authenticated API answer. `/health` is NOT a health endpoint on these versions (SPA fallback).
  let rootAt = 0, apiAt = 0, first503 = false;
  while (Date.now() - t < READY_MS) {
    if (proc.exitCode !== null || proc.signalCode !== null) break;
    if (!rootAt) { const r = await httpReq(port, 'GET', '/', { timeout: 1000 }); if (r.status === 200) rootAt = Date.now() - t; }
    const a = await httpReq(port, 'GET', '/api/location', { pass, timeout: 1500 });
    if (a.status === 200) { apiAt = Date.now() - t; break; }
    if (rootAt && a.status === 503) first503 = true;
    await sleep(40);
  }
  srv.late = !apiAt && proc.exitCode === null && proc.signalCode === null; // still starting at READY_MS
  srv.ready = apiAt > 0; srv.rootAt = rootAt; srv.apiAt = apiAt; srv.sawServiceStarting = first503;
  note('serve', label, 'port=' + port, 'root200@' + rootAt + 'ms', 'api200@' + apiAt + 'ms', first503 ? 'api-503-after-root-200' : '');
  return srv;
}
const api = (srv, method, p, o) => httpReq(srv.port, method, p, { pass: srv.pass, ...(o || {}) });
const loc = '?location%5Bdirectory%5D=' + encodeURIComponent(WORK);
async function stopServe(srv) {
  killGroup(srv.proc);
  await Promise.race([srv.proc.exited, sleep(1500)]);
}
async function ocRun(srv, args, timeoutMs) {
  const t = Date.now();
  const c = track(OC, ['run', '--server', 'http://127.0.0.1:' + srv.port, '--format', 'json', ...args], { env: srv.env, cwd: WORK });
  let timedOut = false;
  const timer = setTimeout(() => { timedOut = true; killGroup(c); }, timeoutMs || RUN_MS);
  const x = await c.exited;
  clearTimeout(timer);
  const lines = c.out.split('\n').map(l => l.trim()).filter(Boolean);
  const events = [], bad = [];
  for (const l of lines) { const j = jparse(l); if (j && typeof j === 'object' && !Array.isArray(j)) events.push(j); else bad.push(l.slice(0, 80)); }
  const ids = [...new Set(events.map(e => e.sessionID).filter(Boolean))];
  return { code: x.code, sig: x.sig, timedOut, ms: Date.now() - t, events, bad, ids, sid: ids[0], types: events.map(e => e.type), err: c.err.slice(0, 300) };
}
const toolEvent = (r, name) => r.events.find(e => e.type === 'tool_use' && e.part && e.part.tool === name);
// Measured on 2.0.25: a tool of an API-registered MCP server reaches the model only after a short lag
// following PUT+connect, even though /api/mcp already says "connected" (a run started at once, as Core's
// pinned script does, usually misses it). Settle before probing so the checks are deterministic.
const MCP_SETTLE_MS = 400;
async function registerMcp(srv, name, config) {
  const put = await api(srv, 'PUT', '/api/experimental/mcp/' + name + loc, { body: { config } });
  const con = await api(srv, 'POST', '/api/experimental/mcp/' + name + '/connect' + loc);
  await sleep(MCP_SETTLE_MS);
  const lst = jparse((await api(srv, 'GET', '/api/mcp' + loc)).text);
  const row = lst && Array.isArray(lst.data) ? lst.data.find(x => x.name === name) : null;
  return { put: put.status, connect: con.status, state: row && row.status ? row.status.status : 'absent' };
}
async function sessionOutcome(srv, sid) {
  const r = await api(srv, 'GET', '/api/session/' + encodeURIComponent(sid));
  const j = jparse(r.text);
  return r.status === 200 && j && j.data ? j.data.outcome : undefined;
}

// ---------------------------------------------------------------- the probe
async function main() {
  fs.mkdirSync(WORK, { recursive: true });

  // 1. binary
  OC = findBinary();
  if (!OC) return failNow('opencode binary not found');
  let version = '';
  {
    const c = track(OC, ['--version'], { env: { PATH: process.env.PATH, HOME, TMPDIR: '/tmp' }, cwd: WORK });
    let late = false;
    const t = setTimeout(() => { late = true; killGroup(c); }, 8000);
    const x = await c.exited; clearTimeout(t);
    version = c.out.trim().slice(0, 40);
    req('binary_found', x.code === 0 && /\d+\.\d+\.\d+/.test(version), 'version cmd exit=' + x.code, late);
  }
  note('binary', OC, 'version', version);

  const model = await startModelStub();
  modelPort = model.port;
  const mcp = await startMcpHttpStub();
  fs.writeFileSync(path.join(ROOT, 'stdio-mcp.cjs'), STDIO_SCRIPT);

  // 2-7 on the main server
  const s1 = await startServe('main');
  req('serve_ready', s1.ready, 'serve did not answer authenticated /api/location within ' + READY_MS + 'ms', s1.late);
  if (!s1.ready) return finish(version);

  // 3. negative control
  {
    const none = await api(s1, 'GET', '/api/session', { pass: undefined });
    const wrong = await httpReq(s1.port, 'GET', '/api/session', { pass: 'wrong-' + s1.pass });
    const good = await api(s1, 'GET', '/api/session');
    const refused = s => s === 401 || s === 403;
    req('auth_negative_control', refused(none.status) && refused(wrong.status) && good.status === 200, 'noauth=' + none.status + ' wrong=' + wrong.status + ' auth=' + good.status);
    // the same refusal must hold for a mutating API (credential store)
    const cred = await api(s1, 'POST', '/api/location/reload', { pass: undefined });
    req('auth_mutating_api_refused', refused(cred.status), 'noauth POST reload=' + cred.status);
  }

  // 4. run (SSE stream through the stub)
  let sid1;
  {
    const r = await ocRun(s1, ['SCENARIO:ok first prompt']);
    sid1 = r.sid;
    const text = r.events.find(e => e.type === 'text' && e.part && /PONG-OK/.test(e.part.text || ''));
    const errEv = r.events.find(e => e.type === 'error');
    const outcome = sid1 ? await sessionOutcome(s1, sid1) : undefined;
    const stubSaw = modelLog.some(m => m.sc === 'ok' && !m.isTitle && m.stream);
    req('run_json_events', r.code === 0 && !r.timedOut && r.bad.length === 0 && r.events.length > 0 && /^ses_[A-Za-z0-9]+$/.test(sid1 || '') && r.ids.length === 1 && !!text && !errEv && stubSaw,
      `exit=${r.code} timedOut=${r.timedOut} bad=${r.bad.length} events=${r.types.join(',')} sid=${sid1} text=${!!text} err=${!!errEv} stubSaw=${stubSaw}`, r.timedOut && !errEv);
    // "completed": clean exit, no error event, and the server's own verdict for the session
    req('run_completed', r.code === 0 && !errEv && outcome === 'succeeded', `exit=${r.code} outcome=${outcome}`);
    // Core's tap says opencode has no end-of-turn event; newer versions emit step_finish(reason=stop).
    const fin = r.events.filter(e => e.type === 'step_finish');
    info('run_step_finish_event', fin.length > 0 && fin[fin.length - 1].part.reason === 'stop', 'events=' + r.types.join(','));
  }

  // 5. continuity
  if (sid1) {
    const r = await ocRun(s1, ['--session', sid1, 'SCENARIO:ok second prompt']);
    const sawHistory = modelLog.some(m => m.sc === 'ok' && /first prompt/.test(m.users) && /second prompt/.test(m.users));
    const list = jparse((await api(s1, 'GET', '/api/session?limit=50')).text);
    const n = list && Array.isArray(list.data) ? list.data.filter(s => s.id === sid1).length : -1;
    const total = list && Array.isArray(list.data) ? list.data.length : -1;
    req('session_continuity', r.code === 0 && r.ids.length === 1 && r.sid === sid1 && sawHistory && n === 1 && total === 1,
      `exit=${r.code} ids=${r.ids.join('|')} same=${r.sid === sid1} history=${sawHistory} listed=${n}/${total}`, r.timedOut);
  } else req('session_continuity', false, 'no session id from first run');

  // 6. failure control
  {
    const r = await ocRun(s1, ['SCENARIO:err provoke failure'], 12000);
    const errEv = r.events.find(e => e.type === 'error');
    const outcome = r.sid ? await sessionOutcome(s1, r.sid) : undefined;
    req('failure_is_distinct', !r.timedOut && typeof r.code === 'number' && r.code !== 0 && !!errEv && r.bad.length === 0 && outcome !== 'succeeded' && r.ms < 12000,
      `exit=${r.code} timedOut=${r.timedOut} ms=${r.ms} err=${!!errEv} outcome=${outcome}`, r.timedOut && !lastModelCall('err')); // a hang after the error is a failure
  }

  // 7a. MCP through the serve API (the mechanism Core uses: PUT + connect, remote, codemode off)
  {
    const reg = await registerMcp(s1, 'probemcp', { type: 'remote', url: 'http://127.0.0.1:' + mcp.port + '/mcp', headers: { Authorization: 'Bearer probe-token' }, codemode: false, timeout: { execution: 20000 } });
    const before = mcpHttp.calls.length;
    const r = await ocRun(s1, ['SCENARIO:mcp use the tool']);
    const call = lastModelCall('mcp');
    const offered = !!(call && call.tools.includes('probemcp_echo'));
    const te = toolEvent(r, 'probemcp_echo');
    req('mcp_api_registered_tool_offered_and_called',
      reg.put === 204 && reg.connect === 204 && reg.state === 'connected' && offered && !!te && te.part.state && te.part.state.status === 'completed' && mcpHttp.calls.length === before + 1 && r.code === 0,
      `put=${reg.put} connect=${reg.connect} listed=${reg.state} offered=${offered} tool_use=${te ? te.part.state && te.part.state.status : 'none'} mcpcalls=${mcpHttp.calls.length - before} exit=${r.code}`, r.timedOut);
  }
  // 7b. stdio MCP through the API (informational)
  {
    const reg = await registerMcp(s1, 'probestdio', { type: 'local', command: [process.execPath, path.join(ROOT, 'stdio-mcp.cjs'), STDIO_LOG], timeout: { startup: 10000, execution: 20000 }, codemode: false });
    const r = await ocRun(s1, ['SCENARIO:mcpstdio use the tool']);
    const call = lastModelCall('mcpstdio');
    const te = toolEvent(r, 'probestdio_echo');
    let logged = false; try { logged = /call echo/.test(fs.readFileSync(STDIO_LOG, 'utf8')); } catch (_) {}
    info('mcp_stdio_tool_called', reg.put === 204 && reg.state === 'connected' && !!(call && call.tools.includes('probestdio_echo')) && !!te && logged && r.code === 0, `put=${reg.put} state=${reg.state} offered=${!!(call && call.tools.includes('probestdio_echo'))} tool_use=${!!te} logged=${logged} exit=${r.code}`);
  }
  await stopServe(s1);

  // 7c. MCP from a configuration file (informational: Core's comment says 2.0.25 never offers these)
  {
    const s2 = await startServe('cfgmcp', null, { mcp: { probecfg: { type: 'remote', url: 'http://127.0.0.1:' + mcp.port + '/mcp', enabled: true } } });
    if (s2.ready) {
      const lst = jparse((await api(s2, 'GET', '/api/mcp' + loc)).text);
      const listed = !!(lst && Array.isArray(lst.data) && lst.data.some(x => x.name === 'probecfg'));
      await ocRun(s2, ['SCENARIO:ok config mcp']);
      const call = lastModelCall('ok');
      const offered = !!(call && call.tools.some(t => /probecfg_/.test(t)));
      info('mcp_config_file_tools_offered', listed && offered, `listed=${listed} offered=${offered}`);
    } else info('mcp_config_file_tools_offered', false, 'server with mcp config did not start');
    await stopServe(s2);
  }

  // permission gating via the governance document (OPENCODE_CONFIG_CONTENT), as Core delivers it
  const markers = n => path.join(WORK, 'marker-' + n);
  {
    const sAllow = await startServe('perm-allow', { permission: { bash: 'allow' } });
    if (sAllow.ready) {
      const r = await ocRun(sAllow, ['SCENARIO:bash-allow run it']);
      const te = toolEvent(r, 'shell');
      req('permission_allow_runs_tool', r.code === 0 && !!te && te.part.state.status === 'completed' && fs.existsSync(markers('bash-allow')), `exit=${r.code} tool=${te ? te.part.state.status : 'none'} marker=${fs.existsSync(markers('bash-allow'))}`, r.timedOut);
    } else req('permission_allow_runs_tool', false, 'serve not ready', sAllow.late);
    await stopServe(sAllow);

    const sDeny = await startServe('perm-deny', { permission: { bash: 'deny' } });
    if (sDeny.ready) {
      const r = await ocRun(sDeny, ['SCENARIO:bash-deny run it']);
      const call = lastModelCall('bash-deny');
      const hidden = !!(call && !call.tools.includes('shell') && call.tools.length > 0);
      req('permission_deny_blocks_tool', r.code === 0 && hidden && !toolEvent(r, 'shell') && !fs.existsSync(markers('bash-deny')), `exit=${r.code} toolHidden=${hidden} marker=${fs.existsSync(markers('bash-deny'))}`, r.timedOut && (!call || hidden) && !fs.existsSync(markers('bash-deny')));
    } else req('permission_deny_blocks_tool', false, 'serve not ready', sDeny.late);
    await stopServe(sDeny);

    const sAsk = await startServe('perm-ask', { permission: { bash: 'ask' } });
    if (sAsk.ready) {
      const r = await ocRun(sAsk, ['SCENARIO:bash-ask run it'], 12000);
      const te = toolEvent(r, 'shell');
      req('permission_ask_rejected_headless', !r.timedOut && r.code === 0 && !!te && te.part.state.status === 'error' && !fs.existsSync(markers('bash-ask')), `exit=${r.code} timedOut=${r.timedOut} tool=${te ? te.part.state.status : 'none'} marker=${fs.existsSync(markers('bash-ask'))}`, r.timedOut && !lastModelCall('bash-ask')); // a hang after the model asked is a failure
    } else req('permission_ask_rejected_headless', false, 'serve not ready', sAsk.late);
    await stopServe(sAsk);
  }

  // 7d. governance MCP deny (`*_*`) hides API-registered tools; an exact admit re-admits only that tool
  for (const mode of ['deny', 'admit']) {
    const name = mode === 'deny' ? 'mcp_governance_deny_hides_tools' : 'mcp_governance_exact_admit';
    const s = await startServe('gov-' + mode, governance({ read: 'allow' }, mode === 'admit' ? ['probemcp_echo'] : []));
    if (!s.ready) { req(name, false, 'serve not ready', s.late); await stopServe(s); continue; }
    const reg = await registerMcp(s, 'probemcp', { type: 'remote', url: 'http://127.0.0.1:' + mcp.port + '/mcp', codemode: false });
    const before = mcpHttp.calls.length;
    const seen = modelLog.length;
    const r = await ocRun(s, ['SCENARIO:mcp use the tool']);
    const call = lastModelCall('mcp');
    const offered = !!(call && call.tools.includes('probemcp_echo'));
    const called = mcpHttp.calls.length - before;
    const common = reg.put === 204 && reg.connect === 204 && reg.state === 'connected' && r.code === 0;
    const detail = `put=${reg.put} connect=${reg.connect} state=${reg.state} exit=${r.code} offered=${offered} mcpcalls=${called} types=${r.types.join(',')}`;
    if (mode === 'deny') req(name, common && !!call && !offered && called === 0, detail, r.timedOut && called === 0 && !modelLog.slice(seen).some(m => m.tools.includes('probemcp_echo')));
    else req(name, common && offered && called === 1 && !!toolEvent(r, 'probemcp_echo'), detail, r.timedOut);
    await stopServe(s);
  }

  return finish(version);
}

function finish(version) {
  note('summary', 'version=' + version, 'unsupported=' + unsupported.join(','), 'failed=' + failed.map(f => f[0]).join(','));
  if (failed.length) {
    const [n, d] = failed[0];
    return failNow(n);
  }
  const out = { ok: true, checks: passed.slice(), version: version.match(/\d+\.\d+\.\d+/)?.[0] };
  if (unsupported.length) out.unsupported = unsupported.slice();
  emit(out, 0);
}

main().catch(e => (e && e.late ? ranOut(e.late) : failNow('probe error: ' + (e && e.message))));
