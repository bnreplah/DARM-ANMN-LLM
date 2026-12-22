#!/usr/bin/env node
// Publish the public half of a cluster's private CA on the Pages site, so that
// nodes can fetch the trust anchor from the same place they find the archive.
//
//   DARM_CA_ROOT_PEM="$(cat root.pem)" DARM_CA_CRL_PEM="$(cat crl.pem)" \
//     node publish-ca.mjs --out _site/ca --config _site/config.json
//
// Both values are PUBLIC (the root certificate and its revocation list); the
// Pages workflow reads them from repository variables. Nothing here signs
// anything. The script is deliberately strict about what it will publish:
// exactly one certificate that is a CA, not expired, no private key material
// anywhere, and a CRL that really was signed by that root. When no root is
// configured it does nothing, so sites without a private CA are unchanged.

import { execFile } from 'node:child_process';
import { X509Certificate } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { promisify } from 'node:util';

const run = promisify(execFile);
const MAX_PEM_BYTES = 64 * 1024;
const CERT = /-----BEGIN CERTIFICATE-----[A-Za-z0-9+/=\s]+-----END CERTIFICATE-----/g;

function checkText(label, text) {
  if (typeof text !== 'string' || !text.trim()) throw new Error(`${label} is empty`);
  if (text.length > MAX_PEM_BYTES) throw new Error(`${label} is unreasonably large`);
  if (/PRIVATE KEY|ENCRYPTED/.test(text)) throw new Error(`${label} contains private key material; refusing to publish it`);
}

export function parseRoot(text, now = Date.now()) {
  checkText('DARM_CA_ROOT_PEM', text);
  const certs = text.match(CERT) ?? [];
  if (certs.length !== 1) throw new Error(`DARM_CA_ROOT_PEM must hold exactly one certificate, found ${certs.length}`);
  const x = new X509Certificate(certs[0]);
  if (!x.ca) throw new Error('the published certificate is not a CA certificate');
  if (new Date(x.validTo).getTime() <= now) throw new Error('the root certificate has expired');
  if (new Date(x.validFrom).getTime() > now + 24 * 3600e3) throw new Error('the root certificate is not valid yet');
  return { pem: `${certs[0].trim()}\n`, x, sha256: x.fingerprint256.replace(/:/g, '').toLowerCase() };
}

/** Confirm the CRL parses and was signed by this root; returns its update times. */
export async function checkCrl(crlText, rootPem) {
  checkText('DARM_CA_CRL_PEM', crlText);
  if (!/-----BEGIN X509 CRL-----/.test(crlText)) throw new Error('DARM_CA_CRL_PEM is not a PEM CRL');
  const dir = mkdtempSync(join(tmpdir(), 'darm-crl-'));
  try {
    writeFileSync(join(dir, 'crl.pem'), crlText);
    writeFileSync(join(dir, 'root.pem'), rootPem);
    const out = await run('openssl', ['crl', '-in', join(dir, 'crl.pem'), '-CAfile', join(dir, 'root.pem'), '-verify', '-noout', '-lastupdate', '-nextupdate'], { timeout: 15_000 })
      .then((r) => r.stdout + r.stderr, (e) => { throw new Error(`the CRL was not signed by the published root: ${(e.stderr || e.message).trim().split('\n').pop()}`); });
    // `openssl crl` prints "verify failure" but still exits 0, so the exit status proves nothing.
    if (!/verify OK/.test(out)) throw new Error('the CRL was not signed by the published root');
    const field = (name) => new Date(out.match(new RegExp(`${name}=(.+)`))?.[1] ?? NaN);
    const thisUpdate = field('lastUpdate');
    const nextUpdate = field('nextUpdate');
    if (Number.isNaN(thisUpdate.getTime()) || Number.isNaN(nextUpdate.getTime())) throw new Error('the CRL has no update times');
    return { thisUpdate: thisUpdate.toISOString(), nextUpdate: nextUpdate.toISOString(), text: `${crlText.trim()}\n` };
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

export async function publish({ rootPem, crlPem, out, configPath, now = Date.now() }) {
  if (!rootPem?.trim()) return null; // no private CA on this site
  const root = parseRoot(rootPem, now);
  const crl = crlPem?.trim() ? await checkCrl(crlPem, root.pem) : null;
  const dir = resolve(out);
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, 'root.pem'), root.pem);
  if (crl) writeFileSync(join(dir, 'crl.pem'), crl.text);
  const meta = {
    name: root.x.subject.replace(/^CN=/, ''),
    sha256: root.sha256,
    notBefore: new Date(root.x.validFrom).toISOString(),
    notAfter: new Date(root.x.validTo).toISOString(),
    crl: crl ? { thisUpdate: crl.thisUpdate, nextUpdate: crl.nextUpdate } : null,
    note: 'Public trust anchor only. The signing key is held offline by the operator.',
  };
  writeFileSync(join(dir, 'ca.json'), `${JSON.stringify(meta, null, 2)}\n`);
  if (configPath) {
    const config = JSON.parse(readFileSync(configPath, 'utf8'));
    // Paths are relative to the site root; clients pin on `sha256`.
    config.ca = { root: 'ca/root.pem', crl: crl ? 'ca/crl.pem' : null, sha256: root.sha256, notAfter: meta.notAfter };
    writeFileSync(configPath, `${JSON.stringify(config)}\n`);
  }
  return meta;
}

function flag(argv, name) {
  const i = argv.indexOf(`--${name}`);
  return i >= 0 ? argv[i + 1] : undefined;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const argv = process.argv.slice(2);
  const out = flag(argv, 'out');
  if (!out) {
    console.error('publish-ca: --out is required');
    process.exit(2);
  }
  publish({ rootPem: process.env.DARM_CA_ROOT_PEM, crlPem: process.env.DARM_CA_CRL_PEM, out, configPath: flag(argv, 'config') })
    .then((meta) => console.log(meta ? `published trust anchor ${meta.sha256} (${meta.name})` : 'no private CA configured; nothing to publish'))
    .catch((error) => {
      console.error(`publish-ca: ${error.message}`);
      process.exit(1);
    });
}
