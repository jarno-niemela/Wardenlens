#!/usr/bin/env bash
# Adversary tests for #817: edits of docker/Dockerfile and compose.yaml that break what the ticket promises, each of which docker.test.sh must flag. The check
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
zeros=0000000000000000000000000000000000000000000000000000000000000000
# The pin.
flagged "the sha256 set again in the form ENV NAME VALUE" docker_checks "$df" "s/^WORKDIR \/ffmpeg\$/&\nENV FFMPEG_SHA256 $zeros/"
flagged "the version and sha256 set again in the form ENV NAME VALUE" docker_checks "$df" "s/^WORKDIR \/ffmpeg\$/&\nENV FFMPEG_VERSION 8.1.3\nENV FFMPEG_SHA256 $zeros/"
flagged "the checked source edited before the build" docker_checks "$df" 's/^# The configure line of ADR 0017.*/RUN sed -i s,a,b, src\/libavcodec\/h264dec.c/'
flagged "another program put in place of the built one" docker_checks "$df" 's/^# What goes into the image.*/RUN cp \/bin\/true src\/ffmpeg/'
flagged "the installed program replaced after the install" docker_checks "$df" 's/^# Test executables of the crate.*/RUN cp \/bin\/true \/out\/libexec\/ffmpeg/'
flagged "an instruction in small letters that copies a file into the build" docker_checks "$df" 's/^# What goes into the image.*/copy cameras src\/ffmpeg/'
# The service image.
flagged "the service uid made owner of /usr/local in the service image" docker_checks "$df" 's/^FROM base AS runtime$/&\nRUN chown -R 10001:10001 \/usr\/local/'
flagged "/usr/local made writable in the service image" docker_checks "$df" 's/^FROM base AS runtime$/&\nRUN chmod -R a+w \/usr\/local/'
flagged "the decoder removed from the service image through a pattern" docker_checks "$df" 's/^FROM base AS runtime$/&\nRUN rm -rf \/usr\/local\/lib*/'
from=$(grep -oE '^FROM nvidia/cuda:[^ ]+' "$df")
flagged "a later default stage without the decoder" docker_checks "$df" "\$a $from AS service\nUSER 10001:10001"
# compose.yaml.
flagged "a service built from the self-test stage" compose_checks "$cf" 's/^      dockerfile: docker\/Dockerfile$/&\n      target: selftest/'
flagged "a service that keeps its capabilities" compose_checks "$cf" '/^    cap_drop:/d'
flagged "a service with a capability added" compose_checks "$cf" 's/^    cap_drop:.*/&\n    cap_add: [SYS_ADMIN]/'
flagged "a service without no-new-privileges" compose_checks "$cf" '/^    security_opt:/d'
flagged "a service with more worker threads than the pids_limit counts" compose_checks "$cf" 's/^    environment:$/&\n      TOKIO_WORKER_THREADS: "2000"/'
exit $fail
