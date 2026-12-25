#!/usr/bin/env bash
# Tests farm.sh against a stub kubectl that records every call (no cluster needed).
# Needs darm-node on PATH for `init`, python3 with PyYAML to parse the applied manifest.
set -u
here=$(cd "$(dirname "$0")" && pwd); farm="$here/../farm.sh"
command -v darm-node >/dev/null || { echo "SKIP: darm-node must be on PATH"; exit 0; }
T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
pass=0; fail=0
ok() { if [ "$2" = 0 ]; then echo "PASS  $1"; pass=$((pass+1)); else echo "FAIL  $1"; fail=$((fail+1)); fi; }
mkdir -p "$T/bin"
cat > "$T/bin/kubectl" <<'S'
#!/bin/sh
echo "$*" >> "$STUB_LOG"
case " $* " in
  *" logs "*) echo "| 08:02:32 INFO  Invite created for mesh 4197abcd: eyJpZCI6IjEyMyJ9" ;;
  *" get pods "*) echo pod/darm-validator-0; echo pod/darm-worker-abc ;;
  *" wait "*) ;;
  *" exec "*) echo '{"node_id":"aa00000000000000000000000000000000000000000000000000000000000000","ledger":{"is_validator":true,"height":3},"memory":{"finalized":1},"sessions":{"established":5}}' ;;
  *" apply "*) cat >> "$STUB_APPLIED" ;;
esac
S
chmod +x "$T/bin/kubectl"
export PATH="$T/bin:$PATH" STUB_LOG="$T/calls" STUB_APPLIED="$T/applied"

bash "$farm" init --dir "$T/k" --nodes 3 >/dev/null 2>&1; ok "init refuses fewer than 4 validators" $([ $? -ne 0 ] && echo 0 || echo 1)
bash "$farm" init --dir "$T/k" --nodes 4 --chain home-lab >/dev/null; ok "init creates 4 identities" $([ -s "$T/k/identity-3" ] && echo 0 || echo 1)
ok "identities and token are 0600 in a 0700 dir" $([ "$(stat -c %a "$T/k")" = 700 ] && [ "$(stat -c %a "$T/k/identity-0")" = 600 ] && [ "$(stat -c %a "$T/k/archive-write-token")" = 600 ] && echo 0 || echo 1)
bash "$farm" init --dir "$T/k" --nodes 4 >/dev/null 2>&1; ok "init never overwrites existing identities" $([ $? -ne 0 ] && echo 0 || echo 1)
( cd "$here" && bash "$farm" init --dir "$here/../_keys_test" --nodes 4 >/dev/null 2>&1 ); r=$?; rm -rf "$here/../_keys_test"
ok "init refuses a directory inside a git checkout" $([ $r -ne 0 ] && echo 0 || echo 1)

bash "$farm" apply --dir "$T/k" --image 'x; rm -rf /' >/dev/null 2>&1; ok "apply rejects an image string with shell metacharacters" $([ $? -ne 0 ] && echo 0 || echo 1)
bash "$farm" apply --dir "$T/k" --image registry.example/darm@sha256:0123 >/dev/null; ok "apply succeeds" $?
python3 - "$T/applied" "$T/k/validators" <<'P'
import sys,yaml
docs=[d for d in yaml.safe_load_all(open(sys.argv[1])) if d]
vals=open(sys.argv[2]).read().strip()
cm=[d for d in docs if d['kind']=='ConfigMap'][0]['data']
sts=[d for d in docs if d['kind']=='StatefulSet'][0]
raw=open(sys.argv[1]).read()
checks={
 'no placeholders left': 'PLACEHOLDER' not in raw and 'REPLACED_BY_FARM_SH' not in raw,
 'chain and validators written to the ConfigMap': cm['DARM_CHAIN_NAME']=='home-lab' and cm['DARM_VALIDATORS']==vals,
 'image substituted': 'registry.example/darm@sha256:0123' in raw,
 'validators replicas match the identity count': sts['spec']['replicas']==4,
 'restricted pod security on every workload': all(d['spec']['template']['spec']['securityContext']['runAsNonRoot'] and not d['spec']['template']['spec']['automountServiceAccountToken'] for d in docs if d['kind'] in('StatefulSet','Deployment')),
 'no --auto (public mesh) anywhere': '--auto' not in raw,
 'no container is privileged or writable-root': all(not c['securityContext'].get('privileged') and c['securityContext']['readOnlyRootFilesystem'] and c['securityContext']['capabilities']['drop']==['ALL'] for d in docs if d['kind'] in('StatefulSet','Deployment') for c in d['spec']['template']['spec']['containers']),
 'default-deny NetworkPolicy present': any(d['kind']=='NetworkPolicy' and d['metadata']['name']=='default-deny' for d in docs),
}
bad=[k for k,v in checks.items() if not v]
for k,v in checks.items(): print(('PASS  ' if v else 'FAIL  ')+k)
sys.exit(1 if bad else 0)
P
rc=$?; [ $rc = 0 ] && pass=$((pass+7)) || fail=$((fail+1))
secret_hit=0
for f in "$T"/k/identity-* "$T/k/archive-write-token"; do
  if grep -qF -- "$(head -c 24 "$f" | base64 | head -c 16)" "$T/calls"; then secret_hit=1; fi
done
ok "no key or token bytes appear in any kubectl argument" $secret_hit
ok "secrets are created from files (--from-file), applied via stdin" $(grep -q -- '--from-file=identity-0=' "$T/calls" && grep -q 'create secret generic darm-validator-keys' "$T/calls" && echo 0 || echo 1)

: > "$T/calls"; : > "$T/applied"
bash "$farm" invite >/dev/null; ok "invite waits for the seed, then publishes a secret" $(grep -q 'create secret generic darm-invite --from-file=token=' "$T/calls" && echo 0 || echo 1)
ok "the invite value is never an argument" $(grep -q eyJpZCI6 "$T/calls" && echo 1 || echo 0)
bash "$farm" status | grep -q "validator" ; ok "status lists pods with node id and role" $?
bash "$farm" archive http://plain.example >/dev/null 2>&1; ok "archive refuses a plain-http URL" $([ $? -ne 0 ] && echo 0 || echo 1)
bash "$farm" archive https://archive.example --ca-file "$T/k/chain" >/dev/null; ok "archive https attaches and restarts validators" $(grep -q 'rollout restart statefulset/darm-validator' "$T/calls" && echo 0 || echo 1)
echo "$pass passed, $fail failed"; [ $fail = 0 ]
