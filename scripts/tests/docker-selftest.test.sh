#!/usr/bin/env bash
# Tooling test for scripts/docker-selftest (#817): with a stub in place of docker, every check that fails or does not run must fail the script, and only
# the image that it built may be removed. No image is built and no container is started.
# shellcheck disable=SC2016,SC2059  # the stub's text is not expanded here; the options are the format of printf
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
mkdir "$tmp/bin"
# Answers like an image in which all is well. BREAK names one thing that is not.
cat >"$tmp/bin/docker" <<'STUB'
#!/usr/bin/env bash
echo "$*" >>"$STUB_LOG"
[[ "$1 $2" == "image inspect" ]] && { [[ $BREAK == name-taken ]]; exit; }
[[ "$1 $2" == "image rm" ]] && exit 0
[[ $1 == build ]] && { [[ $BREAK != build ]]; exit; }
[[ $1 == run ]] || exit 99
[[ $BREAK == "run "* && $BREAK == "run $(wc -l <"$STUB_LOG")" ]] && exit 125
result() { # NAME COUNT
  [[ $BREAK == "$1 skipped" ]] && echo "SKIPPED: something"
  [[ $BREAK == "$1 fewer" ]] && set -- "$1" $(($2 - 1))
  [[ $BREAK == "$1 none" ]] && set -- "$1" 0
  [[ $BREAK == "$1 silent" ]] && return
  [[ $BREAK == "$1 twice" ]] && echo "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out"
  if [[ $BREAK == "$1 ignored" ]]; then echo "test result: ok. $2 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out"
  else echo "test result: ok. $2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"; fi
}
case "$*" in
  *"/bin/ls "*) [[ $BREAK == no-fsutil ]] || echo fs-test ;;
  *"/selftest/fsutil/fs-test "*) result fs-test 1 ;;
  *"/usr/bin/stat "*)
    for d in /usr /usr/local /usr/local/libexec /usr/local/libexec/wardenlens; do echo "$d 0:0 755 directory"; done
    if [[ $BREAK == writable ]]; then echo "/usr/local/libexec/wardenlens/ffmpeg 10001:10001 755 regular file"
    else echo "/usr/local/libexec/wardenlens/ffmpeg 0:0 755 regular file"; fi ;;
  *"/ffmpeg "*" -version") v=$STUB_VERSION; [[ $BREAK == version ]] && v=8.0.1; echo "ffmpeg version $v Copyright (c) the FFmpeg developers" ;;
  *COPYING*)
    [[ $BREAK == licence ]] || echo "                  GNU LESSER GENERAL PUBLIC LICENSE"
    [[ $BREAK == address ]] || echo "https://ffmpeg.org/releases/ffmpeg-$STUB_VERSION.tar.xz"
    [[ $BREAK == glibc ]] || echo "It contains the static C library of Debian, glibc 2.36-9, LGPL-2.1-or-later." ;;
  *"/selftest/decoder/real_decoder "*) result real_decoder "$N_real_decoder" ;;
  *"/selftest/decoder/decode_adversary_816 "*) result decode_adversary_816 "$N_decode_adversary_816" ;;
  *"/selftest/decoder/decode_adversary_816_r2 "*) result decode_adversary_816_r2 "$N_decode_adversary_816_r2" ;;
  *"/selftest/decoder/decode_child_816 "*) result decode_child_816 $((N_decode_child_816 - 1)) ;;
  *"/selftest/decoder/decode_child_adversary_816 "*) result decode_child_adversary_816 "$N_decode_child_adversary_816" ;;
  *"/selftest/decoder/decoder_delay "*)
    echo 'DELAY 5 fps: x'; echo 'DELAY 15 fps: x'; [[ $BREAK == delay ]] || echo 'DELAY 25 fps: x'
    result decoder_delay 1 ;;
  *"--user 0:0 "*" decode-child "*)
    [[ $BREAK == root-runs ]] && exit 0
    [[ $BREAK == root-other ]] && { echo "decode-child: sandbox unavailable: landlock abi 6 (linux 6.12) is required"; exit 120; }
    echo "decode-child: sandbox unavailable: the task limit does not bind root; run the service as another user"
    [[ $BREAK == root-code ]] && exit 1
    exit 120 ;;
  *) echo "the stub does not know: $*"; exit 98 ;;
esac
STUB
chmod +x "$tmp/bin/docker"
version=$(sed -nE 's/^ENV FFMPEG_VERSION=([0-9.]+) .*/\1/p' "$root/docker/Dockerfile")
# How many tests each source has, counted once for all runs of the stub.
for t in wardenlens-decode/tests/{real_decoder,decode_adversary_816,decode_adversary_816_r2} wardenlens-cli/tests/{decode_child_816,decode_child_adversary_816}; do
  export "N_${t##*/}=$(grep -cE '^#\[(tokio::)?test' "$root/crates/$t.rs")"
done
run() { # BREAK [DIRECTORY] -> exit status of the script; its output is in DIRECTORY/out, the docker calls in DIRECTORY/log
  local dir=${2:-$tmp}
  : >"$dir/log"
  (cd "$root" && PATH="$tmp/bin:$PATH" STUB_LOG="$dir/log" STUB_VERSION="$version" BREAK="$1" scripts/docker-selftest) >"$dir/out" 2>&1
}

if run nothing && grep -qx 'selftest: PASS' "$tmp/out" && ! grep -q '^FAIL' "$tmp/out"; then ok "it passes when all is well"; else bad "it passes when all is well: $(cat "$tmp/out")"; fi
built=$(sed -nE 's/^build .* -t ([^ ]+) .*/\1/p' "$tmp/log")
runs=$(grep -c '^run ' "$tmp/log")
if [[ -n $built && $(grep '^image rm' "$tmp/log") == "image rm $built" ]]; then ok "it removes the image that it built and no other"; else bad "it removes: $(grep '^image rm' "$tmp/log")"; fi
if [[ $built != "$(run nothing; sed -nE 's/^build .* -t ([^ ]+) .*/\1/p' "$tmp/log")" ]]; then ok "each run has a name of its own"; else bad "two runs built $built"; fi
# The complete options and arguments of every container, so that a looser one is noticed. What compose.yaml sets is read from it (docker.test.sh holds those lines).
of_compose() { sed -nE "s/^    $1: \[?\"?([^]\"]+)\"?\]?\$/\1/p" "$root/compose.yaml"; }
locked="--read-only --cap-drop $(of_compose cap_drop) --security-opt $(of_compose security_opt) --pids-limit $(of_compose pids_limit) --network none"
locked+=" --tmpfs $(of_compose tmpfs) --tmpfs /work:exec,size=64m,mode=1777 -e TMPDIR=/work -e WARDENLENS_REQUIRE_DECODER=1 -e WARDENLENS_REQUIRE_SANDBOX=1"
locked+=" -e WARDENLENS_TEST_PROGRAMS=/selftest/programs -e WARDENLENS_TEST_LAUNCHER=/usr/local/bin/wardenlens"
locked+=" -e WARDENLENS_TEST_DECODER=/usr/local/libexec/wardenlens/ffmpeg"
service="run --rm --user 10001:10001 $locked --entrypoint" root_user="run --rm --user 0:0 $locked --entrypoint"
want="run --rm --entrypoint /bin/ls IMAGE /selftest/fsutil
run --rm --user $(id -u):$(id -g) -e TMPDIR=/mnt/fs -v TMP/fs:/mnt/fs -v TMP/read-only:/mnt/read-only:ro --entrypoint /selftest/fsutil/fs-test IMAGE --show-output
$service /usr/bin/stat IMAGE -c %n %u:%g %a %F /usr /usr/local /usr/local/libexec /usr/local/libexec/wardenlens /usr/local/libexec/wardenlens/ffmpeg
$service /usr/local/libexec/wardenlens/ffmpeg IMAGE -version
$service /bin/cat IMAGE /usr/local/share/licenses/ffmpeg/COPYING.LGPLv2.1 /usr/local/share/licenses/ffmpeg/SOURCE
$service /selftest/decoder/real_decoder IMAGE --show-output
$service /selftest/decoder/decode_adversary_816 IMAGE --show-output
$service /selftest/decoder/decode_adversary_816_r2 IMAGE --show-output
$service /selftest/decoder/decode_child_816 IMAGE --show-output --skip root_is_refused
$service /selftest/decoder/decode_child_adversary_816 IMAGE --show-output
$service /selftest/decoder/decoder_delay IMAGE --show-output --include-ignored
$root_user /usr/local/bin/wardenlens IMAGE decode-child /usr/local/libexec/wardenlens/ffmpeg"
# containers: the docker run lines of the log, without the names of the image and of the temporary directory.
containers() { grep '^run ' "$tmp/log" | sed -E 's/ wardenlens-selftest:run-[^ ]+/ IMAGE/; s# -v [^ :]*/(fs|read-only):# -v TMP/\1:#g'; }
if [[ $(containers) == "$want" ]]; then ok "each container has exactly the options of compose.yaml and the arguments of its test"
else bad "the containers have other options or arguments (< expected, > found):"; diff <(echo "$want") <(containers); fi

breaks=(no-fsutil writable version licence address glibc delay root-runs root-other root-code)
for t in fs-test real_decoder decode_adversary_816 decode_adversary_816_r2 decode_child_816 decode_child_adversary_816 decoder_delay; do
  for how in skipped fewer none silent ignored twice; do breaks+=("$t $how"); done
done
# Each container in turn does not start at all. The first two lines of the log are the look for the name and the build.
for ((n = 3; n < 3 + runs; n++)); do breaks+=("run $n"); done
# Six at a time, each with a directory of its own: one after another they take minutes on a busy host.
for ((n = 0; n < ${#breaks[@]}; n++)); do
  mkdir "$tmp/$n"
  { run "${breaks[n]}" "$tmp/$n"; echo $? >"$tmp/$n/status"; } &
  ((n % 6 < 5)) || wait
done
wait
for ((n = 0; n < ${#breaks[@]}; n++)); do
  b=${breaks[n]} out=$tmp/$n/out status=$(cat "$tmp/$n/status")
  if [[ $status == 0 ]]; then bad "'$b' passes"
  elif [[ -n $status ]] && grep -q '^FAIL' "$out" && ! grep -q 'PASS' "$out" && [[ $(grep -c '^image rm' "$tmp/$n/log") == 1 ]]; then ok "'$b' fails the script"
  else bad "'$b': $(cat "$out")"; fi
done
for b in build name-taken; do
  if run "$b"; then bad "'$b' passes"
  elif grep -q '^FAIL' "$tmp/out" && ! grep -q '^image rm\|^run ' "$tmp/log"; then ok "'$b' fails the script and removes nothing"
  else bad "'$b': $(cat "$tmp/out" "$tmp/log")"; fi
done
exit $fail
