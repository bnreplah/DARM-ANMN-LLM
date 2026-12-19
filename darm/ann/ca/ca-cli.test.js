import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { execFileSync } from 'node:child_process';
import { X509Certificate } from 'node:crypto';
import { bundle, cidrToConstraint, init, issue, revoke, verify } from './ca-cli.mjs';

const tmp = () => mkdtempSync(join(tmpdir(), 'darm-ca-'));

async function fresh() {
  const dir = join(tmp(), 'ca');
  const made = await init({ dir, 'permit-ip': '10.77.0.0/24', 'permit-dns': '.lan' });
  return { dir, made };
}

test('cidrToConstraint masks host bits and rejects broad or bad prefixes', () => {
  assert.equal(cidrToConstraint('10.77.0.9/24'), '10.77.0.0/255.255.255.0');
  assert.equal(cidrToConstraint('192.168.1.5'), '192.168.1.5/255.255.255.255');
  assert.throws(() => cidrToConstraint('10.0.0.0/4'), /prefix/);
  assert.throws(() => cidrToConstraint('999.0.0.1/24'), /not an IPv4/);
});

test('init makes a name-constrained, path-length-0 root and keeps the key private', async () => {
  const { dir, made } = await fresh();
  assert.match(made.sha256, /^[0-9a-f]{64}$/);
  assert.equal(statSync(join(dir, 'root.key')).mode & 0o077, 0, 'root key is owner-only');
  const text = execFileSync('openssl', ['x509', '-in', join(dir, 'root.pem'), '-noout', '-text']).toString();
  assert.match(text, /CA:TRUE, pathlen:0/);
  assert.match(text, /Name Constraints: critical/);
  assert.match(text, /IP:10\.77\.0\.0\/255\.255\.255\.0/);
  assert.match(text, /DNS:\.lan/);
});

test('init refuses a git checkout and an existing CA', async () => {
  const repo = tmp();
  mkdtempSync(join(repo, 'x'));
  execFileSync('git', ['init', '-q', repo]);
  await assert.rejects(() => init({ dir: join(repo, 'ca'), 'permit-ip': '10.0.0.0/24' }), /inside a git checkout/);
  const { dir } = await fresh();
  await assert.rejects(() => init({ dir, 'permit-ip': '10.77.0.0/24' }), /already holds a CA/);
});

test('a leaf for a permitted address and name verifies; the SANs come from the flags', async () => {
  const { dir } = await fresh();
  const out = join(tmp(), 'leaf');
  const leaf = await issue({ dir, out, ip: '10.77.0.1', dns: 'darm.lan' });
  assert.deepEqual(leaf.names, ['IP:10.77.0.1', 'DNS:darm.lan']);
  assert.equal((await verify({ root: join(out, 'root.pem'), cert: leaf.cert, ip: '10.77.0.1' })).ok, true);
  assert.equal((await verify({ root: join(out, 'root.pem'), cert: leaf.cert, dns: 'darm.lan' })).ok, true);
  await assert.rejects(() => verify({ root: join(out, 'root.pem'), cert: leaf.cert, dns: 'other.lan' }), /not valid/);
});

test('name constraints stop the CA vouching for anything outside what was permitted', async () => {
  const { dir } = await fresh();
  const root = join(dir, 'root.pem');
  for (const [flag, value] of [['ip', '10.99.0.1'], ['dns', 'github.com'], ['dns', 'evil.example']]) {
    const leaf = await issue({ dir, out: join(tmp(), 'leaf'), [flag]: value });
    await assert.rejects(() => verify({ root, cert: leaf.cert, [flag]: value }), /not valid/, `${flag} ${value} must not verify`);
  }
});

test('leaf lifetime is capped and names are validated', async () => {
  const { dir } = await fresh();
  await assert.rejects(() => issue({ dir, out: tmp(), ip: '10.77.0.1', days: '365' }), /1 to 90/);
  await assert.rejects(() => issue({ dir, out: tmp(), dns: 'bad name;rm' }), /bad DNS/);
  await assert.rejects(() => issue({ dir, out: tmp() }), /at least one/);
  const leaf = await issue({ dir, out: join(tmp(), 'leaf'), ip: '10.77.0.1' });
  const days = (new Date(new X509Certificate(readFileSync(leaf.cert)).validTo) - Date.now()) / 864e5;
  assert.ok(days > 29 && days <= 30.1, `default life is 30 days, got ${days}`);
});

test('a CSR cannot widen the certificate: only the flags decide the names', async () => {
  const { dir } = await fresh();
  const work = tmp();
  execFileSync('openssl', ['genpkey', '-algorithm', 'EC', '-pkeyopt', 'ec_paramgen_curve:P-256', '-out', join(work, 'n.key')]);
  execFileSync('openssl', ['req', '-new', '-key', join(work, 'n.key'), '-subj', '/CN=node', '-addext', 'subjectAltName=DNS:github.com,IP:8.8.8.8', '-out', join(work, 'n.csr')]);
  const leaf = await issue({ dir, out: join(work, 'out'), ip: '10.77.0.5', csr: join(work, 'n.csr') });
  assert.equal(leaf.key, null, 'the CA never saw or made the node key');
  const alt = new X509Certificate(readFileSync(leaf.cert)).subjectAltName;
  assert.equal(alt, 'IP Address:10.77.0.5');
});

test('revocation lists the serial and verify rejects the revoked certificate', async () => {
  const { dir } = await fresh();
  const out = join(tmp(), 'leaf');
  const leaf = await issue({ dir, out, ip: '10.77.0.1' });
  const pub = join(tmp(), 'pub');
  await bundle({ dir, out: pub });
  assert.equal((await verify({ root: join(pub, 'root.pem'), cert: leaf.cert, ip: '10.77.0.1', crl: join(pub, 'crl.pem') })).ok, true);
  const { revoked } = await revoke({ dir, cert: leaf.cert });
  assert.equal(revoked, leaf.serial);
  await bundle({ dir, out: pub });
  await assert.rejects(() => verify({ root: join(pub, 'root.pem'), cert: leaf.cert, ip: '10.77.0.1', crl: join(pub, 'crl.pem') }), /revoked/);
});

test('bundle publishes only public files, with a matching fingerprint', async () => {
  const { dir, made } = await fresh();
  const pub = join(tmp(), 'pub');
  const meta = await bundle({ dir, out: pub });
  assert.deepEqual(readdirSync(pub).sort(), ['ca.json', 'crl.pem', 'root.pem']);
  for (const f of readdirSync(pub)) assert.doesNotMatch(readFileSync(join(pub, f), 'utf8'), /PRIVATE KEY/);
  assert.equal(meta.sha256, made.sha256);
  const json = JSON.parse(readFileSync(join(pub, 'ca.json'), 'utf8'));
  assert.equal(json.sha256, made.sha256);
  assert.ok(json.crl.thisUpdate && json.crl.nextUpdate);
  writeFileSync(join(dir, 'crl.pem'), '-----BEGIN PRIVATE KEY-----\nx\n-----END PRIVATE KEY-----\n');
  // A corrupted CRL is regenerated, never published as-is.
  await bundle({ dir, out: pub });
  assert.doesNotMatch(readFileSync(join(pub, 'crl.pem'), 'utf8'), /PRIVATE KEY/);
});
