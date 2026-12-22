import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import https from 'node:https';
import { existsSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { bundle, init, issue } from '../ca/ca-cli.mjs';
import { main } from './kit-cli.mjs';
import { acceptRoot, normalizePin, sitePath, trustedFetch } from './trust.js';

const tmp = () => mkdtempSync(join(tmpdir(), 'darm-trust-'));
const hex = (c) => c.repeat(64);
const info = { chain: 'darm-private', genesis: hex('a'), genesis_validators: [{ node: hex('b') }], activations: {}, height: 0 };
const quiet = () => {};

let rootPem;
let sha256;
let otherRootPem;
let server;
let archive;

async function makeCa() {
  const work = tmp();
  await init({ dir: join(work, 'ca'), 'permit-ip': '127.0.0.0/8' });
  const pub = join(work, 'pub');
  const meta = await bundle({ dir: join(work, 'ca'), out: pub });
  return { work, dir: join(work, 'ca'), root: readFileSync(join(pub, 'root.pem'), 'utf8'), sha256: meta.sha256 };
}

before(async () => {
  const ca = await makeCa();
  rootPem = ca.root;
  sha256 = ca.sha256;
  otherRootPem = (await makeCa()).root;
  const leaf = await issue({ dir: ca.dir, out: join(ca.work, 'leaf'), ip: '127.0.0.1' });
  server = https.createServer({ key: readFileSync(leaf.key), cert: readFileSync(leaf.cert) }, (req, res) => {
    res.setHeader('content-type', 'application/json');
    if (req.url === '/v1/info') return res.end(JSON.stringify(info));
    res.statusCode = 404;
    res.end('{}');
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  archive = `https://127.0.0.1:${server.address().port}`;
});
after(() => server.close());

test('acceptRoot returns the fingerprint and enforces every pin', () => {
  const ok = acceptRoot(rootPem, { siteSha256: sha256, pin: sha256.toUpperCase().match(/../g).join(':') });
  assert.equal(ok.sha256, sha256);
  assert.equal(ok.pinned, true);
  assert.equal(acceptRoot(rootPem).pinned, false);
  assert.throws(() => acceptRoot(rootPem, { pin: 'f'.repeat(64) }), /does not match the fingerprint you pinned/);
  assert.throws(() => acceptRoot(rootPem, { siteSha256: 'f'.repeat(64) }), /does not match the fingerprint the site pins/);
  assert.throws(() => normalizePin('abc'), /64 hex/);
});

test('acceptRoot refuses key material, bundles and expired roots', () => {
  assert.throws(() => acceptRoot(`${rootPem}\n-----BEGIN PRIVATE KEY-----\nx\n-----END PRIVATE KEY-----`), /private key/);
  assert.throws(() => acceptRoot(`${rootPem}\n${otherRootPem}`), /exactly one/);
  assert.throws(() => acceptRoot('hello'), /exactly one/);
  assert.throws(() => acceptRoot(rootPem, { now: Date.now() + 10 * 365 * 864e5 }), /expired/);
});

test('sitePath keeps CA paths on the site', () => {
  assert.equal(sitePath('ca/root.pem'), 'ca/root.pem');
  for (const bad of ['../x', '/etc/passwd', 'https://evil.example/x', 'a/../../b', '', 7, 'a b']) assert.throws(() => sitePath(bad), /unusable CA path/, String(bad));
});

test('trustedFetch verifies the archive against the private root only', async () => {
  const res = await trustedFetch(rootPem)(`${archive}/v1/info`, {});
  assert.equal(res.status, 200);
  assert.equal((await res.json()).chain, 'darm-private');
  await assert.rejects(() => trustedFetch(otherRootPem)(`${archive}/v1/info`, {}), /self-signed|unable to verify|certificate/i, 'a different root does not vouch');
  await assert.rejects(() => fetch(`${archive}/v1/info`), /fetch failed/, 'without the root, the archive is untrusted');
});

function fakeSite(config, files = {}) {
  return async (url) => {
    const path = new URL(url).pathname;
    if (path.endsWith('/config.json')) return { ok: true, status: 200, text: async () => JSON.stringify(config) };
    const body = files[path];
    return body === undefined ? { ok: false, status: 404, text: async () => '' } : { ok: true, status: 200, text: async () => body };
  };
}
const site = 'https://you.github.io/DARM-ANMN-LLM';
const caConfig = () => ({ nodes: [archive], onchain: [], ca: { root: 'ca/root.pem', crl: null, sha256 } });

test('--site fetches the root from the site, pins it, and writes it into the kit', async () => {
  const out = tmp();
  const fetchFn = fakeSite(caConfig(), { '/DARM-ANMN-LLM/ca/root.pem': rootPem });
  const result = await main(['--site', site, '--ca-sha256', sha256, '--out', out], { fetchFn, log: quiet });
  assert.equal(result.archive, archive);
  assert.equal(readFileSync(join(out, 'darm-ca.pem'), 'utf8'), rootPem.trim() + '\n');
  assert.match(readFileSync(join(out, 'join.sh'), 'utf8'), /export DARM_ARCHIVE_CA_FILE="\$here\/darm-ca.pem"/);
  assert.match(readFileSync(join(out, 'darm-join.env'), 'utf8'), /private CA/);
  assert.doesNotMatch(readFileSync(join(out, 'darm-ca.pem'), 'utf8'), /PRIVATE/);
});

test('a site that serves a different root than it pins is refused and nothing is written', async () => {
  const out = join(tmp(), 'kit');
  const fetchFn = fakeSite(caConfig(), { '/DARM-ANMN-LLM/ca/root.pem': otherRootPem });
  await assert.rejects(() => main(['--site', site, '--out', out], { fetchFn, log: quiet }), /does not match the fingerprint the site pins/);
  assert.equal(existsSync(out), false);
});

test('an operator-pinned fingerprint beats a site that was tampered with consistently', async () => {
  const out = join(tmp(), 'kit');
  const other = acceptRoot(otherRootPem).sha256;
  const config = { nodes: [archive], onchain: [], ca: { root: 'ca/root.pem', crl: null, sha256: other } };
  const fetchFn = fakeSite(config, { '/DARM-ANMN-LLM/ca/root.pem': otherRootPem });
  await assert.rejects(() => main(['--site', site, '--ca-sha256', sha256, '--out', out], { fetchFn, log: quiet }), /does not match the fingerprint you pinned/);
});

test('a CA path that leaves the site is refused', async () => {
  const config = { nodes: [archive], onchain: [], ca: { root: '../../etc/passwd', crl: null, sha256 } };
  await assert.rejects(() => main(['--site', site, '--out', join(tmp(), 'kit')], { fetchFn: fakeSite(config), log: quiet }), /unusable CA path/);
});

test('without the root the private archive cannot be reached', async () => {
  const config = { nodes: [archive], onchain: [] };
  await assert.rejects(() => main(['--site', site, '--out', join(tmp(), 'kit')], { fetchFn: fakeSite(config), log: quiet }), /no archive answered/);
});

test('--archive with --ca-file works with no site at all (air-gapped)', async () => {
  const work = tmp();
  const file = join(work, 'root.pem');
  writeFileSync(file, rootPem);
  const out = join(work, 'kit');
  const result = await main(['--archive', archive, '--ca-file', file, '--ca-sha256', sha256, '--out', out], { fetchFn: async () => { throw new Error('no network'); }, log: quiet });
  assert.equal(result.network.chain, 'darm-private');
  assert.ok(existsSync(join(out, 'darm-ca.pem')));
  await assert.rejects(() => main(['--archive', archive, '--ca-file', file, '--ca-sha256', 'e'.repeat(64), '--out', join(work, 'kit2')], { log: quiet }), /does not match the fingerprint you pinned/);
});

test('--ca-sha256 without any root is a clear error', async () => {
  await assert.rejects(() => main(['--site', site, '--ca-sha256', sha256, '--out', join(tmp(), 'kit')], { fetchFn: fakeSite({ nodes: [archive], onchain: [] }), log: quiet }), /publishes no CA/);
});
