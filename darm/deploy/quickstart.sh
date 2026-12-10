#!/bin/sh
# DARM fabric quickstart: prepare a node's data directory and settings.
#
# What it does: picks a preset (pi, laptop, vps, gpu), creates the data
# directory (mode 0700), writes a settings file (mode 0600) and PRINTS the
# commands to start the node and to smoke-test it.
# What it never does: start anything, open a network connection, download or
# run remote code, put a secret on a command line or in the environment.
#
#   sh quickstart.sh [--preset pi|laptop|vps|gpu] [--data-dir DIR]
#                    [--config-dir DIR] [--gen-token | --token-file FILE]
#                    [--force] [--help]
set -eu
umask 077

here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
preset=""
data_dir=""
config_dir=""
token_file=""
gen_token=0
force=0

usage() {
  sed -n '2,13p' "$0" | sed 's/^# \{0,1\}//'
}

die() {
  printf 'quickstart: %s\n' "$1" >&2
  exit 1
}

while [ $# -gt 0 ]; do
  case "$1" in
    --preset) [ $# -ge 2 ] || die "--preset needs a value"; preset=$2; shift 2 ;;
    --data-dir) [ $# -ge 2 ] || die "--data-dir needs a value"; data_dir=$2; shift 2 ;;
    --config-dir) [ $# -ge 2 ] || die "--config-dir needs a value"; config_dir=$2; shift 2 ;;
    --token-file) [ $# -ge 2 ] || die "--token-file needs a value"; token_file=$2; shift 2 ;;
    --gen-token) gen_token=1; shift ;;
    --force) force=1; shift ;;
    --help|-h) usage; exit 0 ;;
    *) die "unknown option: $1 (try --help)" ;;
  esac
done

# --- platform ---------------------------------------------------------------
os=$(uname -s)
arch=$(uname -m)
case "$os" in Linux|Darwin) ;; *) die "unsupported OS: $os (Linux and macOS only)" ;; esac
case "$arch" in x86_64|amd64|aarch64|arm64) ;; *) die "unsupported CPU architecture: $arch" ;; esac

# --- preset -----------------------------------------------------------------
mem_kb=0
if [ -r /proc/meminfo ]; then
  mem_kb=$(awk '/^MemTotal:/ { print $2; exit }' /proc/meminfo)
elif [ "$os" = Darwin ] && command -v sysctl >/dev/null 2>&1; then
  mem_kb=$(( $(sysctl -n hw.memsize) / 1024 ))
fi
case "$mem_kb" in ''|*[!0-9]*) mem_kb=0 ;; esac

if [ -z "$preset" ]; then
  if command -v nvidia-smi >/dev/null 2>&1; then
    preset=gpu
  elif [ "$mem_kb" -gt 0 ] && [ "$mem_kb" -lt 5000000 ]; then
    case "$arch" in aarch64|arm64) preset=pi ;; *) preset=vps ;; esac
  else
    preset=laptop
  fi
  printf 'quickstart: autodetected preset "%s" (RAM %s kB)\n' "$preset" "$mem_kb"
fi
case "$preset" in pi|laptop|vps|gpu) ;; *) die "preset must be pi, laptop, vps or gpu" ;; esac
preset_file="$here/presets/$preset.env"
[ -f "$preset_file" ] || die "missing preset file: $preset_file"

# Only plain KEY=VALUE lines are ever copied into the settings file.
if grep -v -E '^(#.*|[A-Z][A-Z0-9_]*=[A-Za-z0-9_.,:/+-]*|)$' "$preset_file" >/dev/null; then
  die "preset $preset has a line that is not KEY=VALUE (run tests/preset_lint.sh)"
fi

# --- paths ------------------------------------------------------------------
[ -n "${HOME:-}" ] || die "HOME is not set"
[ -n "$data_dir" ] || data_dir="$HOME/.local/share/darm"
if [ -z "$config_dir" ]; then
  config_dir="${XDG_CONFIG_HOME:-$HOME/.config}/darm"
fi

# Values land in a file that is sourced by a shell: keep them boring.
safe_path() {
  case "$1" in
    /*) ;;
    *) die "$2 must be an absolute path" ;;
  esac
  case "$1" in
    *[!A-Za-z0-9_./-]*) die "$2 may only contain letters, digits and _ . / -" ;;
  esac
  case "$1" in
    *..*) die "$2 must not contain .." ;;
  esac
}
safe_path "$data_dir" "--data-dir"
safe_path "$config_dir" "--config-dir"
# Never take over (chmod 700) the filesystem root or the home directory.
for guarded in "$data_dir" "$config_dir"; do
  case "$guarded" in
    /|"$HOME"|"$HOME"/) die "refusing to use $guarded as a private directory" ;;
  esac
done

owner_uid() {
  if stat -c '%u' -- "$1" >/dev/null 2>&1; then
    stat -c '%u' -- "$1"
  else
    stat -f '%u' -- "$1"
  fi
}

owned_by_me() {
  [ "$(owner_uid "$1")" = "$(id -u)" ]
}

make_private_dir() {
  if [ -e "$1" ] && [ ! -d "$1" ]; then
    die "$1 exists and is not a directory"
  fi
  mkdir -p -- "$1"
  owned_by_me "$1" || die "$1 is not owned by you"
  chmod 700 -- "$1"
}
make_private_dir "$data_dir"
make_private_dir "$config_dir"

# --- optional token file (archive write token) --------------------------------
mode_of() {
  if stat -c '%a' -- "$1" >/dev/null 2>&1; then
    stat -c '%a' -- "$1"
  else
    stat -f '%Lp' -- "$1"
  fi
}

if [ "$gen_token" -eq 1 ] && [ -n "$token_file" ]; then
  die "use either --gen-token or --token-file, not both"
fi
if [ "$gen_token" -eq 1 ]; then
  token_file="$data_dir/archive-write.token"
  if [ -e "$token_file" ] && [ "$force" -ne 1 ]; then
    die "$token_file exists (use --force to replace it)"
  fi
  tmp_token="$token_file.tmp.$$"
  ( umask 077; od -An -tx1 -N32 /dev/urandom | tr -d ' \n' > "$tmp_token" )
  # POSIX sh has no pipefail: confirm the pipeline really produced 64 hex digits.
  [ "$(wc -c < "$tmp_token" | tr -d ' ')" = 64 ] || { rm -f -- "$tmp_token"; die "could not read random bytes"; }
  chmod 600 -- "$tmp_token"
  mv -f -- "$tmp_token" "$token_file"
  printf 'quickstart: wrote a new 256-bit token file %s (mode 600); its value is not printed\n' "$token_file"
fi
if [ -n "$token_file" ]; then
  safe_path "$token_file" "--token-file"
  [ -f "$token_file" ] || die "token file not found: $token_file"
  owned_by_me "$token_file" || die "token file is not owned by you"
  perms=$(mode_of "$token_file")
  case "$perms" in
    600|400) ;;
    *) die "token file must be mode 600 or 400 (it is $perms); run: chmod 600 $token_file" ;;
  esac
fi

# --- settings file ----------------------------------------------------------
env_file="$config_dir/node.env"
if [ -e "$env_file" ] && [ "$force" -ne 1 ]; then
  die "$env_file exists (use --force to replace it)"
fi
tmp_env="$env_file.tmp.$$"
{
  printf '# Written by darm/deploy/quickstart.sh, preset %s. Contains no secrets.\n' "$preset"
  printf '# Load with: set -a; . %s; set +a\n' "$env_file"
  grep -v '^#' "$preset_file" | grep -v '^$'
  printf 'DARM_DATA_DIR=%s\n' "$data_dir"
  if [ -n "$token_file" ]; then
    printf 'DARM_ARCHIVE_TOKEN_FILE=%s\n' "$token_file"
  fi
} > "$tmp_env"
chmod 600 -- "$tmp_env"
mv -f -- "$tmp_env" "$env_file"

# --- what to do next (printed, never executed) ----------------------------------
printf '\nDone. Settings: %s (mode 600)\nData dir: %s (mode 700)\n\n' "$env_file" "$data_dir"
if ! command -v mesh-llm >/dev/null 2>&1; then
  printf 'mesh-llm is not on your PATH. Build or install it first (see darm/docs/DEVELOPER-SETUP.md, section 4,\nor the release instructions in install.md); this script does not download anything.\n\n'
fi
cat <<MSG
1. Start a private node on this machine (nothing is exposed beyond loopback):

     set -a; . $env_file; set +a
     mesh-llm serve --port 9337 --console 3131

   Add --model <model> to serve a language model. Do not add --auto: it joins a
   public mesh. To join a mesh you were invited to, add --join <token> yourself;
   treat that token as sensitive and keep it out of shared shells and logs.

2. In another terminal, check the node:

     sh $here/smoke.sh

   which runs these calls against 127.0.0.1:3131:

     darm_status               node id and state
     darm_context_put          store a small text blob under a namespace
     darm_context_resolve      read it back through its darm://ctx/ reference

   Context namespaces are closed by default: if put is denied, allow the
   namespace in DARM_CTX_POLICY_FILE (see darm/docs/FABRIC-DEPLOY.md).
MSG
