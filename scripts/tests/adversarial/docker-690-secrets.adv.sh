#!/usr/bin/env bash
# Adversarial tests for the #690 secret-drift check (check_secrets in scripts/tests/docker.test.sh) and the TLS
# secrets in compose.yaml. Static: no image is built, docker is never run. The function is taken from docker.test.sh
# itself, so these cases follow any change to it.
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
cf=$root/compose.yaml
cc=$root/docs/config.docker.toml

# Load check_secrets (and the helpers check_compose needs) from the real test file.
sed -n '/^has() /p; /^contains() /p; /^ncontains() /p' "$root/scripts/tests/docker.test.sh" >"$tmp/fns.sh"
sed -n '/^check_compose() {/,/^}/p; /^check_secrets() {/,/^}/p; /^compose_shape() {/,/^}/p' "$root/scripts/tests/docker.test.sh" >>"$tmp/fns.sh"
# shellcheck disable=SC1091
. "$tmp/fns.sh"
declare -F check_secrets >/dev/null || { echo "FAIL check_secrets not found in docker.test.sh"; exit 1; }

clean()   { local n=$1 out; shift; out=$("$@" 2>/dev/null); if [[ -z $out ]]; then ok "$n"; else bad "$n: $out"; fi; }
flagged() { local n=$1 out; shift; out=$("$@" 2>/dev/null); if [[ -n $out ]]; then ok "$n"; else bad "$n (nothing flagged)"; fi; }

# Sanity: the shipped pair is clean.
clean "the shipped config and compose.yaml are clean" check_secrets "$cc" "$cf"

# --- vacuity --------------------------------------------------------------------------------------------------------
# (A missing config file makes check_secrets itself pass on the compose paths alone, but the config-dependent mutants in
# docker.test.sh then fail, so the suite is not vacuous; not repeated here.)

# --- fail-open: the mount must be on the wardenlens service ---------------------------------------------------------
# A second service mounts the TLS key; the wardenlens service does not. The config (read by the wardenlens service)
# names /run/secrets/wardenlens_tls_key, so the drift is real.
grep -vxF '      - wardenlens_tls_key' "$cf" \
  | sed -E 's#^(secrets:)$#  sidecar:\n    image: busybox\n    secrets:\n      - wardenlens_tls_key\n\n\1#' >"$tmp/two"
flagged "a TLS key mounted only by another service is flagged" check_secrets "$cc" "$tmp/two"

# --- commented-out mounts and declarations must not count ---------------------------------------------------------
sed -E 's#^      - wardenlens_tls_cert$#      \# - wardenlens_tls_cert#' "$cf" >"$tmp/c1"
flagged "a commented-out mount of the cert is flagged" check_secrets "$cc" "$tmp/c1"
sed -E 's#^  wardenlens_tls_cert:$#  \# wardenlens_tls_cert:#; s#^(    file: \$\{WARDENLENS_TLS_CERT_FILE_HOST.*)#  \#\1#' "$cf" >"$tmp/c2"
flagged "a commented-out declaration of the cert is flagged" check_secrets "$cc" "$tmp/c2"
# A config with the TLS lines indented or quoted differently still names the paths.
sed -E "s#^tls_cert_file = \"(.*)\"#  tls_cert_file='\\1'#" "$cc" >"$tmp/q"
grep -vxF '      - wardenlens_tls_cert' "$cf" >"$tmp/nocert"
flagged "a single-quoted, indented config path whose secret is not mounted is flagged" check_secrets "$tmp/q" "$tmp/nocert"
# A tab-indented commented line in the config is a comment; a trailing comment on an active line is not hiding a path.
printf '\t# x = "/run/secrets/wardenlens_ghost"\n' >"$tmp/tabc"; cat "$cc" >>"$tmp/tabc"
clean "a tab-indented comment naming a path is ignored" check_secrets "$tmp/tabc" "$cf"

# --- valid compose spellings must not be false positives -----------------------------------------------------------
# Long syntax: compose mounts source at /run/secrets/<source> when target is omitted.
sed -E 's#^      - wardenlens_tls_cert$#      - source: wardenlens_tls_cert#' "$cf" >"$tmp/long"
flagged "a long-form mount (- source: NAME) is an error (r4: canonical short form only)" check_secrets "$cc" "$tmp/long"
# Quoted short syntax is the same secret.
sed -E 's#^      - wardenlens_tls_cert$#      - "wardenlens_tls_cert"#' "$cf" >"$tmp/quoted"
flagged "a quoted short-form mount is an error (r4: canonical form only)" check_secrets "$cc" "$tmp/quoted"
# A long-form mount whose target renames the file: the config path /run/secrets/wardenlens_tls_cert no longer exists.
sed -E 's#^      - wardenlens_tls_cert$#      - source: wardenlens_tls_cert\n        target: other_name#' "$cf" >"$tmp/target"
flagged "a long-form mount that renames the target is flagged" check_secrets "$cc" "$tmp/target"

# --- TLS defaults outside every work tree (acceptance criterion 1) --------------------------------------------------
# A relative default resolves against the project directory, i.e. inside the work tree. Neither check may accept it.
for d in 'secrets/server.key' './tls/server.key' 'server.key' 'tls/server.pem'; do
  sed -E "s#WARDENLENS_TLS_KEY_FILE_HOST:-/etc/wardenlens/tls/server.key#WARDENLENS_TLS_KEY_FILE_HOST:-$d#" "$cf" >"$tmp/rel"
  out="$(check_compose "$tmp/rel")$(check_secrets "$cc" "$tmp/rel")"
  if [[ -n $out ]]; then ok "a TLS key default inside the work tree ($d) is flagged"; else bad "a TLS key default inside the work tree ($d) is not flagged"; fi
done
for d in './tls/server.crt' 'server.crt'; do
  sed -E "s#WARDENLENS_TLS_CERT_FILE_HOST:-/etc/wardenlens/tls/server.crt#WARDENLENS_TLS_CERT_FILE_HOST:-$d#" "$cf" >"$tmp/rel"
  out="$(check_compose "$tmp/rel")$(check_secrets "$cc" "$tmp/rel")"
  if [[ -n $out ]]; then ok "a TLS cert default inside the work tree ($d) is flagged"; else bad "a TLS cert default inside the work tree ($d) is not flagged"; fi
done
# TLS key material in the service environment must be flagged like the vault key.
sed -E 's#^( +WARDENLENS_VAULT_KEY_FILE: .*)#\1\n      WARDENLENS_TLS_KEY: x#' "$cf" >"$tmp/envkey"
out="$(check_compose "$tmp/envkey")$(check_secrets "$cc" "$tmp/envkey")"
if [[ -n $out ]]; then ok "TLS key material in the environment is flagged"; else bad "TLS key material in the environment is not flagged"; fi
# A secret sourced from an environment variable (compose secrets.<name>.environment) puts the key in the environment.
sed -E 's#^    file: \$\{WARDENLENS_TLS_KEY_FILE_HOST:-/etc/wardenlens/tls/server.key\}$#    environment: WARDENLENS_TLS_KEY_PEM#' "$cf" >"$tmp/envsrc"
out="$(check_compose "$tmp/envsrc")$(check_secrets "$cc" "$tmp/envsrc")"
if [[ -n $out ]]; then ok "a TLS key secret sourced from the environment is flagged"; else bad "a TLS key secret sourced from the environment is not flagged"; fi

exit $fail
