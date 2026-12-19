# Private CA and the Pages trust anchor

Air-gapped and LAN deployments must serve the archive over HTTPS (clients
refuse plain `http://` except on loopback), and a LAN address cannot get a
public certificate. This directory lets an operator run a small private CA and
use the GitHub Pages site as its **public trust anchor**.

## What Pages does and does not do

| | Pages (public) | Operator (offline) |
|---|---|---|
| Root certificate | serves `ca/root.pem` | holds the root **private key** |
| Fingerprint | serves it in `config.json` (`ca.sha256`) | publishes it out of band |
| Revocation list | serves `ca/crl.pem` | signs it |
| Issues certificates | **never** | `ca-cli.mjs issue` |

GitHub Pages is static hosting: it cannot sign anything and must never hold a
signing key. `publish-ca.mjs` refuses any input containing key material, and
the smoke test fails the deploy if the published root carries one or does not
match its pinned fingerprint.

## Operator flow

```sh
# 1. Offline, outside any git checkout (the tool refuses a checkout):
node darm/ann/ca/ca-cli.mjs init   --dir ~/darm-ca --permit-ip 10.77.0.0/24 --permit-dns .darm.lan
node darm/ann/ca/ca-cli.mjs issue  --dir ~/darm-ca --ip 10.77.0.1 --out ./archive-cert
#    or keep the key on the node: --csr node.csr
node darm/ann/ca/ca-cli.mjs bundle --dir ~/darm-ca --out ./public   # public files only
node darm/ann/ca/ca-cli.mjs revoke --dir ~/darm-ca --cert ./archive-cert/server.pem   # then re-bundle

# 2. Put the PUBLIC pieces in repository variables (not secrets):
#    DARM_CA_ROOT_PEM = contents of public/root.pem
#    DARM_CA_CRL_PEM  = contents of public/crl.pem   (optional)
```

The Pages workflow runs `publish-ca.mjs`, which validates the root (one
certificate, a CA, unexpired, no key) and the CRL (signed by that root), then
adds `ca: {root, crl, sha256, notAfter}` to `config.json`.

The CA is constrained: the root carries X.509 **name constraints** limited to
the CIDR/DNS names given at `init`, `pathlen:0`, and leaves default to 30 days
(max 90). A stolen root key therefore cannot mint a certificate for a public
site, and short lifetimes are the dependable revocation mechanism (Node's TLS
does not consult CRLs; the CRL is for tools that do and for audit).

## Node flow (connect back to the trust anchor)

```sh
node darm/ann/join/kit-cli.mjs --site https://<you>.github.io/<repo>/ \
     --ca-sha256 <fingerprint you got from the operator out of band>
```

The kit fetches the root from the site, **checks it against the pinned
fingerprint** (the pin wins over whatever the site claims — without a pin the
CLI says the root is NOT pinned), trusts it only for the archive connection,
and writes `darm-ca.pem` plus `DARM_ARCHIVE_CA_FILE` into the kit. A tampered
site therefore cannot substitute a root for a node that pinned.

Fully offline: copy `root.pem` over and use `--archive https://10.77.0.1:8443 --ca-file root.pem`.

On the Rust plugin, `DARM_ARCHIVE_CA_FILE` makes that single root the *only*
trust anchor for the archive connection (public roots are not consulted), so
the archive write token cannot be presented to a public-CA look-alike.

## Limits

- Browsers/phones cannot be auto-trusted by a web page: install `root.pem` in
  the OS trust store once (the name constraints bound what it can vouch for).
- The first fetch of the root from Pages is only as trustworthy as Pages
  unless you pin the fingerprint. Pin it.
