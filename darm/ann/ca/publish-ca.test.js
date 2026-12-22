import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { execFileSync } from 'node:child_process';
import { bundle, init } from './ca-cli.mjs';
import { parseRoot, publish } from './publish-ca.mjs';

const tmp = () => mkdtempSync(join(tmpdir(), 'darm-pub-'));

async function ca() {
  const dir = join(tmp(), 'ca');
  await init({ dir, 'permit-ip': '10.77.0.0/24' });
  const pub = join(tmp(), 'pub');
  await bundle({ dir, out: pub });
  return { dir, root: readFileSync(join(pub, 'root.pem'), 'utf8'), crl: readFileSync(join(pub, 'crl.pem'), 'utf8') };
}

test('with no root configured nothing is published and config is untouched', async () => {
  const config = join(tmp(), 'config.json');
  writeFileSync(config, '{"nodes":[],"onchain":[]}');
  assert.equal(await publish({ rootPem: '', out: join(tmp(), 'ca'), configPath: config }), null);
  assert.equal(readFileSync(config, 'utf8'), '{"nodes":[],"onchain":[]}');
});

test('publishes root, CRL and ca.json, and pins the fingerprint in config.json', async () => {
  const { root, crl } = await ca();
  const out = join(tmp(), 'ca');
  const config = join(tmp(), 'config.json');
  writeFileSync(config, '{"nodes":["https://a.example"],"onchain":[]}');
  const meta = await publish({ rootPem: root, crlPem: crl, out, configPath: config });
  assert.deepEqual(readdirSync(out).sort(), ['ca.json', 'crl.pem', 'root.pem']);
  const cfg = JSON.parse(readFileSync(config, 'utf8'));
  assert.deepEqual(cfg.nodes, ['https://a.example'], 'existing config is kept');
  assert.equal(cfg.ca.sha256, meta.sha256);
  assert.equal(cfg.ca.root, 'ca/root.pem');
  assert.equal(cfg.ca.crl, 'ca/crl.pem');
  assert.match(meta.sha256, /^[0-9a-f]{64}$/);
  assert.ok(meta.crl.nextUpdate > meta.crl.thisUpdate);
});

test('a CRL is optional', async () => {
  const { root } = await ca();
  const out = join(tmp(), 'ca');
  const meta = await publish({ rootPem: root, out });
  assert.equal(meta.crl, null);
  assert.deepEqual(readdirSync(out).sort(), ['ca.json', 'root.pem']);
});

test('private key material is refused wherever it hides', async () => {
  const { dir, root, crl } = await ca();
  const key = readFileSync(join(dir, 'root.key'), 'utf8');
  await assert.rejects(() => publish({ rootPem: `${root}\n${key}`, out: tmp() }), /private key/);
  await assert.rejects(() => publish({ rootPem: root, crlPem: `${crl}\n${key}`, out: tmp() }), /private key/);
});

test('rejects bundles, non-CA certificates and expired roots', async () => {
  const { root } = await ca();
  assert.throws(() => parseRoot(`${root}\n${root}`), /exactly one/);
  assert.throws(() => parseRoot('not a certificate'), /exactly one/);
  assert.throws(() => parseRoot(root, Date.now() + 10 * 365 * 864e5), /expired/);
  // A self-signed leaf is a certificate but not a CA.
  const work = tmp();
  execFileSync('openssl', ['req', '-x509', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:P-256', '-nodes', '-keyout', join(work, 'k'), '-out', join(work, 'c'), '-days', '5', '-subj', '/CN=leaf', '-addext', 'basicConstraints=CA:FALSE'], { stdio: 'ignore' });
  assert.throws(() => parseRoot(readFileSync(join(work, 'c'), 'utf8')), /not a CA/);
});

test('a CRL from a different CA is refused', async () => {
  const a = await ca();
  const b = await ca();
  await assert.rejects(() => publish({ rootPem: a.root, crlPem: b.crl, out: tmp() }), /not signed by the published root/);
  await assert.rejects(() => publish({ rootPem: a.root, crlPem: 'garbage', out: tmp() }), /not a PEM CRL/);
});
