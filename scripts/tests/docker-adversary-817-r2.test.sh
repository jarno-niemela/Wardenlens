#!/usr/bin/env bash
# Adversary tests for #817, round 2: edits of docker/Dockerfile and compose.yaml that break what the ticket promises, each of which docker.test.sh must flag. The check
# functions are taken from docker.test.sh itself. Static: no image is built and no container is started.
# shellcheck disable=SC2016,SC2034,SC2329  # literal ${...}; variables and functions used indirectly
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
sed -n '/^has() /,/^expect_clean() /p' "$root/scripts/tests/docker.test.sh" | sed '$d' >"$tmp/checks.sh"
# shellcheck disable=SC1091
source "$tmp/checks.sh"
declare -F check_decoder check_dockerfile check_pids check_compose >/dev/null || { bad "the check functions are not found in docker.test.sh"; exit 1; }
df=$root/docker/Dockerfile cf=$root/compose.yaml
ad=$root/docs/adr/0017-video-analysis-and-false-alarm-filtering.md
lr=$root/crates/wardenlens-decode/src/launcher/limits.rs sr=$root/crates/wardenlens-cli/src/commands/serve.rs
docker_checks() { check_dockerfile "$1"; check_decoder "$1" "$ad"; }
compose_checks() { check_compose "$1"; check_pids "$1" "$lr" "$sr"; }
# flagged NAME CHECKS FILE SED-EXPRESSION
flagged() {
  sed -E "$4" "$3" >"$tmp/m"
  if cmp -s "$3" "$tmp/m"; then bad "$1 (mutant not built)"; elif [[ -n $("$2" "$tmp/m") ]]; then ok "$1"; else bad "$1: nothing is flagged"; fi
}
for c in docker_checks:$df compose_checks:$cf; do
  out=$("${c%%:*}" "${c#*:}")
  if [[ -z $out ]]; then ok "the repository's own file is clean (${c%%:*})"; else bad "${c%%:*}: $out"; fi
done
flagged "control: a known bad Dockerfile" docker_checks "$df" 's/^FROM base AS runtime$/FROM base2 AS runtime/'
flagged "control: a known bad compose.yaml" compose_checks "$cf" '/^    pids_limit:/d'
# The program that Docker reads the file with (buildkit) takes a backslash before the line end as a continuation only if no other backslash is before it. So a line
# that ends in two hides nothing from Docker, but a reader that joins it with the next line does not see that one. A later stage of the same name wins.
hidden='FROM ffmpeg-build AS ffmpeg-build\nRUN cp \/bin\/true \/out\/libexec\/ffmpeg'
flagged "a second ffmpeg-build stage after a line that ends in two backslashes" docker_checks "$df" "s/^FROM builder AS decoder-tests-build\$/&\nRUN true \\\\\\\\\n$hidden/"
flagged "a second ffmpeg-build stage after a backslash and a form feed" docker_checks "$df" "s/^FROM builder AS decoder-tests-build\$/&\nRUN true \\\\\x0c\n$hidden/"
flagged "a second ffmpeg-build stage in plain sight" docker_checks "$df" "s/^FROM builder AS decoder-tests-build\$/&\n$hidden/"
flagged "the sandbox edited in the builder before the build" docker_checks "$df" 's/^RUN cargo build --release/RUN sed -i s,256,9999, crates\/wardenlens-decode\/src\/launcher\/limits.rs\n&/'
# compose.yaml.
flagged "another file mounted over the decoder" compose_checks "$cf" 's/^    volumes:$/&\n      - type: bind\n        source: \/tmp\/x\n        target: \/usr\/local\/libexec\/wardenlens\/ffmpeg/'
flagged "the Docker socket mounted" compose_checks "$cf" 's/^    volumes:$/&\n      - \/var\/run\/docker.sock:\/var\/run\/docker.sock/'
flagged "a library loaded into the launcher" compose_checks "$cf" 's/^    environment:$/&\n      LD_PRELOAD: \/tmp\/x.so/'
flagged "a process limit of the user" compose_checks "$cf" 's/^    ulimits:$/&\n      nproc: 20/'
# YAML ends a comment at a carriage return, and YAML 1.1 parsers also at U+0085, U+2028 and U+2029.
flagged "a setting after a carriage return in a comment" compose_checks "$cf" 's/^    read_only: true$/&\n    # x\r    privileged: true/'
flagged "a setting after U+2028 in a comment" compose_checks "$cf" 's/^    read_only: true$/&\n    # x\xe2\x80\xa8    privileged: true/'
exit $fail
