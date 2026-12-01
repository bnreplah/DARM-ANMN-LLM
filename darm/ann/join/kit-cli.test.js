import { test } from 'node:test';
import assert from 'node:assert/strict';
import { chmodSync, existsSync, mkdtempSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { main } from './kit-cli.mjs';

const hex = (c) => c.repeat(64);
const info = { chain: 'darm-demo', genesis: hex('a'), genesis_validators: [{ node: hex('b') }, { node: hex('c') }], activations: {}, height: 4 };
const tmp = () => mkdtempSync(join(tmpdir(), 'kitcli-'));

/** A fake internet: site config plus per-archive /v1/info answers. */
function fakeNet({ config, archives = {} }) {
  const seen = [];
  const fetchFn = async (url, opts = {}) => {
    seen.push({ url, auth: opts.headers?.authorization });
    const u = new URL(url);
    if (u.pathname.endsWith('/config.json')) return config === undefined ? { ok: false, status: 404 } : { ok: true, status: 200, text: async () => JSON.stringify(config) };
    const answer = archives[u.origin];
    if (answer === 'down') throw new TypeError('network');
    if (answer === 401) return { ok: false, status: 401 };
    return answer ? { ok: true, status: 200, json: async () => answer } : { ok: false, status: 404 };
  };
  return { fetchFn, seen };
}
const quiet = () => {};

test('--site finds the archive from the site config and writes a kit', async () => {
  const out = tmp();
  const net = fakeNet({ config: { nodes: ['https://down.example', 'https://up.example'] }, archives: { 'https://down.example': 'down', 'https://up.example': info } });
  const result = await main(['--site', 'https://you.github.io/DARM-ANMN-LLM', '--out', out, '--profile', 'light'], { fetchFn: net.fetchFn, log: quiet });
  assert.equal(result.archive, 'https://up.example');
  assert.equal(net.seen[0].url, 'https://you.github.io/DARM-ANMN-LLM/config.json');
  const env = readFileSync(join(out, 'darm-join.env'), 'utf8');
  assert.match(env, /DARM_CHAIN_NAME='darm-demo'/);
  assert.match(env, /DARM_POOL_SHARE_PCT=25/);
  assert.ok(!/^export DARM_ARCHIVE_/m.test(env), 'no archive mirror settings in a joiner kit');
  assert.equal(statSync(join(out, 'darm-join.env')).mode & 0o777, 0o600);
  assert.equal(statSync(join(out, 'join.sh')).mode & 0o111, 0o111);
});

test('a site that lists no archive says what the operator must set, and writes nothing', async () => {
  const out = join(tmp(), 'kit');
  const net = fakeNet({ config: { nodes: [] } });
  await assert.rejects(() => main(['--site', 'https://s.example', '--out', out], { fetchFn: net.fetchFn, log: quiet }), /DARM_MONITOR_NODES/);
  await assert.rejects(() => main(['--site', 'https://s.example', '--out', out], { fetchFn: fakeNet({}).fetchFn, log: quiet }), /config\.json answered 404/);
  assert.ok(!existsSync(out));
});

test('a hostile archive answer is rejected before any file is written', async () => {
  const out = join(tmp(), 'kit');
  const bad = { ...info, genesis_validators: [{ node: "'; rm -rf ~; '" }] };
  const net = fakeNet({ archives: { 'https://evil.example': bad } });
  await assert.rejects(() => main(['--archive', 'https://evil.example', '--out', out], { fetchFn: net.fetchFn, log: quiet }), (e) => e.failures?.length === 1);
  assert.ok(!existsSync(out));
});

test('a read token comes from a private file and goes only to the named archive', async () => {
  const dir = tmp();
  const tokenFile = join(dir, 'read.token');
  writeFileSync(tokenFile, 'sekrit-token\n');
  chmodSync(tokenFile, 0o644);
  const net = fakeNet({ archives: { 'https://mine.example': info } });
  await assert.rejects(() => main(['--archive', 'https://mine.example', '--out', join(dir, 'k'), '--read-token-file', tokenFile], { fetchFn: net.fetchFn, log: quiet }), /readable by other users/);
  chmodSync(tokenFile, 0o600);
  await main(['--archive', 'https://mine.example', '--out', join(dir, 'k'), '--read-token-file', tokenFile], { fetchFn: net.fetchFn, log: quiet });
  assert.equal(net.seen.at(-1).auth, 'Bearer sekrit-token');
  // Through a site, the token is never sent anywhere (the site is not the user's archive).
  const site = fakeNet({ config: { nodes: ['https://pivot.example'] }, archives: { 'https://pivot.example': info } });
  await main(['--site', 'https://s.example', '--out', join(dir, 'k2')], { fetchFn: site.fetchFn, log: quiet });
  assert.ok(site.seen.every((s) => s.auth === undefined));
  // The token must not leak into the generated files.
  assert.ok(!readFileSync(join(dir, 'k', 'darm-join.env'), 'utf8').includes('sekrit-token'));
});

test('argument and URL mistakes are explained, not guessed at', async () => {
  const net = fakeNet({});
  const run = (args) => main(args, { fetchFn: net.fetchFn, log: quiet });
  await assert.rejects(() => run(['--out', 'x']), /exactly one of --site or --archive/);
  await assert.rejects(() => run(['--site', 'https://a', '--archive', 'https://b', '--out', 'x']), /exactly one/);
  await assert.rejects(() => run(['--site', 'https://a.example']), /--out is required/);
  await assert.rejects(() => run(['--bogus', '1']), /unknown option/);
  await assert.rejects(() => run(['--site', '--out', 'x']), /needs a value/);
  await assert.rejects(() => run(['--site', 'http://plain.example', '--out', 'x']), /https/);
  await assert.rejects(() => run(['--archive', 'https://a.example', '--out', 'x', '--profile', 'huge']), /--profile must be one of/);
  await assert.rejects(() => run(['--archive', 'https://a.example', '--out', 'x', '--form-factor', 'toaster']), /Unknown device type/);
});
