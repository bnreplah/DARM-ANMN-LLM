// Trust anchor handling for joining a cluster whose archive uses a private CA.
//
// The site (GitHub Pages) publishes the cluster's root certificate and its
// SHA-256 in config.json. A joining node fetches it, checks it, and uses it
// to verify the archive's TLS certificate. Two things keep this honest:
//
//   - The root is accepted only if it is a CA certificate, unexpired, and its
//     fingerprint equals the one the site pins. If the operator also gave the
//     node the fingerprint out of band (--ca-sha256), that value wins, so a
//     tampered site cannot substitute its own root.
//   - The root is used ONLY to verify the archive connection (and the public
//     web roots stay trusted for the site itself). It is never installed
//     system-wide.
//
// Revocation: short-lived server certificates are the dependable mechanism.
// Node's TLS stack does not check CRLs, so the published CRL is for
// operators and for proxies that can enforce one.

import { X509Certificate } from 'node:crypto';
import https from 'node:https';
import tls from 'node:tls';

const MAX_BODY = 1024 * 1024;
const HEX64 = /^[0-9a-f]{64}$/;
const SITE_PATH = /^[A-Za-z0-9][A-Za-z0-9._/-]{0,127}$/;

/** A path from the site config, constrained to stay on the same site. */
export function sitePath(value) {
  if (typeof value !== 'string' || !SITE_PATH.test(value) || value.split('/').includes('..')) {
    throw new Error('the site config names an unusable CA path');
  }
  return value;
}

export function normalizePin(value) {
  const hex = String(value ?? '').replace(/[:\s]/g, '').toLowerCase();
  if (!HEX64.test(hex)) throw new Error('a CA fingerprint is 64 hex characters (SHA-256)');
  return hex;
}

/**
 * Check a root certificate and return it with its fingerprint.
 * `siteSha256` is what the site claims; `pin` is what the operator gave out of band.
 */
export function acceptRoot(pem, { siteSha256 = null, pin = null, now = Date.now() } = {}) {
  const text = String(pem);
  if (/PRIVATE KEY/.test(text)) throw new Error('the CA file contains private key material; refusing to use it');
  const blocks = text.match(/-----BEGIN CERTIFICATE-----[A-Za-z0-9+/=\s]+-----END CERTIFICATE-----/g) ?? [];
  if (blocks.length !== 1) throw new Error(`expected exactly one CA certificate, found ${blocks.length}`);
  const x = new X509Certificate(blocks[0]);
  if (!x.ca) throw new Error('that certificate is not a CA certificate');
  if (new Date(x.validTo).getTime() <= now) throw new Error('the CA certificate has expired');
  if (new Date(x.validFrom).getTime() > now + 24 * 3600e3) throw new Error('the CA certificate is not valid yet');
  const sha256 = x.fingerprint256.replace(/:/g, '').toLowerCase();
  if (pin && sha256 !== normalizePin(pin)) {
    throw new Error(`the CA fingerprint ${sha256} does not match the fingerprint you pinned`);
  }
  if (siteSha256 && sha256 !== normalizePin(siteSha256)) {
    throw new Error(`the CA the site serves (${sha256}) does not match the fingerprint the site pins (${siteSha256})`);
  }
  return { pem: `${blocks[0].trim()}\n`, sha256, pinned: Boolean(pin), subject: x.subject, notAfter: new Date(x.validTo).toISOString() };
}

/**
 * A fetch-like function that trusts `rootPem` in addition to the public web
 * roots. It never follows redirects, so a credential cannot be bounced to
 * another host. Plain http (loopback only, enforced by the caller) falls back
 * to the global fetch.
 */
export function trustedFetch(rootPem) {
  const ca = [...tls.rootCertificates, rootPem];
  return (url, { headers = {}, signal } = {}) => {
    const u = new URL(url);
    if (u.protocol !== 'https:') return fetch(url, { headers, signal, credentials: 'omit', redirect: 'manual' });
    return new Promise((resolve, reject) => {
      const req = https.request(u, { method: 'GET', headers, ca, signal, rejectUnauthorized: true }, (res) => {
        const chunks = [];
        let size = 0;
        res.on('data', (chunk) => {
          size += chunk.length;
          if (size > MAX_BODY) req.destroy(new Error('response too large'));
          else chunks.push(chunk);
        });
        res.on('error', reject);
        res.on('end', () => {
          const body = Buffer.concat(chunks).toString('utf8');
          resolve({
            ok: res.statusCode >= 200 && res.statusCode < 300,
            status: res.statusCode,
            text: async () => body,
            json: async () => JSON.parse(body),
          });
        });
      });
      req.on('error', reject);
      req.end();
    });
  };
}
