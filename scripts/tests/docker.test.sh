#!/usr/bin/env bash
# Tooling test for the Docker files (#69): .dockerignore / .gitignore entries, base images pinned by digest, the
# Dockerfile and compose.yaml properties the tickets and ADRs require, and the container entrypoint. Static: no image is
# built and no container started. The checks take file paths, so the mutants below prove each one can fail.
# shellcheck disable=SC2016,SC2329  # literal ${...} is compose text; the check functions are called through expect_clean / expect_flagged
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
# yes NAME CMD...: passes when the command succeeds. no NAME CMD...: passes when it fails.
yes() { local n=$1; shift; if "$@"; then ok "$n"; else bad "$n"; fi; }
no()  { local n=$1; shift; if "$@"; then bad "$n"; else ok "$n"; fi; }

# has FILE FIXED-LINE: the file has a line equal to the text.
has() { grep -qxF -- "$2" "$1"; }
# contains FILE REGEX: some line matches (extended regex).
contains() { grep -qE -- "$2" "$1"; }
# ncontains FILE REGEX: a non-comment line matches (a comment may name what the file avoids).
ncontains() { grep -vE '^[[:space:]]*#' "$1" | grep -qE -- "$2"; }

check_dockerignore() { # FILE -> prints one message per problem
  # Exactly two negations (#289): the files the UI build stage needs from the otherwise excluded docs/ and scripts/.
  local neg
  neg=$(grep -E '^!' "$1" | sort | tr '\n' ' ')
  [[ $neg == '!docs/openapi.json !scripts/ui-build ' ]] || echo "dockerignore exceptions are not exactly !docs/openapi.json and !scripts/ui-build: $neg"
  local f=$1 e
  for e in 'target/' 'spikes/' '.git' '*.secret*' '*.local.*' '/secrets/' '*.key' '.env'; do
    has "$f" "$e" || echo "dockerignore lacks $e"
  done
  for e in '**/secrets/' '**/*.key' '**/*.secret*' '**/*.local.*' '**/.env' '**/.env.*'; do
    has "$f" "$e" || echo "dockerignore lacks the nested form $e"
  done
  for e in 'cameras' 'cameras/' '/cameras' '/cameras/'; do
    has "$f" "$e" && echo "dockerignore excludes the camera catalogue ($e)"
  done
  for e in 'third_party' 'third_party/' '/third_party' '/third_party/' '**/third_party' '*.patch' '**/*.patch' 'third_party/**'; do
    has "$f" "$e" && echo "dockerignore excludes third_party/ (the patched retina) ($e)"
  done
}
check_gitignore() {
  local f=$1 e
  for e in '/secrets/' '*.key'; do has "$f" "$e" || echo "gitignore lacks $e"; done
}
check_dockerfile() {
  local f=$1 line n=0
  # Every external FROM is pinned by a 64-hex sha256 digest; a stage reference (FROM builder) is not external.
  local -a stages=()
  while read -r line; do
    n=$((n + 1))
    # shellcheck disable=SC2206  # intentional word splitting of one FROM line
    local w=($line)
    local img=${w[1]}
    local known=0 s
    for s in "${stages[@]}"; do [[ $img == "$s" ]] && known=1; done
    [[ ${w[2]:-} == AS || ${w[2]:-} == as ]] && stages+=("${w[3]}")
    [[ $known == 1 ]] && continue
    [[ $img =~ @sha256:[0-9a-f]{64}$ ]] || echo "FROM $img is not pinned by digest"
  done < <(grep -E '^FROM ' "$f")
  [[ $n -ge 2 ]] || echo "not a multi-stage build"
  contains "$f" '^FROM nvidia/cuda:12\.9\.1-base-ubuntu24\.04@sha256:[0-9a-f]{64}( |$)' || echo "base image is not nvidia/cuda:12.9.1-base-ubuntu24.04 pinned by digest"
  contains "$f" '^ENV NVIDIA_DRIVER_CAPABILITIES=compute,video,utility$' || echo "NVIDIA_DRIVER_CAPABILITIES missing"
  contains "$f" 'cargo build --release --locked -p wardenlens-cli' || echo "release locked build missing"
  contains "$f" '^COPY cameras( |/ )' || echo "the builder does not copy cameras/ (embedded catalogue)"
  contains "$f" '^COPY third_party( |/ )' || echo "the builder does not copy third_party/ (the patched retina)"
  contains "$f" '^COPY rust-toolchain\.toml ' || echo "rust-toolchain.toml not copied into the builder"
  # The default (last) stage runs as a fixed numeric non-root user.
  local last_user
  last_user=$(grep -E '^USER ' "$f" | tail -n1)
  [[ $last_user =~ ^USER\ [1-9][0-9]*(:[1-9][0-9]*)?$ ]] || echo "the runtime user is not a fixed non-root uid: ${last_user:-none}"
  ncontains "$f" 'curl|wget' && echo "the image must stay curl-free"
  # The UI stage (#289) uses the same pinned Rust image as the builder, and the runtime takes only the built bundle from it.
  local bd ud
  bd=$(sed -nE 's/^FROM rust:[^ ]+@(sha256:[0-9a-f]{64}) AS builder$/\1/p' "$f")
  ud=$(sed -nE 's/^FROM rust:[^ ]+@(sha256:[0-9a-f]{64}) AS ui-build$/\1/p' "$f")
  [[ -n $bd && $bd == "$ud" ]] || echo "the ui-build FROM digest is not the builder's"
  local from_ui
  from_ui=$(grep -E -- '--from=ui-build' "$f")
  [[ $from_ui == 'COPY --from=ui-build /wardenlens-ui-build/target/ui/dist/ /usr/local/share/wardenlens/ui/' ]] \
    || echo "the image must take only --from=ui-build target/ui/dist/ at /usr/local/share/wardenlens/ui/: ${from_ui:-none}"
  awk '/^FROM /{r = ($0 ~ / AS runtime$/)} r && /--from=ui-build/{f=1} END{exit !f}' "$f" \
    || echo "the --from=ui-build copy is not in the runtime stage"
  contains "$f" '^ENTRYPOINT ' || echo "no ENTRYPOINT"
  grep -qiE 'password|secret_key|(^|[^a-z])token=' "$f" && echo "a secret-looking word in the Dockerfile"
  return 0
}
check_compose() {
  local f=$1
  contains "$f" 'restart: unless-stopped' || echo "restart policy missing"
  contains "$f" 'driver: nvidia' || echo "GPU reservation (driver nvidia) missing"
  contains "$f" 'capabilities: \[gpu\]' || echo "GPU capabilities missing"
  contains "$f" '^ +ulimits:' && contains "$f" '^ +nofile:' || echo "ulimits.nofile missing"
  contains "$f" 'max-size:' || echo "logging max-size missing"
  contains "$f" 'test: \["CMD", "wardenlens", "health"\]' || echo "healthcheck is not 'wardenlens health'"
  contains "$f" 'propagation: rslave' || echo "archive bind lacks rslave propagation"
  contains "$f" '^    read_only: true$' || echo "the service rootfs is not read_only"
  contains "$f" '^    stop_grace_period: 15s$' || echo "stop_grace_period 15s missing"
  ncontains "$f" 'privileged:|network_mode: *host' && echo "privileged or host network"
  contains "$f" '^        read_only: true$' || echo "the config mount is not read_only"
  contains "$f" '^ +file: \$\{WARDENLENS_KEY_FILE_HOST:-/etc/wardenlens/key/vault\.key\}$' || echo "key secret source is not \${WARDENLENS_KEY_FILE_HOST:-/etc/wardenlens/key/vault.key}"
  contains "$f" 'WARDENLENS_VAULT_KEY_FILE: /run/secrets/wardenlens_vault_key' || echo "WARDENLENS_VAULT_KEY_FILE missing"
  contains "$f" '^ +- "\$\{WARDENLENS_LAN_ADDR:-127\.0\.0\.1\}:' || echo "the published port is not on \${WARDENLENS_LAN_ADDR:-127.0.0.1}"
  ncontains "$f" '0\.0\.0\.0' && echo "compose.yaml names 0.0.0.0"
  ncontains "$f" '\./secrets|\./.*\.key' && echo "a secret source inside the work tree"
  ncontains "$f" 'WARDENLENS_VAULT_KEY[^_F]|WARDENLENS_VAULT_KEY:|WARDENLENS_VAULT_KEY=' && echo "key material in an environment variable"
  # The secrets: block, the service's mounts and every other service: canonical form only (compose_shape).
  compose_shape "$f"
  grep -vE '^[[:space:]]*#' "$f" | grep 'WARDENLENS_TLS_KEY' | grep -qv 'WARDENLENS_TLS_KEY_FILE_HOST' && echo "TLS key material in an environment variable"
  contains "$f" 'WARDENLENS_HOT_HOST:-/srv/wardenlens/recordings' || echo "hot host default missing"
  contains "$f" 'WARDENLENS_ARCHIVE_HOST:-/srv/wardenlens/archive' || echo "archive host default missing"
  contains "$f" 'target: /var/lib/wardenlens$' || echo "state volume missing"
  return 0
}

# compose_shape COMPOSE (#690): one message per line outside the one canonical form compose.yaml may take for secrets. Not a YAML
# parser: anything it does not recognise is an error, never silence. Canonical form:
#  - the top-level `secrets:` block holds exactly wardenlens_vault_key, wardenlens_tls_cert and wardenlens_tls_key, each as
#    `  <name>:` and then the one line `    file: ${<VAR>:-<absolute default>}` with the pinned variable and default;
#  - the wardenlens service has one `    secrets:` key whose items are the short form `      - <name>`, each of the three once;
#  - no other service has a `secrets:` key; no YAML merge key, anchor or alias, tab indentation or carriage return anywhere.
compose_shape() {
  awk '
    function err(m) { print "compose.yaml line " NR ": " m ": " $0 }
    BEGIN {
      want["wardenlens_vault_key"] = "    file: ${WARDENLENS_KEY_FILE_HOST:-/etc/wardenlens/key/vault.key}"
      want["wardenlens_tls_cert"] = "    file: ${WARDENLENS_TLS_CERT_FILE_HOST:-/etc/wardenlens/tls/server.crt}"
      want["wardenlens_tls_key"] = "    file: ${WARDENLENS_TLS_KEY_FILE_HOST:-/etc/wardenlens/tls/server.key}"
    }
    /^[[:space:]]*(#|$)/ {next}
    /\r/ {err("carriage return")}
    /^\t/ {err("tab indentation")}
    /<<[ ]*:/ {err("YAML merge key")}
    /(^|[ ,[{:-])[&*][A-Za-z0-9_-]+/ {err("YAML anchor or alias")}
    /^[^ \t]/ {
      sec = ""; svc = ""; expect = ""
      if ($0 == "secrets:") { nsec++; sec = "secrets"; next }
      if ($0 == "services:") { sec = "services"; next }
      if ($0 ~ /^["\x27]?(secrets|services)["\x27]?[ ]*:/) err("a secrets or services key not written exactly as secrets: / services:")
      next }
    sec == "secrets" {
      if (expect != "") {
        if ($0 == want[expect]) filed[expect]++; else err("the line after secret " expect " is not its canonical file source")
        expect = ""; next }
      if ($0 ~ /^  [A-Za-z0-9_.-]+:$/) {
        n = substr($0, 3, length($0) - 3)
        if (n in want) { decl[n]++; expect = n } else err("secret " n " is not one of the three secrets")
        next }
      err("a line of the secrets: block outside the canonical form"); next }
    sec == "services" {
      if ($0 ~ /^  [^ ]/) {
        in_sec = 0
        if ($0 ~ /^  [A-Za-z0-9_.-]+:$/) svc = substr($0, 3, length($0) - 3); else { err("a service header outside the canonical form"); svc = "?" }
        next }
      if ($0 ~ /^    [^ ]/) {
        in_sec = 0
        if ($0 ~ /^    ["\x27]?secrets["\x27]?[ ]*:/) {
          if ($0 == "    secrets:" && svc == "wardenlens") { nmount++; in_sec = 1 } else err("a secrets key that is not the canonical one of the wardenlens service")
        }
        next }
      if (in_sec) {
        if ($0 ~ /^      - (wardenlens_vault_key|wardenlens_tls_cert|wardenlens_tls_key)$/) mnt[substr($0, 9)]++; else err("a secret mount outside the short form `- <name>`")
      }
      next }
    END {
      if (nsec != 1) print "compose.yaml has " nsec + 0 " top-level secrets: blocks, not exactly one"
      if (nmount != 1) print "the wardenlens service has " nmount + 0 " secrets: lists, not exactly one"
      for (n in want) {
        if (decl[n] != 1 || filed[n] != 1) print "secret " n " is not declared exactly once at the top level of compose.yaml with its canonical file source"
        if (mnt[n] != 1) print "secret " n " is not mounted exactly once for the service in compose.yaml"
      }
    }' "$1"
}
# check_secrets CONFIG COMPOSE (#690): compose.yaml is in the canonical form (compose_shape), and every /run/secrets/NAME named in
# the config's or compose.yaml's non-comment lines is one of the three secrets it declares and mounts.
check_secrets() {
  local cfg=$1 f=$2 name
  compose_shape "$f"
  local -a names=()
  mapfile -t names < <(cat "$cfg" "$f" | grep -vE '^[[:space:]]*#' | grep -oE '/run/secrets/[A-Za-z0-9_.-]+' | sed 's#^/run/secrets/##' | sort -u)
  [[ ${#names[@]} -gt 0 ]] || echo "no /run/secrets path found in the config or compose.yaml"
  for name in "${names[@]}"; do
    case $name in
      wardenlens_vault_key|wardenlens_tls_cert|wardenlens_tls_key) ;;
      *) echo "secret $name is named in a /run/secrets path but not declared at the top level of compose.yaml" ;;
    esac
  done
  return 0
}
# env_values NAME FILE: the value of each uncommented NAME assignment in a .env file, as Docker Compose reads the spellings
# (`export ` prefix, `=` or `:`, spaces around it): one pair of surrounding quotes or an unquoted ` #...` comment removed.
env_values() {
  grep -vE '^[[:space:]]*#' "$2" | sed -nE "s/^[[:space:]]*(export[[:space:]]+)?$1[[:space:]]*[=:][[:space:]]*//p" \
    | sed -E "s/^\"([^\"]*)\".*/\1/; t; s/^'([^']*)'.*/\1/; t; s/[[:space:]]+#.*//; s/[[:space:]]+\$//"
}
# check_lan ENV_EXAMPLE DEPLOY_MD COMPOSE (#690): while deploy.md carries the #295 note (the port serves plain HTTP), an uncommented
# WARDENLENS_LAN_ADDR in env.example is a loopback address (empty means unset, compose falls back to 127.0.0.1). Always: each
# *_FILE_HOST path in env.example (users copy it to .env) is absolute and equals the default compose.yaml uses.
check_lan() {
  local env=$1 doc=$2 comp=${3:-} v n d
  [[ -n $comp ]] || { echo "check_lan needs the compose.yaml path"; return 0; }
  if grep -qF 'Until #295 lands' "$doc"; then
    while read -r v; do
      [[ -z $v || $v =~ ^127(\.[0-9]{1,3}){3}$ || $v == localhost || $v == '[::1]' ]] || echo "WARDENLENS_LAN_ADDR=$v is not loopback while the port serves plain HTTP (#295)"
    done < <(env_values WARDENLENS_LAN_ADDR "$env")
  fi
  for n in WARDENLENS_TLS_CERT_FILE_HOST WARDENLENS_TLS_KEY_FILE_HOST WARDENLENS_KEY_FILE_HOST; do
    d=$(sed -nE "s#.*\\$\\{$n:-([^}]*)\\}.*#\\1#p" "$comp" | head -n1)
    while read -r v; do
      [[ $v == /* ]] || echo "$n=$v in env.example is not an absolute path"
      [[ $v == "$d" ]] || echo "$n=$v in env.example is not the compose.yaml default ${d:-none}"
    done < <(env_values "$n" "$env")
  done
  return 0
}
# check_lan_advice DEPLOY_MD FILE... (#690): while deploy.md carries the #295 note, no sample, config comment, rustdoc or deploy file
# advises a LAN listener or a LAN publish without naming #295 within 300 characters (comment markers flattened, lines joined).
check_lan_advice() {
  local doc=$1 f flat hit
  shift
  grep -qF 'Until #295 lands' "$doc" || return 0
  for f in "$@"; do
    flat=$(sed -E 's~^[[:space:]]*(//[!/]?|#)[[:space:]]?~~' "$f" | tr '\n' ' ')
    while read -r hit; do
      [[ $hit == *'#295'* ]] || echo "$f advises a LAN address or host networking without naming #295: ${hit:0:100}"
    done < <(grep -oE '.{0,300}(LAN address|LAN api\.listen|LAN listener|network_mode: host).{0,300}' <<<"$flat")
  done
  return 0
}

expect_clean() { local name=$1 out; shift; out=$("$@"); if [[ -z $out ]]; then ok "$name"; else bad "$name: $out"; fi; }
expect_flagged() { local name=$1 pat=$2 out; shift 2; out=$("$@"); if grep -q -- "$pat" <<<"$out"; then ok "$name"; else bad "$name (got: ${out:-nothing})"; fi; }

df=$root/docker/Dockerfile cf=$root/compose.yaml di=$root/.dockerignore gi=$root/.gitignore
expect_clean "the repository .dockerignore has every entry" check_dockerignore "$di"
expect_clean "the repository .gitignore has the secret entries" check_gitignore "$gi"
expect_clean "the Dockerfile is pinned, multi-stage, non-root and curl-free" check_dockerfile "$df"
expect_clean "compose.yaml carries every required setting" check_compose "$cf"
cc=$root/docs/config.docker.toml ee=$root/docker/env.example dd=$root/docs/deploy.md
expect_clean "env.example keeps the published port on loopback while the port serves plain HTTP" check_lan "$ee" "$dd" "$cf"
expect_clean "every /run/secrets path in the config and compose.yaml is a declared, mounted secret" check_secrets "$cc" "$cf"

# Mutants: each check must be able to fail.
for e in '**/secrets/' '**/*.key' '**/*.secret*' '**/*.local.*' '**/.env' '**/.env.*'; do
  grep -vxF -- "$e" "$di" >"$tmp/di"
  expect_flagged "dockerignore without $e is flagged" "nested form" check_dockerignore "$tmp/di"
done
for e in 'target/' 'spikes/' '.git' '*.secret*' '*.local.*' '/secrets/' '*.key' '.env'; do
  grep -vxF -- "$e" "$di" >"$tmp/di"
  expect_flagged "dockerignore without $e is flagged" "lacks" check_dockerignore "$tmp/di"
done
# UI stage mutants (#289).
awk '/ AS ui-build$/ {sub(/@sha256:[0-9a-f]+/, "@sha256:" sprintf("%064d", 1))} {print}' "$df" >"$tmp/df"
expect_flagged "a ui-build digest that differs from the builder's is flagged" "ui-build FROM digest" check_dockerfile "$tmp/df"
sed -E 's#^(COPY --from=ui-build )/wardenlens-ui-build/target/ui/dist/ #\1/wardenlens-ui-build/target/ #' "$df" >"$tmp/df"
expect_flagged "copying more than dist from the ui stage is flagged" "only --from=ui-build" check_dockerfile "$tmp/df"
{ cat "$df"; echo 'COPY --from=ui-build /wardenlens-ui-build/Cargo.toml /x'; } >"$tmp/df"
expect_flagged "a second copy from the ui stage is flagged" "only --from=ui-build" check_dockerfile "$tmp/df"
grep -v -- '--from=ui-build' "$df" >"$tmp/df"
expect_flagged "a runtime without the bundle is flagged" "only --from=ui-build" check_dockerfile "$tmp/df"
grep -vxF -- '!scripts/ui-build' "$di" >"$tmp/di"
expect_flagged "dockerignore without !scripts/ui-build is flagged" "exceptions" check_dockerignore "$tmp/di"
{ cat "$di"; echo '!docs/'; } >"$tmp/di"
expect_flagged "a further dockerignore exception is flagged" "exceptions" check_dockerignore "$tmp/di"
grep -vxF -- '*.key' "$gi" >"$tmp/gi"
expect_flagged "gitignore without *.key is flagged" "lacks" check_gitignore "$tmp/gi"
sed -E 's/@sha256:[0-9a-f]{64}//' "$df" >"$tmp/df"
expect_flagged "an unpinned base is flagged" "not pinned" check_dockerfile "$tmp/df"
awk '/^FROM rust/ && !d {sub(/@sha256:[0-9a-f]+/, ""); d=1} {print}' "$df" >"$tmp/df"
expect_flagged "an unpinned builder is flagged" "rust" check_dockerfile "$tmp/df"
sed -E 's/@sha256:[0-9a-f]{64}/@sha256:abc/' "$df" >"$tmp/df"
expect_flagged "a short digest is flagged" "not pinned" check_dockerfile "$tmp/df"
sed -E 's/12\.9\.1-base-ubuntu24\.04/12.9.1-runtime-ubuntu24.04/' "$df" >"$tmp/df"
expect_flagged "another CUDA base is flagged" "base image" check_dockerfile "$tmp/df"
sed -E 's/^USER 10001:10001$/USER root/' "$df" >"$tmp/df"
expect_flagged "a root runtime is flagged" "non-root" check_dockerfile "$tmp/df"
sed -E 's/^USER 10001:10001$/USER 0/' "$df" >"$tmp/df"
expect_flagged "uid 0 is flagged" "non-root" check_dockerfile "$tmp/df"
grep -v '^COPY cameras' "$df" >"$tmp/df"
expect_flagged "a builder without cameras/ is flagged" "cameras" check_dockerfile "$tmp/df"
{ cat "$di"; echo 'cameras/'; } >"$tmp/di"
expect_flagged "a dockerignore excluding cameras/ is flagged" "camera catalogue" check_dockerignore "$tmp/di"
grep -v '^COPY third_party' "$df" >"$tmp/df"
expect_flagged "a builder without third_party/ is flagged" "third_party" check_dockerfile "$tmp/df"
{ cat "$di"; echo 'third_party/'; } >"$tmp/di"
expect_flagged "a dockerignore excluding third_party/ is flagged" "patched retina" check_dockerignore "$tmp/di"
{ cat "$di"; echo '*.patch'; } >"$tmp/di"
expect_flagged "a dockerignore excluding *.patch is flagged" "patched retina" check_dockerignore "$tmp/di"
sed -E 's/ --locked -p wardenlens-cli/ -p wardenlens-cli/' "$df" >"$tmp/df"
expect_flagged "an unlocked build is flagged" "locked build" check_dockerfile "$tmp/df"
{ cat "$df"; echo 'RUN apt-get install -y curl'; } >"$tmp/df"
expect_flagged "curl in the image is flagged" "curl-free" check_dockerfile "$tmp/df"
sed -E '/^ENV NVIDIA_DRIVER_CAPABILITIES/d' "$df" >"$tmp/df"
expect_flagged "missing driver capabilities are flagged" "NVIDIA_DRIVER_CAPABILITIES" check_dockerfile "$tmp/df"
for pat in 'restart: unless-stopped' 'driver: nvidia' 'nofile:' 'max-size:' 'propagation: rslave' 'stop_grace_period: 15s'; do
  grep -vF -- "$pat" "$cf" >"$tmp/cf"
  expect_flagged "compose without '$pat' is flagged" "missing\|lacks\|nofile\|max-size" check_compose "$tmp/cf"
done
sed -E 's/^    stop_grace_period: 15s$/    stop_grace_period: 10s/' "$cf" >"$tmp/cf"
expect_flagged "a 10 s grace period is flagged" "stop_grace_period" check_compose "$tmp/cf"
grep -vxF '    read_only: true' "$cf" >"$tmp/cf"
expect_flagged "a writable rootfs is flagged although the config mount is read_only" "rootfs" check_compose "$tmp/cf"
sed -E 's/^    restart: unless-stopped$/    restart: unless-stopped\n    privileged: true/' "$cf" >"$tmp/cf"
expect_flagged "privileged is flagged" "privileged" check_compose "$tmp/cf"
sed -E 's/^    restart: unless-stopped$/    restart: unless-stopped\n    network_mode: host/' "$cf" >"$tmp/cf"
expect_flagged "host networking is flagged" "host network" check_compose "$tmp/cf"
sed -E 's/\$\{WARDENLENS_LAN_ADDR:-127\.0\.0\.1\}/0.0.0.0/' "$cf" >"$tmp/cf"
expect_flagged "a 0.0.0.0 publish is flagged" "0.0.0.0" check_compose "$tmp/cf"
sed -E 's#file: \$\{WARDENLENS_KEY_FILE_HOST:-/etc/wardenlens/key/vault.key\}#file: ./secrets/vault.key#' "$cf" >"$tmp/cf"
expect_flagged "a key inside the work tree is flagged" "work tree" check_compose "$tmp/cf"
sed -E 's#test: \["CMD", "wardenlens", "health"\]#test: ["CMD", "curl", "-f", "http://localhost:8080/api/v1/health"]#' "$cf" >"$tmp/cf"
expect_flagged "a curl healthcheck is flagged" "healthcheck" check_compose "$tmp/cf"
sed -E 's#^( +WARDENLENS_VAULT_KEY_FILE: .*)#\1\n      WARDENLENS_VAULT_KEY: x#' "$cf" >"$tmp/cf"
expect_flagged "key material in the environment is flagged" "environment" check_compose "$tmp/cf"
# Secret drift mutants (#690).
{ cat "$cc"; echo 'extra = "/run/secrets/wardenlens_other"'; } >"$tmp/cc"
expect_flagged "a config secret path that compose.yaml does not declare is flagged" "wardenlens_other.*not declared" check_secrets "$tmp/cc" "$cf"
grep -vxF '      - wardenlens_tls_cert' "$cf" >"$tmp/cf"
expect_flagged "a declared secret that the service does not mount is flagged" "wardenlens_tls_cert is not mounted" check_secrets "$cc" "$tmp/cf"
grep -vxF '      - wardenlens_tls_key' "$cf" | grep -vxF '  wardenlens_tls_key:' | grep -v 'WARDENLENS_TLS_KEY_FILE_HOST' >"$tmp/cf"
expect_flagged "a config path whose secret is neither declared nor mounted is flagged" "wardenlens_tls_key is not mounted" check_secrets "$cc" "$tmp/cf"
sed -E 's#^(  wardenlens_tls_key:)$#  wardenlens_unused:\n    file: /etc/wardenlens/tls/unused\n\1#' "$cf" >"$tmp/cf"
expect_flagged "a declared secret nobody mounts is flagged" "wardenlens_unused is not one of the three" check_secrets "$cc" "$tmp/cf"
sed -E 's#WARDENLENS_VAULT_KEY_FILE: /run/secrets/wardenlens_vault_key#&\n      WARDENLENS_X: /run/secrets/wardenlens_env_only#' "$cf" >"$tmp/cf"
expect_flagged "a compose environment secret path that is not declared is flagged" "wardenlens_env_only" check_secrets "$cc" "$tmp/cf"
: >"$tmp/empty"
expect_flagged "files that name no secret are flagged" "no /run/secrets path" check_secrets "$tmp/empty" "$tmp/empty"

for v in 192.0.2.10 0.0.0.0 127.0.0.1.evil.invalid; do
  sed -E "s#^WARDENLENS_LAN_ADDR=.*#WARDENLENS_LAN_ADDR=$v#" "$ee" >"$tmp/ee"
  expect_flagged "an env.example LAN address '$v' is flagged while the plain-HTTP note stands" "not loopback" check_lan "$tmp/ee" "$dd" "$cf"
done
{ cat "$ee"; echo 'WARDENLENS_LAN_ADDR=192.0.2.10'; } >"$tmp/ee"
expect_flagged "a second, uncommented LAN address is flagged" "not loopback" check_lan "$tmp/ee" "$dd" "$cf"
sed -E 's#^WARDENLENS_LAN_ADDR=.*#WARDENLENS_LAN_ADDR=192.0.2.10#' "$ee" >"$tmp/ee"; grep -vF 'Until #295 lands' "$dd" >"$tmp/dd"
expect_clean "a LAN address is accepted once deploy.md no longer carries the #295 note" check_lan "$tmp/ee" "$tmp/dd" "$cf"
# TLS default and secret-source mutants (#690).
for d in 'secrets/server.key' './tls/server.key' 'server.key' 'tls/server.pem' '/etc/wardenlens/tls/other.key'; do
  sed -E "s#WARDENLENS_TLS_KEY_FILE_HOST:-/etc/wardenlens/tls/server.key#WARDENLENS_TLS_KEY_FILE_HOST:-$d#" "$cf" >"$tmp/cf"
  expect_flagged "a TLS key default '$d' is flagged" "secret wardenlens_tls_key is not declared exactly once" check_compose "$tmp/cf"
done
for d in './tls/server.crt' 'server.crt' 'tls/server.pem'; do
  sed -E "s#WARDENLENS_TLS_CERT_FILE_HOST:-/etc/wardenlens/tls/server.crt#WARDENLENS_TLS_CERT_FILE_HOST:-$d#" "$cf" >"$tmp/cf"
  expect_flagged "a TLS cert default '$d' is flagged" "secret wardenlens_tls_cert is not declared exactly once" check_compose "$tmp/cf"
done
sed -E 's#^( +WARDENLENS_VAULT_KEY_FILE: .*)#\1\n      WARDENLENS_TLS_KEY: x#' "$cf" >"$tmp/cf"
expect_flagged "TLS key material in the environment is flagged" "TLS key material" check_compose "$tmp/cf"
sed -E 's#^    file: \$\{WARDENLENS_TLS_KEY_FILE_HOST:-/etc/wardenlens/tls/server.key\}$#    environment: WARDENLENS_TLS_KEY_PEM#' "$cf" >"$tmp/cf"
expect_flagged "a TLS key secret sourced with environment: is flagged" "secret wardenlens_tls_key is not declared exactly once" check_compose "$tmp/cf"
# check_secrets: comments, the service scope and the long and quoted forms.
{ echo '# x = "/run/secrets/ghost"'; cat "$cc"; } >"$tmp/cc"
expect_clean "a config comment naming a /run/secrets path is ignored" check_secrets "$tmp/cc" "$cf"
grep -vxF '      - wardenlens_tls_key' "$cf" | sed -E 's#^(    healthcheck:)$#    ports:\n      - wardenlens_tls_key\n\1#' >"$tmp/cf"
expect_flagged "a list item under another key of the service is not a mount" "wardenlens_tls_key is not mounted" check_secrets "$cc" "$tmp/cf"
grep -vxF '      - wardenlens_tls_key' "$cf" | sed -E 's#^(secrets:)$#  sidecar:\n    image: busybox\n    secrets:\n      - wardenlens_tls_key\n\n\1#' >"$tmp/cf"
expect_flagged "a TLS key mounted only by another service is flagged" "wardenlens_tls_key is not mounted" check_secrets "$cc" "$tmp/cf"
sed -E 's#^      - wardenlens_tls_cert$#      - source: wardenlens_tls_cert#' "$cf" >"$tmp/cf"
expect_flagged "a long-form mount is an error (canonical short form only)" "outside the short form" check_secrets "$cc" "$tmp/cf"
sed -E 's#^      - wardenlens_tls_cert$#      - source: wardenlens_tls_cert\n        target: other#' "$cf" >"$tmp/cf"
expect_flagged "a long-form mount that renames the target is flagged" "wardenlens_tls_cert is not mounted" check_secrets "$cc" "$tmp/cf"
sed -E 's#^      - wardenlens_tls_cert$#      - "wardenlens_tls_cert"#' "$cf" >"$tmp/cf"
expect_flagged "a quoted short-form mount is an error" "outside the short form" check_secrets "$cc" "$tmp/cf"

# check_lan spellings and env.example paths (#690 r3).
lan() { { grep -v '^WARDENLENS_LAN_ADDR=' "$ee"; printf '%s\n' "$1"; } >"$tmp/ee"; }
for line in 'export WARDENLENS_LAN_ADDR=192.0.2.10' 'WARDENLENS_LAN_ADDR = 192.0.2.10' 'WARDENLENS_LAN_ADDR: 192.0.2.10' \
            'WARDENLENS_LAN_ADDR =192.0.2.10' '  WARDENLENS_LAN_ADDR="192.0.2.10"' "WARDENLENS_LAN_ADDR='192.0.2.10' # x"; do
  lan "$line"; expect_flagged "env.example line '$line' is flagged" "not loopback" check_lan "$tmp/ee" "$dd" "$cf"
done
for line in 'WARDENLENS_LAN_ADDR="127.0.0.1"' 'WARDENLENS_LAN_ADDR=127.0.0.1 # loopback until #295' 'export WARDENLENS_LAN_ADDR = localhost' \
            '# WARDENLENS_LAN_ADDR=192.0.2.10'; do
  lan "$line"; expect_clean "env.example line '$line' is accepted" check_lan "$tmp/ee" "$dd" "$cf"
done
for v in './secrets/server.key' 'secrets/server.key' 'server.key' '/etc/wardenlens/tls/other.key'; do
  sed -E "s#^WARDENLENS_TLS_KEY_FILE_HOST=.*#WARDENLENS_TLS_KEY_FILE_HOST=$v#" "$ee" >"$tmp/ee"
  expect_flagged "env.example TLS key path '$v' is flagged" "WARDENLENS_TLS_KEY_FILE_HOST=" check_lan "$tmp/ee" "$dd" "$cf"
done
sed -E 's#^WARDENLENS_TLS_CERT_FILE_HOST=.*#WARDENLENS_TLS_CERT_FILE_HOST=certs/server.crt#' "$ee" >"$tmp/ee"
expect_flagged "env.example TLS cert path inside the work tree is flagged" "WARDENLENS_TLS_CERT_FILE_HOST=" check_lan "$tmp/ee" "$dd" "$cf"
sed -E 's#^WARDENLENS_KEY_FILE_HOST=.*#WARDENLENS_KEY_FILE_HOST=secrets/vault.key#' "$ee" >"$tmp/ee"
expect_flagged "env.example vault key path inside the work tree is flagged" "WARDENLENS_KEY_FILE_HOST=" check_lan "$tmp/ee" "$dd" "$cf"
# Each TLS default belongs to its own secret; the source forms; an x- block is not a pin.
sed -E 's#^(    file: \$\{WARDENLENS_TLS_)CERT(_FILE_HOST:-/etc/wardenlens/tls/server\.)crt\}$#\1@@\2@@}#;
        s#^(    file: \$\{WARDENLENS_TLS_)KEY(_FILE_HOST:-/etc/wardenlens/tls/server\.)key\}$#\1CERT\2crt}#;
        s#^(    file: \$\{WARDENLENS_TLS_)@@(_FILE_HOST:-/etc/wardenlens/tls/server\.)@@\}$#\1KEY\2key}#' "$cf" >"$tmp/cf"
expect_flagged "swapped cert and key sources are flagged" "secret wardenlens_tls_cert is not declared exactly once" check_compose "$tmp/cf"
sed -E 's#^    file: \$\{WARDENLENS_TLS_KEY_FILE_HOST:-/etc/wardenlens/tls/server\.key\}$#    file: secrets/server.key#' "$cf" >"$tmp/cf"
printf 'x-pins:\n  a:\n    file: ${WARDENLENS_TLS_KEY_FILE_HOST:-/etc/wardenlens/tls/server.key}\n' >>"$tmp/cf"
expect_flagged "a relative key source behind a pin in an x- block is flagged" "secret wardenlens_tls_key is not declared exactly once" check_compose "$tmp/cf"
sed -E 's#^    file: \$\{WARDENLENS_TLS_KEY_FILE_HOST:-/etc/wardenlens/tls/server\.key\}$#    content: ${TLS_PRIVATE_KEY_PEM}#' "$cf" >"$tmp/cf"
expect_flagged "a TLS key secret sourced with content: is flagged" "secret wardenlens_tls_key is not declared exactly once" check_compose "$tmp/cf"
sed -E 's#^    file: \$\{WARDENLENS_KEY_FILE_HOST:-/etc/wardenlens/key/vault\.key\}$#    environment: VAULT_KEY_PEM#' "$cf" >"$tmp/cf"
expect_flagged "a vault key secret sourced with environment: is flagged" "secret wardenlens_vault_key is not declared exactly once" check_compose "$tmp/cf"
# check_secrets: source and target names are kept apart.
sed -E 's#^      - wardenlens_tls_cert$#      - source: wardenlens_tls_key\n        target: wardenlens_tls_cert#' "$cf" >"$tmp/cf"
expect_flagged "the key mounted at the cert path is flagged" "wardenlens_tls_cert is not mounted" check_secrets "$cc" "$tmp/cf"
sed -E 's#^      - wardenlens_tls_cert$#      - source: wardenlens_tls_cert\n        target: /run/secrets/wardenlens_tls_cert#' "$cf" >"$tmp/cf"
expect_flagged "a long-form mount with its own path as target is an error" "outside the short form" check_secrets "$cc" "$tmp/cf"
sed -E 's#^      - wardenlens_tls_cert$#      - source: wardenlens_tls_cert\n        target: /elsewhere/cert#' "$cf" >"$tmp/cf"
expect_flagged "a long-form mount at another path is flagged" "wardenlens_tls_cert is not mounted" check_secrets "$cc" "$tmp/cf"

# The security auditor's YAML spellings (r3 m1 to m7) and the canonical-form rule (#690 r4). Each builds a compose.yaml whose secret
# the awk parsers of earlier rounds did not see; compose_shape reports a non-canonical line instead.
vl='    file: ${WARDENLENS_KEY_FILE_HOST:-/etc/wardenlens/key/vault.key}'
kl='    file: ${WARDENLENS_TLS_KEY_FILE_HOST:-/etc/wardenlens/tls/server.key}'
shape_mut() { # NAME PATTERN ORIGINAL-LINE REPLACEMENT [APPENDED-TEXT]: replace the line, append text
  awk -v o="$3" -v r="$4" '$0 == o {print r; next} {print}' "$cf" >"$tmp/cf"
  printf '%s' "${5:-}" >>"$tmp/cf"
  if cmp -s "$cf" "$tmp/cf"; then bad "$1 (mutant not built)"; else expect_flagged "$1" "$2" check_secrets "$cc" "$tmp/cf"; fi
}
pin_vault=$'x-pins:\n  a:\n'"$vl"$'\n'
shape_mut "m1: a flow-mapping vault key source, pin in an x- block, is flagged" "wardenlens_vault_key" "  wardenlens_vault_key:" "  wardenlens_vault_key: {file: secrets/vault.key}" "$pin_vault"
shape_mut "m2: a vault key source by merge key, pin in an x- block, is flagged" "merge key" "$vl" $'    <<: *vk' $'x-v: &vk\n  file: secrets/vault.key\n'"$pin_vault"
shape_mut "m3: 'file :' with an extra key is flagged" "canonical file source" "$kl" $'    file : secrets/server.key\n    x-n: 1'
shape_mut "m4: a multi-line scalar source is flagged" "canonical" "$kl" $'    x-n: 1\n    file:\n      secrets/server.key'
shape_mut "m5: a folded scalar source is flagged" "canonical" "$kl" $'    file: >-\n      secrets/server.key'
sed -E 's/$/\r/' "$cf" >"$tmp/cf"
expect_flagged "m6: a CRLF compose.yaml is flagged" "carriage return" check_secrets "$cc" "$tmp/cf"
shape_mut "m7: a TLS key source by merge key and a name: line is flagged" "merge key" "$kl" $'    <<: *tk\n    name: wardenlens_tls_key' $'x-t: &tk\n  file: secrets/server.key\n'
shape_mut "a quoted key \"file\": is flagged" "canonical file source" "$kl" '    "file": secrets/server.key'
shape_mut "a nested default is flagged" "canonical file source" "$kl" '    file: ${WARDENLENS_TLS_KEY_FILE_HOST:-${UNSET:-secrets/server.key}}'
shape_mut "a colon-less default is flagged" "canonical file source" "$kl" '    file: ${WARDENLENS_TLS_KEY_FILE_HOST-secrets/server.key}'
shape_mut "a \$PWD source is flagged" "canonical file source" "$kl" '    file: ${PWD}/secrets/server.key'
shape_mut "a quoted secrets: key is flagged" "services key not written\|secrets or services key" "services:" '"services":'
shape_mut "an extra secret is flagged" "wardenlens_extra is not one of the three" "  wardenlens_tls_cert:" $'  wardenlens_extra:\n    file: ${WARDENLENS_EXTRA_HOST:-/etc/wardenlens/x}\n  wardenlens_tls_cert:'
shape_mut "a secrets key on another service is flagged" "not the canonical one" "    cap_drop: [ALL]" $'    cap_drop: [ALL]\n    secrets: [wardenlens_tls_key]'
shape_mut "a flow secrets list on the service is flagged" "not the canonical one" "    secrets:" "    secrets: [wardenlens_vault_key, wardenlens_tls_cert, wardenlens_tls_key]"
shape_mut "a mount listed twice is flagged" "not mounted exactly once" "      - wardenlens_tls_key" $'      - wardenlens_tls_key\n      - wardenlens_tls_key'
shape_mut "a YAML anchor anywhere is flagged" "anchor or alias" "services:" "services:" $'x-a: &a\n  k: v\n'
# The LAN advice sweep: every file that carries LAN advice names #295 near it; removing it from any one is flagged.
advice=("$root/docs/deploy.md" "$root/docs/config.example.toml" "$root/docs/config.docker.toml" "$cf" "$ee" "$root"/docker/Dockerfile "$root"/docker/entrypoint.sh "$root"/crates/wardenlens-core/src/config/*.rs)
expect_clean "no config sample, rustdoc or deploy file advises a LAN listener or LAN publish without #295" check_lan_advice "$dd" "${advice[@]}"
for f in docs/config.example.toml compose.yaml crates/wardenlens-core/src/config/mod.rs docs/config.docker.toml; do
  sed 's/#295/#NNN/g' "$root/$f" >"$tmp/adv.txt"
  expect_flagged "$f without #295 is flagged" "without naming #295" check_lan_advice "$dd" "$tmp/adv.txt"
done
printf '# publish the port to a single host LAN address in the compose file.\n' >"$tmp/adv.txt"
expect_flagged "the old config.example.toml advice is flagged" "without naming #295" check_lan_advice "$dd" "$tmp/adv.txt"
expect_clean "the sweep is off once deploy.md no longer carries the #295 note" check_lan_advice "$tmp/dd" "$tmp/adv.txt"
lan 'WARDENLENS_LAN_ADDR='; expect_clean "an empty WARDENLENS_LAN_ADDR is loopback to compose (:- treats empty as unset)" check_lan "$tmp/ee" "$dd" "$cf"
expect_flagged "check_lan without the compose path is an error" "needs the compose" check_lan "$ee" "$dd"

# If Docker Compose is installed, it must accept the file and resolve the defaults safely (no daemon needed).
if command -v docker >/dev/null && docker compose version >/dev/null 2>&1; then
  if resolved=$(env -i PATH="$PATH" HOME="$tmp" docker compose --project-directory "$root" --env-file /dev/null -f "$cf" config 2>&1); then
    ok "docker compose config accepts compose.yaml"
  else
    bad "docker compose config: $resolved"
  fi
  yes "the port defaults to 127.0.0.1" grep -q 'host_ip: 127.0.0.1' <<<"$resolved"
  yes "the key source defaults to /etc/wardenlens/key/vault.key" grep -q '/etc/wardenlens/key/vault.key' <<<"$resolved"
  yes "the TLS cert source defaults to /etc/wardenlens/tls/server.crt" grep -q '/etc/wardenlens/tls/server.crt' <<<"$resolved"
  yes "the TLS key source defaults to /etc/wardenlens/tls/server.key" grep -q '/etc/wardenlens/tls/server.key' <<<"$resolved"
  no "the resolved config never names 0.0.0.0" grep -q '0\.0\.0\.0' <<<"$resolved"
else
  echo "skip docker compose config (docker compose is not installed)"
fi

# The entrypoint: the key path is the config's secrets.key_file; check-key first, serve only when it passes.
ep=$root/docker/entrypoint.sh
mkdir -p "$tmp/bin"
cat >"$tmp/bin/wardenlens" <<'STUB'
#!/bin/sh
echo "$*" >>"$STUB_LOG"
case "$1 $2" in
  "config check")
    [ "${STUB_CONFIG:-ok}" = ok ] || exit 1
    printf 'listen: 0.0.0.0:8080\nkey_file: %s\n' "${STUB_KEY-/run/secrets/k}" ;;
  "vault check-key") [ "${STUB_CHECK:-ok}" = ok ] || exit 1 ;;
esac
exit 0
STUB
chmod +x "$tmp/bin/wardenlens"
run_ep() { : >"$tmp/log"; env -i PATH="$tmp/bin:/usr/bin:/bin" STUB_LOG="$tmp/log" "$@" sh "$ep" serve 2>/dev/null; }
run_ep_args() { : >"$tmp/log"; env -i PATH="$tmp/bin:/usr/bin:/bin" STUB_LOG="$tmp/log" sh "$ep" "$@" >/dev/null 2>&1; }
logged() { [[ $(cat "$tmp/log") == "$1" ]]; }
yes "the entrypoint starts with a good key" run_ep WARDENLENS_VAULT_KEY_FILE=/run/secrets/k
yes "the entrypoint checks the configured key, then serves" logged $'config check\nvault check-key /run/secrets/k\nserve'
yes "the key path comes from the config when the variable is unset" run_ep
yes "check-key got the config's path" logged $'config check\nvault check-key /run/secrets/k\nserve'
no "a refused key makes the entrypoint fail" run_ep WARDENLENS_VAULT_KEY_FILE=/run/secrets/k STUB_CHECK=bad
yes "a refused key stops before serve" logged $'config check\nvault check-key /run/secrets/k'
no "a config that differs from WARDENLENS_VAULT_KEY_FILE is refused" run_ep WARDENLENS_VAULT_KEY_FILE=/run/secrets/other
yes "nothing was checked or served on drift" logged 'config check'
no "an invalid config stops the entrypoint" run_ep STUB_CONFIG=bad
yes "an invalid config stops before check-key" logged 'config check'
no "no key_file line stops the entrypoint" run_ep STUB_KEY=
yes "an empty key path is never checked" logged 'config check'
# refuses EP ARGS...: the entrypoint exits non-zero and runs nothing.
refuses() { local e=$1; shift; : >"$tmp/log"; ! env -i PATH="$tmp/bin:/usr/bin:/bin" STUB_LOG="$tmp/log" sh "$e" "$@" >/dev/null 2>&1 && [[ ! -s $tmp/log ]]; }
yes "a forwarded --config is refused" refuses "$ep" --config /other.toml serve
yes "a forwarded --config=PATH is refused" refuses "$ep" serve --config=/other.toml
# Mutant: the same entrypoint without the refusal loop must be flagged.
sed '/^for arg in/,/^done$/d' "$ep" >"$tmp/ep-mutant.sh"
no "an entrypoint without the --config refusal is flagged" refuses "$tmp/ep-mutant.sh" --config /other.toml serve
yes "an argument merely containing config is accepted" run_ep_args config check
yes "the entrypoint is executable" test -x "$ep"

exit $fail
