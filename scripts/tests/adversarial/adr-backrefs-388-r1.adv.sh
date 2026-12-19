#!/usr/bin/env bash
# Adversarial round 1 for scripts/tests/adr-backrefs.test.sh and the ADR 0015 back-references (#388).
# Part 1 runs the check against synthetic ADR fixtures (mutations); part 2 checks the real ADRs at section level.
# shellcheck disable=SC2015
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
check=$root/scripts/tests/adr-backrefs.test.sh
adr=$root/docs/adr
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }

# --- Part 1: synthetic fixtures -------------------------------------------------------------
t=$tmp/tree
amends='- Amends: ADR 0004 section 9 (x), ADR 0008 section 8 (y), ADR 0009 sections 8.1 and 8.7 (z), ADR 0014 sections 2.1 and 3 (w).'
fresh() {
  set -e
  rm -rf "$t"; mkdir -p "$t/scripts/tests" "$t/docs/adr"
  cp "$check" "$t/scripts/tests/"
  printf '# 0015. Synthetic\n\n- Status: proposed\n%s\n- Constrains: ADR 0013 section 2 and ADR 0016 row 23.\n- Number: ok\n\nBody ADR 0010.\n' \
    "$amends" >"$t/docs/adr/0015-synthetic.md"
  # Each listed section has a heading with its pointer, as the section-level check of the test requires.
  declare -A secs=([0004]="9" [0008]="8" [0009]="8.1 8.7" [0014]="2.1 3")
  for n in 0004 0008 0009 0014; do
    {
      printf '# %s. Synthetic\n\n- Amended by ADR 0015 (#372): section 1.\n' "$n"
      for s in ${secs[$n]}; do printf '\n### %s. Section\n\n> Amended by ADR 0015 (#372): x.\n' "$s"; done
    } >"$t/docs/adr/$n-synthetic.md"
  done
  for n in 0010 0013 0016; do printf '# %s. Synthetic\n\n- Referenced by ADR 0015.\n' "$n" >"$t/docs/adr/$n-synthetic.md"; done
  set +e
}
run() { out=$(bash "$t/scripts/tests/adr-backrefs.test.sh" 2>&1); rc=$?; }

fresh; run
[[ $rc == 0 ]] && ok "baseline fixture passes" || bad "baseline fixture fails ($rc: $out)"

fresh; sed -i 's/, ADR 0014 sections 2.1 and 3 (w)//' "$t/docs/adr/0015-synthetic.md"; run
[[ $rc != 0 ]] && ok "0014 dropped from the Amends header fails" || bad "0014 dropped from header, yet exit 0"

fresh; sed -i '/Amended by/d' "$t/docs/adr/0014-synthetic.md"; run
[[ $rc != 0 ]] && ok "0014 without a back-reference fails" || bad "0014 lacks the pointer, yet exit 0"

fresh; sed -i '/Amended by/d' "$t/docs/adr/0008-synthetic.md"; run
[[ $rc != 0 ]] && ok "0008 without a back-reference fails" || bad "0008 lacks the pointer, yet exit 0"

fresh; sed -i 's/ADR 0014 sections 2.1 and 3 (w)/ADR 0014 sections 2.1 and 3 (w), ADR 0012 section 8 (v)/' "$t/docs/adr/0015-synthetic.md"; run
[[ $rc != 0 ]] && ok "a newly listed ADR without a back-reference fails" || bad "0012 listed without pointer, yet exit 0"

fresh; sed -i 's/ADR 0014 sections 2.1 and 3 (w)/ADR 0014 sections 2.1 and 3 (w), ADR 0099 section 1 (v)/' "$t/docs/adr/0015-synthetic.md"; run
[[ $rc != 0 ]] && ok "a listed ADR with no file fails" || bad "ADR 0099 has no file, yet exit 0"

fresh; rm "$t/docs/adr/0015-synthetic.md"; run
[[ $rc != 0 ]] && ok "no ADR 0015 file fails closed" || bad "no ADR 0015 file, yet exit 0"

fresh; sed -i 's/^- Amends:.*/- Amends: nothing named here./' "$t/docs/adr/0015-synthetic.md"; run
[[ $rc != 0 ]] && ok "an Amends header naming no ADR fails closed" || bad "empty Amends header, yet exit 0"

# A line wrap inside "ADR 0014" hides it from the grep; the fixed list must still catch it.
fresh; sed -i 's/ADR 0014 sections/ADR\n  0014 sections/' "$t/docs/adr/0015-synthetic.md"; run
[[ $rc != 0 ]] && ok "a wrapped 'ADR\\n0014' is caught by the required list" || bad "wrapped ADR 0014, yet exit 0"

# References only (Constrains, body) must not be required to say "Amended by".
fresh; run
[[ $rc == 0 ]] && ok "Constrains and body references are not treated as amendments" || bad "references treated as amendments ($out)"

# --- Part 2: the real ADRs, at section level --------------------------------------------------
a15=$(compgen -G "$adr/0015-*.md" | head -n1)
header=$(awk '/^- Amends:/{f=1} f&&/^- (Constrains|Number):/{exit} f' "$a15" | tr '\n' ' ' | tr -s ' ')

# Every "ADR 00NN section S must carry", "Amendment to ADR 00NN section S" and "(amends ADR 00NN section S)" in ADR 0015's
# body names a section its Amends header lists for that ADR.
while read -r n s; do
  entry=$(grep -o "ADR $n section[s]\? [^(]*" <<<"$header" | head -n1)
  if grep -qE "(^|[ ,])$s([ ,]|$)" <<<"${entry//and/,}"; then ok "header lists ADR $n section $s"
  else bad "ADR 0015 body amends ADR $n section $s, but its Amends header lists only: ${entry:-nothing}"; fi
done < <(grep -oE '(ADR 00[0-9]{2} section [0-9.]+ must (carry|also)|Amendment to ADR 00[0-9]{2} section [0-9.]+|amends ADR 00[0-9]{2} section [0-9.]+)' "$a15" \
  | grep -oE 'ADR 00[0-9]{2} section [0-9.]+' | awk '{print $2, $4}' | sed 's/\.$//' | sort -u)

# The section-level pointers of AC1: the heading of each amended section is followed by its pointer.
pointer_after() { # file, heading regex
  awk -v h="$2" '$0 ~ h {f=1; next} f && /^#/ {exit} f && /^> Amended by ADR 0015/ {found=1; exit} END {exit !found}' "$1"
}
f08=$(compgen -G "$adr/0008-*.md" | head -n1); f09=$(compgen -G "$adr/0009-*.md" | head -n1); f14=$(compgen -G "$adr/0014-*.md" | head -n1)
pointer_after "$f08" '^### 8\. ' && ok "ADR 0008 section 8 carries its pointer" || bad "ADR 0008 section 8 has no pointer"
pointer_after "$f09" '^### 8\. TLS' && ok "ADR 0009 section 8 carries its pointer" || bad "ADR 0009 section 8 has no pointer"
for h in '^#### 2\.1 ' '^#### 2\.2 ' '^### 3\. ' '^### 6\. '; do
  pointer_after "$f14" "$h" && ok "ADR 0014 $h carries its pointer" || bad "ADR 0014 $h has no pointer"
done
exit "$fail"
