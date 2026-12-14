#!/usr/bin/env bash
# Adversarial tests, round 2 of #690: check_lan evasions, the TLS default pins in check_compose, the target-rename
# path of check_secrets, env.example TLS paths and the deploy guide's host-networking advice. Static: no image is
# built and docker is never run. The check functions are taken from scripts/tests/docker.test.sh itself.
# shellcheck disable=SC2016,SC2329  # literal ${...} and backticks are compose / markdown text; both() is called via clean/flagged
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

clean "the shipped files are clean" both "$cf"
clean "the shipped env.example is clean" check_lan "$ee" "$dd" "$cf"

# --- check_lan: every .env spelling Docker Compose accepts (compose-go dotenv: `export ` prefix, `=` or `:` as the
# delimiter, spaces around the key) publishes the port on that address, so each must be flagged.
for line in 'export WARDENLENS_LAN_ADDR=192.0.2.10' 'WARDENLENS_LAN_ADDR = 192.0.2.10' 'WARDENLENS_LAN_ADDR: 192.0.2.10' \
            'WARDENLENS_LAN_ADDR =192.0.2.10'; do
  { grep -v '^WARDENLENS_LAN_ADDR=' "$ee"; echo "$line"; } >"$tmp/ee"
  flagged "env.example line '$line' (a LAN address) is flagged" check_lan "$tmp/ee" "$dd" "$cf"
done
# Loopback written the ways compose reads as 127.0.0.1 is not a LAN address (false positives, fail closed).
for line in 'WARDENLENS_LAN_ADDR="127.0.0.1"' 'WARDENLENS_LAN_ADDR=127.0.0.1 # loopback until #295'; do
  { grep -v '^WARDENLENS_LAN_ADDR=' "$ee"; echo "$line"; } >"$tmp/ee"
  clean "env.example line '$line' (loopback) is accepted" check_lan "$tmp/ee" "$dd" "$cf"
done

# --- check_compose: the TLS default pins must belong to the right secret, not merely appear on some line.
# Cert and key sources swapped: the key would be mounted at the certificate path.
sed -E 's#^(    file: \$\{WARDENLENS_TLS_)CERT(_FILE_HOST:-/etc/wardenlens/tls/server\.)crt\}$#\1@@\2@@}#;
        s#^(    file: \$\{WARDENLENS_TLS_)KEY(_FILE_HOST:-/etc/wardenlens/tls/server\.)key\}$#\1CERT\2crt}#;
        s#^(    file: \$\{WARDENLENS_TLS_)@@(_FILE_HOST:-/etc/wardenlens/tls/server\.)@@\}$#\1KEY\2key}#' "$cf" >"$tmp/swap"
# Sanity: the mutant differs from the original (the cert secret now names the key file).
if awk '/^  wardenlens_tls_cert:/{getline; exit !/server\.key/}' "$tmp/swap"; then
  flagged "TLS cert and key sources swapped between the two secrets are flagged" both "$tmp/swap"
else bad "swap mutant was not built"; fi
# The real key source is relative (inside the work tree, no ./ prefix); the pinned line sits in an x- extension block
# that compose ignores.
sed -E 's#^    file: \$\{WARDENLENS_TLS_KEY_FILE_HOST:-/etc/wardenlens/tls/server\.key\}$#    file: secrets/server.key#' "$cf" >"$tmp/rel"
printf 'x-pins:\n  a:\n    file: ${WARDENLENS_TLS_KEY_FILE_HOST:-/etc/wardenlens/tls/server.key}\n' >>"$tmp/rel"
flagged "a work-tree TLS key source hidden behind a pin in an x- block is flagged" both "$tmp/rel"
# The key secret takes its content from a variable (compose `content:`), i.e. from .env / the environment.
sed -E 's#^    file: \$\{WARDENLENS_TLS_KEY_FILE_HOST:-/etc/wardenlens/tls/server\.key\}$#    content: ${TLS_PRIVATE_KEY_PEM}#' "$cf" >"$tmp/content"
printf 'x-pins:\n  a:\n    file: ${WARDENLENS_TLS_KEY_FILE_HOST:-/etc/wardenlens/tls/server.key}\n' >>"$tmp/content"
flagged "a TLS key secret sourced with content: from a variable is flagged" both "$tmp/content"

# --- check_secrets: a long-form target rename that puts another secret at a config path.
# The cert secret is declared but never mounted; the key is mounted at /run/secrets/wardenlens_tls_cert.
sed -E 's#^      - wardenlens_tls_cert$#      - source: wardenlens_tls_key\n        target: wardenlens_tls_cert#' "$cf" >"$tmp/tgt"
flagged "the key mounted at the cert path (cert secret declared, never mounted) is flagged" check_secrets "$cc" "$tmp/tgt"

# --- env.example: users copy it to .env, so its TLS paths are the effective defaults; they must be outside the work tree.
for v in './secrets/server.key' 'secrets/server.key' 'server.key'; do
  sed -E "s#^WARDENLENS_TLS_KEY_FILE_HOST=.*#WARDENLENS_TLS_KEY_FILE_HOST=$v#" "$ee" >"$tmp/ee"
  # The only docker.test.sh check that reads env.example is check_lan.
  out="$(check_lan "$tmp/ee" "$dd" "$cf")"
  if [[ -n $out ]]; then ok "env.example TLS key path '$v' is flagged"
  else bad "env.example TLS key path '$v' (inside the work tree) is not flagged by any docker.test.sh check"; fi
done

# --- deploy.md: while the plain-HTTP (#295) note stands, the guide must not tell the reader to make the API listen on
# a LAN address (host networking + a specific LAN api.listen serves plain HTTP to the LAN, passwords included).
if grep -qF 'Until #295 lands' "$dd" && grep -qE 'network_mode: host.*set `api\.listen` to the host.s specific LAN address|set `api\.listen` to the host.s specific LAN address' "$dd"; then
  bad "deploy.md tells host-networking users to set api.listen to a LAN address while the port serves plain HTTP (#295)"
else ok "deploy.md gives no LAN api.listen advice while the #295 note stands"; fi
if grep -qF 'Until #295 lands' "$dd" && grep -qE '^# With `network_mode: host` use a specific LAN address' "$cc"; then
  bad "config.docker.toml tells host-networking users to listen on a LAN address while the port serves plain HTTP (#295)"
else ok "config.docker.toml gives no LAN listen advice while the #295 note stands"; fi
# The host-install way out (the two lines of the bullet that name it) cites ADR 0009 section 8.8's first bullet, not (b), which
# is network_mode: host. (r4: deploy.md may still name 8.8 (b) elsewhere, as the case that is not covered by this guide.)
if grep -A1 -E 'run on the host instead of in Docker' "$dd" | grep -qF '8.8 (b)'; then
  bad "deploy.md cites ADR 0009 section 8.8 (b) (network_mode: host) for a host install"
else ok "the host-install citation matches the ADR"; fi

exit $fail
