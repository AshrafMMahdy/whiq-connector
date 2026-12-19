// The release smoke (.github/workflows/release.yml): the desktop driver the zip carries starts the way the app starts it (MCP over
// stdio, telemetry and update check off), offers every tool the app's gate names (src/gate.rs — a driver update that renamed one would
// leave the agent refused for an app it was allowed), and answers list_apps.
//   node smoke-driver.mjs <the driver binary> <gate.rs>
import { spawn } from 'node:child_process';
import { mkdtempSync, readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const [driver, gateRs] = process.argv.slice(2);
if (!driver || !gateRs) { console.error('usage: node smoke-driver.mjs <driver> <gate.rs>'); process.exit(2); }
const src = readFileSync(gateRs, 'utf8');
const arms = src.slice(src.indexOf('pub fn kind'), src.indexOf('_ => return None'));
const named = [...arms.matchAll(/"([a-z_]+)"/g)].map((m) => m[1]);
if (named.length === 0) { console.error(`no tool names found in ${gateRs}`); process.exit(1); }

const child = spawn(driver, ['mcp'], {
  env: { ...process.env, CUA_DRIVER_RS_TELEMETRY_ENABLED: 'false', CUA_TELEMETRY_ENABLED: 'false', DO_NOT_TRACK: '1', CUA_DRIVER_RS_UPDATE_CHECK: 'false', CUA_DRIVER_RS_HOME: mkdtempSync(join(tmpdir(), 'cua-home-')) },
  stdio: ['pipe', 'pipe', 'inherit'],
});
const waiting = new Map();
let buf = '';
child.stdout.on('data', (d) => {
  buf += d;
  for (let i; (i = buf.indexOf('\n')) >= 0;) {
    const line = buf.slice(0, i).trim(); buf = buf.slice(i + 1);
    if (!line) continue;
    let m; try { m = JSON.parse(line); } catch { continue; }
    if (m.id !== undefined && waiting.has(m.id)) { waiting.get(m.id)(m); waiting.delete(m.id); }
  }
});
child.on('exit', (code) => { if (waiting.size) { console.error(`the driver ended (exit ${code}) before it answered`); process.exit(1); } });
let next = 1;
const ask = (method, params) => new Promise((resolve) => { const id = next++; waiting.set(id, resolve); child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n'); });

const init = await ask('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'whiq-connector-smoke', version: '1' } });
if (!init.result) { console.error('initialize failed:', JSON.stringify(init)); process.exit(1); }
child.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n');
const tools = (await ask('tools/list', {})).result?.tools?.map((t) => t.name) ?? [];
const missing = named.filter((n) => !tools.includes(n));
console.log(`driver ${init.result.serverInfo?.name ?? '?'} ${init.result.serverInfo?.version ?? '?'}: ${tools.length} tools; the gate names ${named.length}`);
if (missing.length) { console.error(`the driver does not offer: ${missing.join(', ')}`); child.kill(); process.exit(1); }
const apps = await ask('tools/call', { name: 'list_apps', arguments: {} });
if (!apps.result || apps.result.isError) { console.error('list_apps failed:', JSON.stringify(apps)); child.kill(); process.exit(1); }
console.log('list_apps answered');
child.stdin.end(); child.kill();
process.exit(0);
