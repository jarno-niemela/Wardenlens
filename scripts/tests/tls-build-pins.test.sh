#!/usr/bin/env bash
# Tooling test for the TLS build pins and bans (#497, ADR 0016 sections 3 and 7, obligations 8.4 and 8.8). Static: no build, no
# network. Three files must agree: .cargo/config.toml `[env]` (force = true), the Docker builder stage `ENV`, and the
# deny.toml `[bans]` entries. Each check takes a file path, so the mutants below prove each one can fail.
# shellcheck disable=SC2329  # the check functions are called through expect_clean / expect_flagged
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }

# The plain name and the target-suffixed one: aws-lc-sys reads the suffixed form first, so a pin of only the plain name
# is defeated by AWS_LC_SYS_USE_SYSTEM_x86_64_unknown_linux_gnu=1 in the environment (ADR 0016 section 7).
pins=(AWS_LC_SYS_USE_SYSTEM AWS_LC_SYS_USE_SYSTEM_x86_64_unknown_linux_gnu)

check_cargo_config() { # FILE -> prints one message per problem
  local f=$1 n
  for n in "${pins[@]}"; do
    # Exactly this line, inside [env]: value 0 and force = true (a non-forced value yields to the environment).
    awk -v want="$n = { value = \"0\", force = true }" '/^\[/ {in_env = ($0 == "[env]")} in_env && $0 == want {found = 1} END {exit !found}' "$f" \
      || echo "$f: [env] does not force $n to 0"
  done
  # Nothing may point the build at a system library, and a links override replaces the build script entirely.
  grep -vE '^[[:space:]]*#' "$f" | grep -qE 'AWS_LC_SYS_SYSTEM_DIR|OPENSSL_(DIR|LIB_DIR|INCLUDE_DIR)' && echo "$f: names a system library directory"
  grep -vE '^[[:space:]]*#' "$f" | grep -qE '^\[target\..*aws_lc' && echo "$f: a links override for aws-lc-sys replaces its build script"
  return 0
}

# The builder stage with line continuations joined, comments dropped, one statement per line.
builder_stage() {
  awk '/^FROM /{b = ($0 ~ / AS builder$/); next} b' "$1" | sed -e ':a' -e '/\\$/{N;s/\\\n//;ba}' | grep -vE '^[[:space:]]*#'
}
check_dockerfile_pins() { # FILE
  local f=$1 stage n last
  stage=$(builder_stage "$f")
  for n in "${pins[@]}"; do
    # The last assignment in the stage wins, so a later ENV that sets it to 1 is caught as well.
    last=$(grep -E '^ENV ' <<<"$stage" | grep -oE "(^ENV|[[:space:]])$n=[^[:space:]]*" | tail -n1 | sed -E 's/^.*=//')
    [[ $last == 0 ]] || echo "$f: the builder stage does not end with $n=0 (got: ${last:-unset})"
  done
  # The pins come before the first cargo command of the stage, or the build would not see them.
  local env_line cargo_line
  env_line=$(grep -nE '^ENV .*AWS_LC_SYS_USE_SYSTEM' <<<"$stage" | head -n1 | cut -d: -f1)
  cargo_line=$(grep -nE '^RUN .*cargo ' <<<"$stage" | head -n1 | cut -d: -f1)
  [[ -n $env_line && -n $cargo_line && $env_line -lt $cargo_line ]] || echo "$f: the pins do not come before the first cargo command of the builder stage"
  # aws-lc-sys is built in the builder image (ADR 0016 section 7 and M7): the TLS crate, locked, in the release build.
  grep -qE '^RUN cargo build --release --locked .*-p wardenlens-tls( |$)' <<<"$stage" || echo "$f: the builder stage does not build wardenlens-tls (aws-lc-sys must compile in the image)"
  grep -qE 'AWS_LC_SYS_(USE_SYSTEM[A-Za-z0-9_]*|SYSTEM_DIR)=[^0[:space:]]' <<<"$stage" && echo "$f: a builder command sets a pin to something other than 0"
  return 0
}

check_deny() { # FILE: the three bans of ADR 0016 Decision 3, uncommented, and no ban of the provider (ADR 0016 replaced it)
  local f=$1 line
  for line in \
    '  { crate = "rustls", wrappers = ["wardenlens-tls", "tokio-rustls"] },' \
    '  { crate = "tokio-rustls", wrappers = ["wardenlens-tls"] },' \
    '  { name = "rustls", version = "<0.23.46" },'; do
    grep -qxF -- "$line" "$f" || echo "$f: lacks the ban: ${line# }"
  done
  # The entries are inside [bans]'s `deny = [` array.
  awk '/^\[/ {sec = $0} sec == "[bans]" && /^deny = \[$/ {d = 1} END {exit !d}' "$f" || echo "$f: [bans] has no deny = [ array"
  grep -vE '^[[:space:]]*#' "$f" | grep -qE 'aws-lc-(rs|sys)' && echo "$f: bans or names aws-lc (ADR 0016: aws_lc_rs is the provider)"
  return 0
}

expect_clean() { local name=$1 out; shift; out=$("$@"); if [[ -z $out ]]; then ok "$name"; else bad "$name: $out"; fi; }
expect_flagged() { local name=$1 pat=$2 out; shift 2; out=$("$@"); if grep -q -- "$pat" <<<"$out"; then ok "$name"; else bad "$name (got: ${out:-nothing})"; fi; }

cc=$root/.cargo/config.toml df=$root/docker/Dockerfile dt=$root/deny.toml
expect_clean ".cargo/config.toml forces both AWS-LC pins" check_cargo_config "$cc"
expect_clean "the Docker builder stage sets both AWS-LC pins and builds wardenlens-tls" check_dockerfile_pins "$df"
expect_clean "deny.toml has the three TLS bans and no aws-lc ban" check_deny "$dt"

# --- mutants: .cargo/config.toml ---
for n in "${pins[@]}"; do
  grep -vE "^$n = " "$cc" >"$tmp/cc"
  expect_flagged "config without $n is flagged" "does not force $n" check_cargo_config "$tmp/cc"
  sed -E "s/^($n = \{ value = \"0\"), force = true \}/\1 }/" "$cc" >"$tmp/cc"
  expect_flagged "config with $n not forced is flagged" "does not force $n" check_cargo_config "$tmp/cc"
  sed -E "s/^($n = \{ value = )\"0\"/\1\"1\"/" "$cc" >"$tmp/cc"
  expect_flagged "config with $n = 1 is flagged" "does not force $n" check_cargo_config "$tmp/cc"
  sed -E "s/^($n = .*)/# \1/" "$cc" >"$tmp/cc"
  expect_flagged "config with $n commented out is flagged" "does not force $n" check_cargo_config "$tmp/cc"
  # The right line under the wrong table does not count.
  { echo '[build]'; grep -E "^$n = " "$cc"; echo '[env]'; grep -E "^(${pins[0]}|${pins[1]}) = " "$cc" | grep -v "^$n = "; } >"$tmp/cc"
  expect_flagged "config with $n outside [env] is flagged" "does not force $n" check_cargo_config "$tmp/cc"
done
{ cat "$cc"; echo 'AWS_LC_SYS_SYSTEM_DIR = "/usr"'; } >"$tmp/cc"
expect_flagged "config naming a system directory is flagged" "system library" check_cargo_config "$tmp/cc"
{ cat "$cc"; printf '[target.x86_64-unknown-linux-gnu.aws_lc_0_47_0]\nrustc-link-lib = ["crypto"]\n'; } >"$tmp/cc"
expect_flagged "config with a links override is flagged" "links override" check_cargo_config "$tmp/cc"

# --- mutants: the Dockerfile ---
for n in "${pins[@]}"; do
  sed -E "s/ $n=0/ $n=1/; s/^ENV $n=0/ENV $n=1/" "$df" >"$tmp/df"
  expect_flagged "Dockerfile with $n=1 is flagged" "$n=0" check_dockerfile_pins "$tmp/df"
  grep -vE "^ +$n=0|^ENV $n=0" "$df" | sed -E 's/\\$//' >"$tmp/df"
  expect_flagged "Dockerfile without $n is flagged" "$n=0" check_dockerfile_pins "$tmp/df"
  # A later ENV overriding the pin wins.
  awk -v n="$n" '{print} /^COPY cameras/ {print "ENV " n "=1"}' "$df" >"$tmp/df"
  expect_flagged "Dockerfile re-setting $n to 1 later is flagged" "$n=0" check_dockerfile_pins "$tmp/df"
done
# The pins in another stage only (the ui-build stage) do not count.
awk '/^ENV AWS_LC_SYS_USE_SYSTEM=0/ {skip = 1} skip && /^COPY rust-toolchain/ {skip = 0} !skip' "$df" >"$tmp/df"
sed -i -E 's#^(FROM rust.* AS ui-build)$#\1\nENV AWS_LC_SYS_USE_SYSTEM=0 AWS_LC_SYS_USE_SYSTEM_x86_64_unknown_linux_gnu=0#' "$tmp/df"
expect_flagged "pins only in another stage are flagged" "builder stage does not end" check_dockerfile_pins "$tmp/df"
# The pins after the cargo build do not reach it.
awk '/^ENV AWS_LC_SYS_USE_SYSTEM=0/ {skip = 1} skip && /^COPY rust-toolchain/ {skip = 0} !skip' "$df" >"$tmp/df"
sed -i -E 's#^(RUN cargo build --release --locked.*)$#\1\nENV AWS_LC_SYS_USE_SYSTEM=0 AWS_LC_SYS_USE_SYSTEM_x86_64_unknown_linux_gnu=0#' "$tmp/df"
expect_flagged "pins after the cargo build are flagged" "do not come before" check_dockerfile_pins "$tmp/df"
sed -E 's/ -p wardenlens-tls//' "$df" >"$tmp/df"
expect_flagged "a builder that does not build wardenlens-tls is flagged" "does not build wardenlens-tls" check_dockerfile_pins "$tmp/df"
sed -E 's/^(RUN cargo build --release) --locked/\1/' "$df" >"$tmp/df"
expect_flagged "an unlocked wardenlens-tls build is flagged" "does not build wardenlens-tls" check_dockerfile_pins "$tmp/df"
awk '{print} /^RUN cargo build --release/ {print "RUN AWS_LC_SYS_USE_SYSTEM=1 cargo build --release --locked -p wardenlens-tls"}' "$df" >"$tmp/df"
expect_flagged "a builder command setting a pin to 1 is flagged" "something other than 0" check_dockerfile_pins "$tmp/df"

# --- mutants: deny.toml ---
for line in '  { crate = "rustls", wrappers = ["wardenlens-tls", "tokio-rustls"] },' '  { crate = "tokio-rustls", wrappers = ["wardenlens-tls"] },' '  { name = "rustls", version = "<0.23.46" },'; do
  grep -vxF -- "$line" "$dt" >"$tmp/dt"
  expect_flagged "deny.toml without ${line# } is flagged" "lacks the ban" check_deny "$tmp/dt"
  awk -v l="$line" '$0 == l {print "  #" substr($0, 3); next} {print}' "$dt" >"$tmp/dt"
  expect_flagged "deny.toml with ${line# } commented out is flagged" "lacks the ban" check_deny "$tmp/dt"
done
sed -E 's/"<0.23.46"/"<0.23.45"/' "$dt" >"$tmp/dt"
expect_flagged "a weaker version ban is flagged" "lacks the ban" check_deny "$tmp/dt"
sed -E 's/wrappers = \["wardenlens-tls", "tokio-rustls"\]/wrappers = ["wardenlens-tls", "tokio-rustls", "wardenlens-cli"]/' "$dt" >"$tmp/dt"
expect_flagged "an extra wrapper is flagged" "lacks the ban" check_deny "$tmp/dt"
sed -E 's/^(  \{ name = "rustls", version = "<0.23.46" \},)/\1\n  { crate = "aws-lc-rs" },/' "$dt" >"$tmp/dt"
expect_flagged "a ban of aws-lc-rs is flagged" "aws-lc" check_deny "$tmp/dt"
sed -E 's/^(  \{ name = "rustls", version = "<0.23.46" \},)/\1\n  { crate = "aws-lc-sys" },/' "$dt" >"$tmp/dt"
expect_flagged "a ban of aws-lc-sys is flagged" "aws-lc" check_deny "$tmp/dt"
awk '/^deny = \[$/ {print "bad = ["; next} {print}' "$dt" >"$tmp/dt"
expect_flagged "deny entries outside a deny array are flagged" "no deny = \\[ array" check_deny "$tmp/dt"

[[ $fail -eq 0 ]]
