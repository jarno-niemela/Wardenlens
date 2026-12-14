#!/usr/bin/env bash
# Adversarial tests, round 3 of #690: YAML spellings that compose reads but the awk parsers of check_compose and
# check_secrets do not (space before the colon, quoted keys, flow mappings), nested and colon-less defaults, and LAN advice
# left in the config samples. Static: no image is built and docker is never run. The check functions are taken from
# scripts/tests/docker.test.sh itself.
# shellcheck disable=SC2016,SC2329  # literal ${...} is compose text; both() is called via clean/flagged
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
cf=$root/compose.yaml
cc=$root/docs/config.docker.toml
ee=$root/docker/env.example
dd=$root/docs/deploy.md

sed -n '/^has() /p; /^contains() /p; /^ncontains() /p' "$root/scripts/tests/docker.test.sh" >"$tmp/fns.sh"
sed -n '/^check_compose() {/,/^}/p; /^check_secrets() {/,/^}/p; /^check_lan() {/,/^}/p; /^compose_shape() {/,/^}/p; /^env_values() {/,/^}/p; /^check_lan_advice() {/,/^}/p' "$root/scripts/tests/docker.test.sh" >>"$tmp/fns.sh"
# shellcheck disable=SC1091
. "$tmp/fns.sh"
for fn in check_compose check_secrets check_lan; do
  declare -F "$fn" >/dev/null || { echo "FAIL $fn not found in docker.test.sh"; exit 1; }
done

clean()   { local n=$1 out; shift; out=$("$@" 2>/dev/null); if [[ -z $out ]]; then ok "$n"; else bad "$n: $out"; fi; }
flagged() { local n=$1 out; shift; out=$("$@" 2>/dev/null); if [[ -n $out ]]; then ok "$n"; else bad "$n (nothing flagged)"; fi; }
both()    { check_compose "$1"; check_secrets "$cc" "$1"; }
# differs ORIG MUTANT: the mutant was actually built (sed matched).
differs() { ! cmp -s "$1" "$2"; }

clean "the shipped files are clean" both "$cf"

key_line='^    file: \$\{WARDENLENS_TLS_KEY_FILE_HOST:-/etc/wardenlens/tls/server\.key\}$'
vault_line='^    file: \$\{WARDENLENS_KEY_FILE_HOST:-/etc/wardenlens/key/vault\.key\}$'
pin_vault=$'x-pins:\n  a:\n    file: ${WARDENLENS_KEY_FILE_HOST:-/etc/wardenlens/key/vault.key}\n'

# --- check_compose: a TLS key source written so the awk parser skips it. YAML (and compose) read `file : x` and `"file": x`
# as the key `file`; a `name:` line keeps declared_secret satisfied.
sed -E "s#$key_line#    file : secrets/server.key\n    name: wardenlens_tls_key#" "$cf" >"$tmp/sp"
differs "$cf" "$tmp/sp" || bad "space-colon mutant not built"
flagged "a work-tree TLS key source written 'file : ...' (space before the colon) is flagged" both "$tmp/sp"
sed -E "s#$key_line#    \"file\": secrets/server.key\n    name: wardenlens_tls_key#" "$cf" >"$tmp/qk"
differs "$cf" "$tmp/qk" || bad "quoted-key mutant not built"
flagged "a work-tree TLS key source written '\"file\": ...' (quoted key) is flagged" both "$tmp/qk"

# --- check_compose: the vault key has no declared-source check, so a flow mapping or a quoted key hides its source and
# the line-contains pin is met by an x- block compose ignores (the r2 x-pins evasion, still open for the vault key).
awk -v pat="$vault_line" '
  /^  wardenlens_vault_key:$/ {print "  wardenlens_vault_key: {file: secrets/vault.key}"; skip = 1; next}
  skip && /^    / {next}
  {skip = 0; print}' "$cf" >"$tmp/vflow"
printf '%s' "$pin_vault" >>"$tmp/vflow"
differs "$cf" "$tmp/vflow" || bad "vault flow mutant not built"
flagged "a work-tree vault key source in a flow mapping, pin hidden in an x- block, is flagged" both "$tmp/vflow"
sed -E "s#$vault_line#    \"file\": secrets/vault.key#" "$cf" >"$tmp/vq"
printf '%s' "$pin_vault" >>"$tmp/vq"
differs "$cf" "$tmp/vq" || bad "vault quoted-key mutant not built"
flagged "a work-tree vault key source with a quoted key, pin hidden in an x- block, is flagged" both "$tmp/vq"

# --- check_secrets: a long-form target the awk parser skips. compose mounts the cert at /elsewhere/cert, so nothing is at
# /run/secrets/wardenlens_tls_cert where the config looks.
for t in '"target": /elsewhere/cert' 'target : /elsewhere/cert' "'target': /elsewhere/cert"; do
  sed -E "s#^      - wardenlens_tls_cert\$#      - source: wardenlens_tls_cert\n        $t#" "$cf" >"$tmp/tg"
  differs "$cf" "$tmp/tg" || bad "target mutant '$t' not built"
  flagged "a long-form mount with '$t' (the cert not at its /run/secrets path) is flagged" check_secrets "$cc" "$tmp/tg"
done

# --- check_compose: "no file source is relative to the work tree" for any other secret. A nested default, a colon-less
# default and $PWD all resolve inside the work tree when compose runs from the checkout.
for src in '${WARDENLENS_EXTRA_HOST:-${UNSET_X:-secrets/extra.key}}' '${WARDENLENS_EXTRA_HOST-secrets/extra.key}' \
           '${PWD}/secrets/extra.key' '$PWD/secrets/extra.key'; do
  sed -E "s#^(  wardenlens_tls_cert:)\$#  wardenlens_extra:\n    file: $src\n\1#; s#^(      - wardenlens_tls_key)\$#\1\n      - wardenlens_extra#" "$cf" >"$tmp/ex"
  differs "$cf" "$tmp/ex" || bad "extra-secret mutant '$src' not built"
  flagged "an extra secret sourced from '$src' (inside the work tree) is flagged" both "$tmp/ex"
done

# --- Fail-closed spellings that should stay flagged (coverage worth keeping).
sed -E 's/$/\r/' "$cf" >"$tmp/crlf"
flagged "a CRLF compose.yaml is not silently accepted" both "$tmp/crlf"
{ grep -v '^WARDENLENS_LAN_ADDR=' "$ee"; printf 'WARDENLENS_LAN_ADDR=192.0.2.10\r\n'; } >"$tmp/ee"
flagged "a CRLF LAN address line in env.example is flagged" check_lan "$tmp/ee" "$dd" "$cf"
{ grep -v '^WARDENLENS_LAN_ADDR=' "$ee"; printf '\texport\tWARDENLENS_LAN_ADDR\t=\t192.0.2.10\n'; } >"$tmp/ee"
flagged "a tab-separated export LAN address line in env.example is flagged" check_lan "$tmp/ee" "$dd" "$cf"
sed -E 's#^  wardenlens_tls_key:$#  wardenlens_tls_key: {file: secrets/server.key}#' "$cf" | grep -vF '${WARDENLENS_TLS_KEY_FILE_HOST:-' >"$tmp/kflow"
flagged "a TLS key source in a flow mapping is flagged" both "$tmp/kflow"
printf 'x-k: &k\n  file: secrets/server.key\n' >"$tmp/alias"
sed -E 's#^  wardenlens_tls_key:$#  wardenlens_tls_key: *k#' "$cf" | grep -vF '${WARDENLENS_TLS_KEY_FILE_HOST:-' >>"$tmp/alias"
flagged "a TLS key source through a YAML alias is flagged" both "$tmp/alias"

# --- Samples: while the #295 note stands, no config sample tells the reader to put the API on a LAN address.
if grep -qF 'Until #295 lands' "$dd" \
   && tr '\n' ' ' <"$root/docs/config.example.toml" | grep -qE 'publish the #? *port to a single host LAN address'; then
  bad "docs/config.example.toml tells Docker users to publish the port on a host LAN address while the port serves plain HTTP (#295)"
else ok "docs/config.example.toml gives no LAN publish advice while the #295 note stands"; fi
# deploy.md says host networking "needs a LAN listener"; ADR 0009 section 8.8 (b) is network_mode: host with a loopback
# api.listen (behind tailscale serve), which needs no LAN listener.
if grep -qF 'network_mode: host`: it needs a LAN listener' "$dd" \
   && grep -qE '\(b\) `network_mode: host` with `api\.listen = "127\.0\.0\.1' "$root"/docs/adr/0009-*.md; then
  bad "deploy.md says network_mode: host needs a LAN listener; ADR 0009 section 8.8 (b) pairs it with a loopback api.listen"
else ok "deploy.md's host-networking reason agrees with ADR 0009 section 8.8 (b)"; fi

exit $fail
