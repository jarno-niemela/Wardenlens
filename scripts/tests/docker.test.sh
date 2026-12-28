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
  contains "$f" '^    user: "\$\{WARDENLENS_UID:-10001\}:\$\{WARDENLENS_GID:-10001\}"$' || echo "the service user is not \${WARDENLENS_UID:-10001}:\${WARDENLENS_GID:-10001} (the pinned TLS probe must run as the service uid)"
  # The probe fails with "pinned leaf mismatch" until the server reloads a rotated certificate (up to the 60 s poll, ADR 0009 8.6),
  # so interval x retries must exceed 60 s or a rotation restarts the container (ADR 0016 Decision 4a, obligation 6).
  local hi hr
  hi=$(sed -nE 's/^      interval: ([0-9]+)s *$/\1/p' "$f"); hr=$(sed -nE 's/^      retries: ([0-9]+) *$/\1/p' "$f")
  [[ $hi =~ ^[0-9]+$ && $hr =~ ^[0-9]+$ ]] && (( hi * hr > 60 )) || echo "healthcheck interval x retries (${hi:-?}s x ${hr:-?}) does not exceed 60 s"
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

# stage_text DOCKERFILE STAGE: the instructions of one stage, FROM included: comments dropped, continuation lines joined, runs of spaces made one.
stage_text() {
  grep -vE '^[[:space:]]*#' "$1" | sed -e ':a' -e '/\\$/{N;s/\\\n//;ba}' | awk -v want="$2" '/^FROM /{s = ($NF == want)} s' | tr -s ' '
}
# check_decoder DOCKERFILE ADR (#817, ADR 0017 section 2): the pinned ffmpeg, checked before it is unpacked, built with the configure line of the ADR, at the
# path of the ADR, of root, with its licence, in the stage that the service image and the self-test image start from. The lines are compared whole: another
# way to write one is flagged and needs a look. A new version is entered here and in the Dockerfile (docs/deploy.md, "Updating ffmpeg").
check_decoder() {
  local f=$1 adr=$2 version=8.1.4 sha=8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac
  local stage line n check build digest flags want from
  stage=$(stage_text "$f" ffmpeg-build)
  [[ -n $stage ]] || { echo "there is no ffmpeg-build stage"; return 0; }
  digest=$(sed -nE 's/^FROM (rust:[^ ]+) AS builder$/\1/p' "$f")
  [[ -n $digest && $(head -n1 <<<"$stage") == "FROM $digest AS ffmpeg-build" ]] || echo "the ffmpeg-build stage does not start from the builder's image"
  grep -qxF "ENV FFMPEG_VERSION=$version FFMPEG_SHA256=$sha" <<<"$stage" || echo "the ffmpeg version or sha256 is not the pinned one ($version, $sha)"
  [[ $(ncount "$f" 'FFMPEG_VERSION=') == 1 && $(ncount "$f" 'FFMPEG_SHA256=') == 1 ]] || echo "the ffmpeg pin is not set exactly once"
  grep -qE '^ARG |^ONBUILD |^SHELL |^COPY ' <<<"$stage" && echo "the ffmpeg-build stage has an ARG, ONBUILD, SHELL or COPY"
  grep -qxF 'RUN apt-get update && apt-get install -y --no-install-recommends make nasm xz-utils && rm -rf /var/lib/apt/lists/*' <<<"$stage" \
    || echo "the ffmpeg-build stage does not install exactly make, nasm and xz-utils (ADR 0017 Owner action 1)"
  # The one download, then the check and the unpacking in one instruction, then the build.
  # shellcheck disable=SC2016
  { line='ADD https://ffmpeg.org/releases/ffmpeg-${FFMPEG_VERSION}.tar.xz ffmpeg.tar.xz'
    check='RUN echo "${FFMPEG_SHA256} ffmpeg.tar.xz" | sha256sum --check --strict - && mkdir src && tar -xJf ffmpeg.tar.xz -C src --strip-components=1'; }
  [[ $(grep -c '^ADD ' <<<"$stage") == 1 ]] && grep -qxF -- "$line" <<<"$stage" || echo "the ffmpeg source is not downloaded exactly once from ffmpeg.org"
  grep -qxF -- "$check" <<<"$stage" || echo "the ffmpeg source is not checked with sha256sum before it is unpacked"
  [[ $(grep -cE '(^|[^a-z.])(tar|unxz|xz) ' <<<"$stage") == 1 ]] || echo "the ffmpeg source is unpacked in more than the one place that checks it"
  flags=$(awk '/^\.\/configure /{c = 1} /^make ffmpeg$/{c = 0} c' "$adr" | sed 's/\\$//' | tr -s ' \n' ' ' | sed 's/ $//')
  build=$(grep -E '^RUN cd src ' <<<"$stage")
  # shellcheck disable=SC2016
  [[ -n $flags && $build == "RUN cd src && $flags && make -j\"\$(nproc)\" ffmpeg" ]] || echo "the ffmpeg configure line is not that of ADR 0017 Appendix A"
  [[ $(grep -c '\./configure\|make ' <<<"$stage") == 2 ]] || echo "ffmpeg is configured or built in more than one place"
  grep -q '^RUN install -D -m 0755 src/ffmpeg /out/libexec/ffmpeg && install -D -m 0644 src/COPYING.LGPLv2.1 /out/licence/COPYING.LGPLv2.1 && ' <<<"$stage" \
    || echo "the ffmpeg program (0755) or its licence text (0644) is not installed"
  # shellcheck disable=SC2016
  grep -qF 'echo "https://ffmpeg.org/releases/ffmpeg-${FFMPEG_VERSION}.tar.xz"; echo "sha256 ${FFMPEG_SHA256}";' <<<"$stage" && grep -q '> /out/licence/SOURCE' <<<"$stage" \
    || echo "the source address of ffmpeg is not written for the image"
  # Into the image: exactly these, in the common base, and nothing touches the directories afterwards.
  grep -qF '`/usr/local/libexec/wardenlens/ffmpeg`' "$adr" || echo "the path of the decoder is not that of ADR 0017"
  want='COPY --from=ffmpeg-build --chown=0:0 /out/libexec/ /usr/local/libexec/wardenlens/
COPY --from=ffmpeg-build --chown=0:0 /out/licence/ /usr/local/share/licenses/ffmpeg/'
  [[ $(stage_text "$f" base | grep -E '^COPY ') == "$want" ]] || echo "the base stage does not copy the decoder and its licence, as root, to their paths"
  [[ $(ncount "$f" '--from=ffmpeg-build') == 2 && $(ncount "$f" '/usr/local/(libexec|share/licenses)') == 2 ]] || echo "something else uses the decoder's files or directories"
  for n in runtime selftest; do
    [[ $(stage_text "$f" "$n" | head -n1) == "FROM base AS $n" ]] || echo "the $n stage does not start from base, which has the decoder"
  done
  # The test programs are in the self-test image only.
  from=$(grep -vE '^[[:space:]]*#' "$f" | awk '/^FROM /{s = $NF} /--from=(decoder|fsutil)-tests-build/{print s}' | sort -u)
  [[ $from == selftest ]] || echo "test programs are copied into: ${from:-no stage}"
  return 0
}
# ncount FILE REGEX: how many lines that are no comment match.
ncount() { grep -vE '^[[:space:]]*#' "$1" | grep -cE -- "$2"; }
# check_pids COMPOSE LIMITS_RS SERVE_RS (#817): the service has one pids_limit, and it holds the service and 16 analysed cameras. The numbers are those of the comment
# in compose.yaml; the two that the code decides are read there.
check_pids() {
  local f=$1 pids margin service=$((512 + 64 + 2)) other=16 cameras=16 each=70 room
  pids=$(awk '/^  [^ ]/{s = $0} /^[^ #]/{s = ""} s == "  wardenlens:" && /^    pids_limit: [1-9][0-9]*$/{print $2}' "$f")
  [[ $pids =~ ^[0-9]{1,7}$ && $(ncount "$f" 'pids') == 1 ]] || { echo "the service does not have exactly one pids_limit"; return 0; }
  # tokio's own maximum of 512 blocking threads holds only while `serve` sets none.
  contains "$3" 'Builder::new_multi_thread\(\)' && ! grep -qE 'max_blocking_threads|worker_threads' "$3" || echo "serve sets its number of threads: the pids_limit counts tokio's defaults"
  margin=$(sed -nE 's/^const EXTRA_TASKS: u64 = ([0-9]+);$/\1/p' "$2")
  [[ $margin =~ ^[0-9]{1,6}$ ]] || { echo "EXTRA_TASKS is not found in wardenlens-decode"; return 0; }
  room=$((pids - service - other))
  ((room >= cameras * each)) || echo "pids_limit $pids leaves $room tasks for the decoders, not $((cameras * each))"
  # One decoder was taken over and holds its whole margin; the others have the 10 threads that ffmpeg needs.
  ((room >= margin + cameras * 10)) || echo "pids_limit $pids leaves $room tasks for the decoders: one that was taken over ($margin) starves the others"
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
# check_lan ENV_EXAMPLE COMPOSE (#690, #700): the published address in env.example. An empty value means unset (compose falls back to
# 127.0.0.1). Loopback is always fine; a LAN address is allowed only when compose.yaml declares and mounts the TLS secrets in the
# canonical form (compose_shape reports nothing), because the listener is then HTTPS; a wildcard or a non-address is refused. Always:
# each *_FILE_HOST path in env.example (users copy it to .env) is absolute and equals the default compose.yaml uses.
check_lan() {
  local env=${1:-} comp=${2:-} v n d shape
  [[ -n $env && -n $comp ]] || { echo "check_lan needs the env.example and compose.yaml paths"; return 0; }
  shape=$(compose_shape "$comp")
  while read -r v; do
    if [[ -z $v || $v =~ ^127(\.[0-9]{1,3}){3}$ || $v == localhost || $v == '[::1]' ]]; then
      :
    elif [[ $v == 0.0.0.0 || $v == '::' || $v == '[::]' ]]; then
      echo "WARDENLENS_LAN_ADDR=$v is a wildcard address, not one host address"
    elif [[ $v =~ ^(25[0-5]|2[0-4][0-9]|1?[0-9]{1,2})(\.(25[0-5]|2[0-4][0-9]|1?[0-9]{1,2})){3}$ || $v =~ ^\[[0-9A-Fa-f:]+\]$ ]]; then
      [[ -z $shape ]] || echo "WARDENLENS_LAN_ADDR=$v is a LAN address but compose.yaml does not declare and mount the TLS secrets canonically"
    else
      echo "WARDENLENS_LAN_ADDR=$v is not an IP address"
    fi
  done < <(env_values WARDENLENS_LAN_ADDR "$env")
  for n in WARDENLENS_TLS_CERT_FILE_HOST WARDENLENS_TLS_KEY_FILE_HOST WARDENLENS_KEY_FILE_HOST; do
    d=$(sed -nE "s#.*\\$\\{$n:-([^}]*)\\}.*#\\1#p" "$comp" | head -n1)
    while read -r v; do
      [[ $v == /* ]] || echo "$n=$v in env.example is not an absolute path"
      [[ $v == "$d" ]] || echo "$n=$v in env.example is not the compose.yaml default ${d:-none}"
    done < <(env_values "$n" "$env")
  done
  return 0
}
# check_lan_advice FILE... (#690, #700): in the config samples, rustdoc and deploy files, (a) no statement from before the TLS listener
# is left ("until/before/after #295", "#295 lands", "no browser login"), and (b) every mention of a LAN address, LAN listener or host
# networking has TLS or HTTPS within 300 characters (comment markers flattened, lines joined).
check_lan_advice() {
  local f flat hit
  for f in "$@"; do
    flat=$(sed -E 's~^[[:space:]]*(//[!/]?|#)[[:space:]]?~~' "$f" | tr '\n' ' ')
    grep -qiE '(until|before|after) #295|#295 (lands|has landed)|no browser login' <<<"$flat" && echo "$f still carries a statement from before the TLS listener (#295)"
    while read -r hit; do
      echo "$f advises a LAN address or host networking without naming TLS or HTTPS: ${hit:0:100}"
    done < <(FLAT=$flat awk 'BEGIN {
      t = ENVIRON["FLAT"]; base = 0
      while (match(substr(t, base + 1), /LAN address|LAN api\.listen|LAN listener|network_mode: host/)) {
        pos = base + RSTART; lo = pos > 300 ? pos - 300 : 1
        w = substr(t, lo, 600 + RLENGTH)
        if (w !~ /TLS|HTTPS|https/) print w
        base = pos + RLENGTH - 1 } }')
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
expect_clean "env.example keeps the published port on loopback while the port serves plain HTTP" check_lan "$ee" "$cf"
expect_clean "every /run/secrets path in the config and compose.yaml is a declared, mounted secret" check_secrets "$cc" "$cf"

# The decoder (#817) and the task limit. mutant NAME PATTERN SED-EXPRESSION CHECK FILE ARGUMENT...: CHECK flags FILE after the edit.
mutant() {
  local name=$1 pat=$2 edit=$3 check=$4 file=$5; shift 5
  sed -E "$edit" "$file" >"$tmp/mutant"
  if cmp -s "$file" "$tmp/mutant"; then bad "$name (mutant not built)"; else expect_flagged "$name" "$pat" "$check" "$tmp/mutant" "$@"; fi
}
ad=$root/docs/adr/0017-video-analysis-and-false-alarm-filtering.md
lr=$root/crates/wardenlens-decode/src/launcher/limits.rs sr=$root/crates/wardenlens-cli/src/commands/serve.rs
expect_clean "the decoder is the pinned ffmpeg of ADR 0017, checked before it is unpacked" check_decoder "$df" "$ad"
expect_clean "compose.yaml has a pids_limit for the service and 16 analysed cameras" check_pids "$cf" "$lr" "$sr"
while IFS='|' read -r name pat edit; do
  mutant "a Dockerfile with $name is flagged" "$pat" "$edit" check_decoder "$df" "$ad"
done <<'ROWS'
no ffmpeg stage|no ffmpeg-build stage|/^FROM .* AS ffmpeg-build$/,/^# Test executables/d
another version|not the pinned one|s/FFMPEG_VERSION=8\.1\.4/FFMPEG_VERSION=8.1.3/
no version|not the pinned one|s/^ENV FFMPEG_VERSION=8\.1\.4 /ENV /
another sha256|not the pinned one|s/FFMPEG_SHA256=8155/FFMPEG_SHA256=8156/
no sha256|not the pinned one|s/FFMPEG_SHA256=[0-9a-f]{64}/FFMPEG_SHA256=/
a pin that is set again|not set exactly once|s/^WORKDIR \/ffmpeg$/&\nENV FFMPEG_SHA256=00/
a build argument|has an ARG|s/^WORKDIR \/ffmpeg$/&\nARG FFMPEG_VERSION/
another base for ffmpeg|builder's image|s/^FROM rust:(.*)@sha256:.* AS ffmpeg-build$/FROM rust:\1@sha256:0000000000000000000000000000000000000000000000000000000000000000 AS ffmpeg-build/
one more package|exactly make, nasm|s/make nasm xz-utils/make nasm xz-utils pkg-config/
another source|exactly once from ffmpeg.org|s#^ADD https://ffmpeg\.org/#ADD https://ffmpeg.example/#
a second download|exactly once from ffmpeg.org|s#^ADD https://ffmpeg\.org/.*#&\nADD https://ffmpeg.example/x.patch x.patch#
no check|not checked with sha256sum|/sha256sum --check/s/^RUN echo.*$/RUN true \\/
a check whose result is ignored|not checked with sha256sum|s/sha256sum --check --strict - \\/sha256sum --check --strict - ; true \\/
a check of nothing|not checked with sha256sum|s/ffmpeg\.tar\.xz" \|/other.tar.xz" \|/
the unpacking before the check|more than the one place|s#^ADD https://ffmpeg\.org/.*#&\nRUN tar -xJf ffmpeg.tar.xz#
one more decoder built in|configure line|s/--enable-decoder=h264/--enable-decoder=h264,hevc/
network support|configure line|s/ --disable-network//
no static link|configure line|s/ --extra-ldexeflags=-static//
a program that others can write|0755|s/-m 0755 src\/ffmpeg/-m 0777 src\/ffmpeg/
no licence text|licence text|s/src\/COPYING\.LGPLv2\.1/src\/README.md/
no source address|source address|/^ +echo "https:\/\/ffmpeg\.org/d
no decoder in the image|base stage does not copy|/^COPY --from=ffmpeg-build .*libexec/d
no licence in the image|base stage does not copy|/^COPY --from=ffmpeg-build .*licence/d
the decoder at another path|base stage does not copy|s#/usr/local/libexec/wardenlens/$#/usr/local/bin/#
a decoder that the service uid owns|base stage does not copy|s/^(COPY --from=ffmpeg-build --chown=)0:0(.*libexec)/\110001:10001\2/
an owner change later|something else uses|s#^EXPOSE 8080$#&\nRUN chown -R 10001 /usr/local/libexec#
a service image without the decoder|runtime stage does not start from base|s#^FROM base AS runtime$#FROM nvidia/cuda:x AS runtime#
a self-test without the decoder|selftest stage does not start from base|s#^FROM base AS selftest$#FROM nvidia/cuda:x AS selftest#
test programs in the service image|copied into|s#^EXPOSE 8080$#&\nCOPY --from=decoder-tests-build /out/programs/ /x/#
ROWS
sed 's/--enable-demuxer=mov/--enable-demuxer=mov,avi/' "$ad" >"$tmp/ad"
expect_flagged "an ADR with another configure line is flagged" "configure line" check_decoder "$df" "$tmp/ad"
sed 's#`/usr/local/libexec/wardenlens/ffmpeg`#`/usr/bin/ffmpeg`#' "$ad" >"$tmp/ad"
expect_flagged "an ADR with another path is flagged" "path of the decoder" check_decoder "$df" "$tmp/ad"
while IFS='|' read -r name pat edit; do
  mutant "a compose.yaml with $name is flagged" "$pat" "$edit" check_pids "$cf" "$lr" "$sr"
done <<'ROWS'
no pids_limit|exactly one pids_limit|/^    pids_limit:/d
an unlimited pids_limit|exactly one pids_limit|s/^    pids_limit: .*/    pids_limit: -1/
a pids_limit of zero|exactly one pids_limit|s/^    pids_limit: .*/    pids_limit: 0/
two pids_limits|exactly one pids_limit|s/^    pids_limit: .*/&\n&/
the pids_limit on another service|exactly one pids_limit|s/^    pids_limit: (.*)$//; s/^secrets:$/  other:\n    pids_limit: 2048\n&/
a pids_limit one below the sum|leaves 1119 tasks|s/^    pids_limit: .*/    pids_limit: 1713/
ROWS
sed -E 's/^    pids_limit: .*/    pids_limit: 1714/' "$cf" >"$tmp/cf"
expect_clean "a pids_limit of exactly the sum is accepted" check_pids "$tmp/cf" "$lr" "$sr"
sed -E 's/^(const EXTRA_TASKS: u64 = )256;/\11294;/' "$lr" >"$tmp/lr"
expect_clean "a task margin that just fits is accepted" check_pids "$cf" "$tmp/lr" "$sr"
sed -E 's/^(const EXTRA_TASKS: u64 = )256;/\11295;/' "$lr" >"$tmp/lr"
expect_flagged "a task margin that does not fit is flagged" "starves the others" check_pids "$cf" "$tmp/lr" "$sr"
grep -v '^const EXTRA_TASKS' "$lr" >"$tmp/lr"
expect_flagged "a task margin that is not found is flagged" "EXTRA_TASKS" check_pids "$cf" "$tmp/lr" "$sr"
sed 's/Builder::new_multi_thread()/&.max_blocking_threads(4096)/' "$sr" >"$tmp/sr"
expect_flagged "a serve with its own number of threads is flagged" "tokio's defaults" check_pids "$cf" "$lr" "$tmp/sr"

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
for iv in 10 20; do
  sed -E "s/^      interval: 30s\$/      interval: ${iv}s/" "$cf" >"$tmp/cf"
  expect_flagged "a ${iv} s healthcheck interval (x 3 retries, at most 60 s) is flagged" "does not exceed 60 s" check_compose "$tmp/cf"
done
sed -E 's/^      retries: 3$/      retries: 2/' "$cf" >"$tmp/cf"
expect_flagged "30 s x 2 retries (exactly 60 s) is flagged" "does not exceed 60 s" check_compose "$tmp/cf"
sed -E 's/^      interval: 30s$/      interval: 21s/' "$cf" >"$tmp/cf"
expect_clean "21 s x 3 retries (63 s) is accepted" check_compose "$tmp/cf"
grep -v '^      retries:' "$cf" >"$tmp/cf"
expect_flagged "a healthcheck without retries is flagged" "does not exceed 60 s" check_compose "$tmp/cf"
sed -E 's/^    user: .*$/    user: "0:0"/' "$cf" >"$tmp/cf"
expect_flagged "a service user other than the pinned 10001 default is flagged" "service user" check_compose "$tmp/cf"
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

for v in 0.0.0.0 127.0.0.1.evil.invalid nvr.example 192.0.2.256; do
  sed -E "s#^WARDENLENS_LAN_ADDR=.*#WARDENLENS_LAN_ADDR=$v#" "$ee" >"$tmp/ee"
  expect_flagged "an env.example published address '$v' is flagged" "wildcard\|not an IP" check_lan "$tmp/ee" "$cf"
done
sed -E 's#^WARDENLENS_LAN_ADDR=.*#WARDENLENS_LAN_ADDR=192.0.2.10#' "$ee" >"$tmp/ee"
expect_clean "a LAN address is allowed when the TLS secrets are declared and mounted" check_lan "$tmp/ee" "$cf"
grep -vxF '      - wardenlens_tls_key' "$cf" >"$tmp/cf"
expect_flagged "a LAN address is refused when a TLS secret is not mounted" "does not declare and mount the TLS secrets" check_lan "$tmp/ee" "$tmp/cf"
grep -vxF '      - wardenlens_tls_cert' "$cf" >"$tmp/cf"
expect_flagged "a LAN address is refused when the other TLS secret is not mounted" "does not declare and mount the TLS secrets" check_lan "$tmp/ee" "$tmp/cf"
{ echo 'services: {}'; } >"$tmp/cf"
expect_flagged "a LAN address is refused when compose.yaml has no secrets at all" "does not declare and mount the TLS secrets" check_lan "$tmp/ee" "$tmp/cf"
sed -E 's#^WARDENLENS_LAN_ADDR=.*#WARDENLENS_LAN_ADDR=127.0.0.1#' "$ee" >"$tmp/ee"; grep -vE '^      - wardenlens_tls_(cert|key)$' "$cf" >"$tmp/cf"
expect_clean "loopback needs no TLS secrets" check_lan "$tmp/ee" "$tmp/cf"
{ cat "$ee"; echo 'WARDENLENS_LAN_ADDR=0.0.0.0'; } >"$tmp/ee"
expect_flagged "a second, uncommented wildcard address is flagged" "wildcard" check_lan "$tmp/ee" "$cf"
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
# Every spelling Docker Compose accepts is read: a LAN address is accepted with the TLS secrets in the canonical form, so the
# flagged rows use a wildcard (always refused) and the accepted rows a LAN address and loopback.
for line in 'export WARDENLENS_LAN_ADDR=0.0.0.0' 'WARDENLENS_LAN_ADDR = 0.0.0.0' 'WARDENLENS_LAN_ADDR: 0.0.0.0' \
            'WARDENLENS_LAN_ADDR =0.0.0.0' '  WARDENLENS_LAN_ADDR="0.0.0.0"' "WARDENLENS_LAN_ADDR='0.0.0.0' # x"; do
  lan "$line"; expect_flagged "env.example line '$line' is flagged" "wildcard" check_lan "$tmp/ee" "$cf"
done
for line in 'WARDENLENS_LAN_ADDR="127.0.0.1"' 'WARDENLENS_LAN_ADDR=127.0.0.1 # loopback' 'export WARDENLENS_LAN_ADDR = localhost' \
            'export WARDENLENS_LAN_ADDR = 192.0.2.10' 'WARDENLENS_LAN_ADDR: "192.0.2.10" # the LAN address' '# WARDENLENS_LAN_ADDR=0.0.0.0'; do
  lan "$line"; expect_clean "env.example line '$line' is accepted" check_lan "$tmp/ee" "$cf"
done
for v in './secrets/server.key' 'secrets/server.key' 'server.key' '/etc/wardenlens/tls/other.key'; do
  sed -E "s#^WARDENLENS_TLS_KEY_FILE_HOST=.*#WARDENLENS_TLS_KEY_FILE_HOST=$v#" "$ee" >"$tmp/ee"
  expect_flagged "env.example TLS key path '$v' is flagged" "WARDENLENS_TLS_KEY_FILE_HOST=" check_lan "$tmp/ee" "$cf"
done
sed -E 's#^WARDENLENS_TLS_CERT_FILE_HOST=.*#WARDENLENS_TLS_CERT_FILE_HOST=certs/server.crt#' "$ee" >"$tmp/ee"
expect_flagged "env.example TLS cert path inside the work tree is flagged" "WARDENLENS_TLS_CERT_FILE_HOST=" check_lan "$tmp/ee" "$cf"
sed -E 's#^WARDENLENS_KEY_FILE_HOST=.*#WARDENLENS_KEY_FILE_HOST=secrets/vault.key#' "$ee" >"$tmp/ee"
expect_flagged "env.example vault key path inside the work tree is flagged" "WARDENLENS_KEY_FILE_HOST=" check_lan "$tmp/ee" "$cf"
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
# The sweep: no statement from before the TLS listener is left, and LAN advice always names TLS or HTTPS.
advice=("$dd" "$root/docs/config.example.toml" "$root/docs/config.docker.toml" "$cf" "$ee" "$root"/docker/Dockerfile "$root"/docker/entrypoint.sh "$root"/crates/wardenlens-core/src/config/*.rs)
expect_clean "no sample, rustdoc or deploy file carries a pre-TLS-listener statement or LAN advice without TLS" check_lan_advice "${advice[@]}"
for t in 'Until #295 lands the port serves plain HTTP' 'only before #295' 'a login works after #295' 'There is no browser login in Docker' 'when #295 lands the UI works'; do
  printf '# %s\n' "$t" >"$tmp/adv.txt"
  expect_flagged "the stale statement '$t' is flagged" "before the TLS listener" check_lan_advice "$tmp/adv.txt"
done
printf '# publish the port to a single host LAN address in the compose file.\n' >"$tmp/adv.txt"
expect_flagged "LAN advice without TLS or HTTPS is flagged" "without naming TLS or HTTPS" check_lan_advice "$tmp/adv.txt"
printf '# publish the port to a single host LAN address in the compose file (HTTPS).\n' >"$tmp/adv.txt"
expect_clean "LAN advice that names HTTPS is accepted" check_lan_advice "$tmp/adv.txt"
for f in docs/config.example.toml docs/deploy.md; do
  sed -E 's/TLS|HTTPS|https/xxx/g' "$root/$f" >"$tmp/adv.txt"
  expect_flagged "$f without TLS or HTTPS wording near its LAN advice is flagged" "without naming TLS or HTTPS" check_lan_advice "$tmp/adv.txt"
done
lan 'WARDENLENS_LAN_ADDR='; expect_clean "an empty WARDENLENS_LAN_ADDR is loopback to compose (:- treats empty as unset)" check_lan "$tmp/ee" "$cf"
expect_flagged "check_lan without the compose path is an error" "needs the env.example and compose.yaml" check_lan "$ee"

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
