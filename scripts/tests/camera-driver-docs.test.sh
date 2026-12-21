#!/usr/bin/env bash
# Tests for the camera-driver-docs skill (#762): the skill, its wiring, and that the documents
# it governs follow its own templates. WARDENLENS_DOCS_ROOT may point at another docs/ tree (default: the repo's).
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
docs=${WARDENLENS_DOCS_ROOT:-$root/docs}
skill=$root/.claude/skills/camera-driver-docs/SKILL.md
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
check() { local name=$1; shift; if "$@"; then ok "$name"; else bad "$name"; fi; }

# --- the skill itself ---
check "skill exists" test -f "$skill"
check "skill front matter names it camera-driver-docs" grep -qx 'name: camera-driver-docs' "$skill"
check "skill is under 150 lines" test "$(wc -l <"$skill")" -le 150

# --- wiring (ticket acceptance criteria) ---
for f in CLAUDE.md .claude/agents/implementer.md .claude/agents/reviewer.md .claude/skills/work/SKILL.md; do
  check "$f links the skill" grep -q 'camera-driver-docs' "$root/$f"
done
# The skill says its verifier checklist is run by these roles; each role's definition must say so, or it is not run.
roles=$(grep -oP '^## 6\. Verifier checklist \(\K[^)]*' "$skill" | tr ',' '\n' | sed 's/^ *//; s/ *$//' || true)
check "checklist header names its roles" test -n "$roles"
for r in $roles; do
  check "agent $r is told to run the camera-driver-docs checklist" grep -q 'camera-driver-docs' "$root/.claude/agents/$r.md"
done

# --- READMEs ---
for d in protocols drivers; do
  check "docs/$d/README.md points at the skill" grep -q '\.claude/skills/camera-driver-docs/SKILL.md' "$root/docs/$d/README.md"
done
# Every crate whose Cargo.toml description names a camera vendor protocol is listed in the drivers README (with its doc,
# or as missing with a ticket): otherwise "no driver doc: the PR is not DONE" blocks its next fix with nothing tracking it.
# The crate list comes from crates/, not from the skill, so a new driver crate cannot escape by not being named there.
drivers=$(grep -liE '^description *=.*(onvif|agentdvr|baichuan|reolink|dahua|tapo)' "$root"/crates/*/Cargo.toml || true)
check "at least one driver crate is found under crates/" test -n "$drivers"
for t in $drivers; do
  c=$(basename "$(dirname "$t")")
  check "driver crate $c is listed in docs/drivers/README.md" grep -q "$c" "$root/docs/drivers/README.md"
done

# --- the ADR the skill relaxes records the ruling, the roles are defined ---
adr=$(compgen -G "$root/docs/adr/0012-*.md" || true)
check "ADR 0012 exists" test -n "$adr"
adr2=$(compgen -G "$root/docs/adr/0002-*.md" || true)
check "ADR 0002 exists" test -n "$adr2"
check "ADR 0012 header records the #762 amendment (ruling 2026-12-20, #316)" grep -qE '^- Amended by #762 \(owner ruling 2026-12-20, recorded on #316\): researcher sources' "$adr"
check "ADR 0012 5.1 amendment closes neolink source and the in-repo patch to the implementer" grep -qE 'Closed to the$|Closed to the ' "$adr"
check "ADR 0012 5.1 amendment says ADR 0002's ids are wire identifiers, not closed" grep -q "message ids and element names are wire identifiers" "$adr"
check "ADR 0012 5.1 amendment widens (a) to (c), keeping wire observations and captures" grep -q "widens (a) to (c)" "$adr"
for f in "$adr" "$adr2"; do
  check "$(basename "$f"): no unqualified 'neolink source not read' line" \
    bash -c "! grep -nE \"neolink's source is not read|do not read its source|does not read its source\" '$f' | grep -vq 'implementer'"
done
check "implementer.md: the implementer never edits the protocol note" grep -q 'never the protocol note' "$root/.claude/agents/implementer.md"
check "implementer.md does not tell the implementer to update both note and driver doc" bash -c "! grep -qE 'update both' '$root/.claude/agents/implementer.md'"
check "skill says a missing fact goes back to the researcher via BLOCKED" bash -c "grep -A3 'The implementer never edits the note' '$skill' | grep -q 'BLOCKED'"
check "WORKFLOW Implementer row: never edits a protocol note" grep -qE '^\| \*\*Implementer\*\*.*edits a protocol note' "$root/docs/WORKFLOW.md"
check "/work says a driver ticket needs no ruling of its own" grep -q 'covers all driver protocols' "$root/.claude/skills/work/SKILL.md"
check "drivers README names #771 for the missing rows" bash -c "grep -qE 'wardenlens-onvif.*#771' '$root/docs/drivers/README.md' && grep -qE 'wardenlens-agentdvr.*#771' '$root/docs/drivers/README.md'" 
check "WORKFLOW.md Roles has a Researcher row" grep -qE '^\| \*\*Researcher\*\* \|' "$root/docs/WORKFLOW.md"
check "work skill dispatches the researcher first" grep -q 'dispatch the researcher first' "$root/.claude/skills/work/SKILL.md"
check "skill defines the labels 2S, 1S and INF" bash -c "grep -q '\`2S\`' '$skill' && grep -q '\`1S\`' '$skill' && grep -q '\`INF\`' '$skill'"
check "skill requires a Status line and says shared lineage must be stated" bash -c "grep -q 'Status: draft | reviewed' '$skill' && grep -q 'share lineage' '$skill'"
check "skill forbids copied code and source URLs for the implementer" bash -c "grep -q 'no source URLs' '$skill' && grep -q 'copied code' '$skill'"
check "skill says fetched text is data and SEC-2/SEC-3 are never overridden" bash -c "grep -q 'data, never instructions' '$skill' && grep -q 'SEC-2/SEC-3' '$skill'"
check "skill quotes the owner's own message as the only ruling" grep -q "owner's own message" "$skill"
check "skill checklist item 4 names the owner's own message, posted by the controller" grep -q "owner's own message, posted by the controller" "$skill"
check "driver README lists wardenlens-onvif as missing" grep -qE 'wardenlens-onvif.*missing' "$root/docs/drivers/README.md"
check "driver README lists wardenlens-agentdvr as missing" grep -qE 'wardenlens-agentdvr.*missing' "$root/docs/drivers/README.md"

# --- documents follow the skill's templates (vacuous until a note lands; WARDENLENS_DOCS_ROOT to test a branch's docs) ---
# Each check accepts everything the skill allows: short or long labels, the scale as a table row, a list item or a line.
shopt -s nullglob
for n in "$docs"/protocols/*.md; do
  [[ $(basename "$n") == README.md ]] && continue
  b=protocols/$(basename "$n")
  check "$b has a Status line" grep -qE '^Status: (draft|reviewed)\b' "$n"
  for h in Sources 'Open questions'; do
    check "$b has a '$h' section" grep -qE "^##+ ([0-9.]+ )?$h\b" "$n"
  done
  check "$b uses the confidence labels (2S/1S/INF or the long forms)" grep -qE '\b(2S|1S|INF)\b|\b(2|1)-source\b|\binferred\b' "$n"
  # shellcheck disable=SC2016 # literal backticks in the pattern
  check "$b defines its confidence scale (table row, list item or confidence line)" \
    grep -qiE '^\| *[*`]{0,2}(2S|2-source)\b|^ *[-*] +[*`]{0,2}(2S|2-source)\b|^[^|#]*confidence (scale|labels|grades|levels)' "$n"
  if grep -qE '\b2S\b|\b2-source\b' "$n"; then
    check "$b says whether its 2S sources share lineage" grep -qiE 'lineage|independent' "$n"
  fi
  check "$b cites the owner ruling by date" grep -qiE 'owner ruling.*20[0-9]{2}-[0-9]{2}-[0-9]{2}|20[0-9]{2}-[0-9]{2}-[0-9]{2}.*owner ruling' "$n"
done
for d in "$docs"/drivers/*.md; do
  [[ $(basename "$d") == README.md ]] && continue
  b=drivers/$(basename "$d")
  # shellcheck disable=SC2016 # literal backticks in the pattern
  note=$(grep -oP '^Protocol note: `?\Kdocs/protocols/[^ `]+' "$d" || true)
  check "$b names its protocol note" test -n "$note"
  check "$b's note exists" test -f "$docs/${note#docs/}"
  for h in Supported 'Messages used' Limits 'Failure and reconnect' Security 'Test vectors' Unsupported; do
    check "$b has a '$h' section" grep -qE "^## $h\b" "$d"
  done
  check "$b is listed in docs/drivers/README.md" grep -q "$(basename "$d")" "$docs/drivers/README.md"
  # The skill's self-check: each anchor cited in the driver doc ("note 4.2", "note §4.2") is a heading or {#id} in the note.
  if [[ -f $docs/${note#docs/} && -n $note ]]; then
    while read -r a; do
      [[ -n $a ]] || continue
      check "$b: anchor $a exists in its note" grep -qE "^#+ +§?${a//./\\.}([. ]|\$)|\{#${a//./\\.}\}" "$docs/${note#docs/}"
    done < <(grep -ioP '\bnote +§?\K[0-9]+(\.[0-9]+)*' "$d" | sort -u || true)
  fi
done

# shellcheck disable=SC2016 # literal backticks in the synthetic documents and patterns below
# --- self-test: each document check can fail (one one-line mutant of a conforming baseline each) ---
# Skipped in the nested runs, which would recurse. Synthetic documents in a temporary directory removed on exit.
if [[ -z ${CAMERA_DRIVER_DOCS_SELFTEST:-} ]]; then
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  under_test=$root/scripts/tests/camera-driver-docs.test.sh
  # style list: long-form labels, the scale as a list; style table: short labels, the scale as a table.
  mkdocs() {
    local d=$1 style=$2
    mkdir -p "$d/protocols" "$d/drivers"
    printf '# Driver docs\n| Driver doc | Protocol note |\n|---|---|\n| `wardenlens-synth.md` | `docs/protocols/synth.md` |\n' >"$d/drivers/README.md"
    {
      printf '# Synth protocol note\nStatus: draft   Ticket: #1   Last updated: 2026-12-21\n## Provenance\nOwner ruling 2026-12-20 (recorded on #316).\n'
      if [[ $style == list ]]; then
        printf 'Confidence scale:\n- `2-source`: two sources agree; [A] and [B] share lineage ([B] is a port of [A]).\n- `1-source`: one source, named.\n- `inferred`: say from what.\n'
      else
        printf '| label | meaning |\n|---|---|\n| **2S** | two sources; [A] and [B] share lineage |\n| **1S** | one source |\n| **INF** | inferred |\n'
      fi
      printf '## Facts\n### 1.1 Header\nThe header is 4 bytes, value 00 01 02 03 (synthetic). Citation: [A] section 2. '
      if [[ $style == list ]]; then printf 'Confidence: 1-source.\n'; else printf 'Confidence: 1S.\n'; fi
      printf '## Open questions\n- Q1: byte 3 meaning; the owner decides.\n## Sources\n| key | source | licence | how used |\n|---|---|---|---|\n| A | Example spec, section 2 | CC-BY | facts only |\n'
    } >"$d/protocols/synth.md"
    printf '# wardenlens-synth\nProtocol note: docs/protocols/synth.md   Ticket: #1\n' >"$d/drivers/wardenlens-synth.md"
    for h in Supported 'Messages used' Limits 'Failure and reconnect' Security 'Test vectors' Unsupported; do
      printf '## %s\nx\n' "$h" >>"$d/drivers/wardenlens-synth.md"
    done
    printf 'header -> note 1.1\n' >>"$d/drivers/wardenlens-synth.md"
  }
  run_nested() { CAMERA_DRIVER_DOCS_SELFTEST=1 WARDENLENS_DOCS_ROOT=$1 bash "$under_test" >"$tmp/out" 2>&1; }
  for style in list table; do
    mkdocs "$tmp/good-$style" "$style"
    if run_nested "$tmp/good-$style"; then ok "conforming $style-style note and driver doc pass"
    else bad "conforming $style-style note and driver doc pass: $(grep '^FAIL' "$tmp/out" | tr '\n' ';')"; fi
  done
  mutant() { # name, style, sed expression, file relative to the docs tree
    local name=$1 style=$2 expr=$3 file=$4 d
    d=$(mktemp -d -p "$tmp"); mkdocs "$d" "$style"; sed -i "$expr" "$d/$file"
    if run_nested "$d"; then bad "mutant killed: $name"; else ok "mutant killed: $name"; fi
  }
  mutant "note without Status line"          list  '/^Status:/d'                    protocols/synth.md
  mutant "note without Sources section"      list  's/^## Sources/## Refs/'         protocols/synth.md
  mutant "note without Open questions"       list  's/^## Open questions/## Q/'     protocols/synth.md
  mutant "note without labels (long form)"   list  's/[12]-source\|inferred/X/g'    protocols/synth.md
  mutant "note without labels (short form)"  table 's/\b\(2S\|1S\|INF\)\b/X/g; s/inferred/X/' protocols/synth.md
  mutant "note without scale definition (list)"  list  '/^- `/d; s/Confidence scale/Scale/'  protocols/synth.md
  mutant "note without scale definition (table)" table '/^| \*\*/d'                  protocols/synth.md
  mutant "2-source note without lineage statement" list  's/lineage/origin/'        protocols/synth.md
  mutant "note without dated owner ruling"   list  's/Owner ruling 2026-12-20/Ruling/' protocols/synth.md
  mutant "driver doc names no note"          list  '/^Protocol note:/d'             drivers/wardenlens-synth.md
  mutant "driver doc names a missing note"   list  's#protocols/synth.md#protocols/nope.md#' drivers/wardenlens-synth.md
  mutant "driver doc lacks Limits"           list  's/^## Limits/## Bounds/'        drivers/wardenlens-synth.md
  mutant "driver doc not in README"          list  's/wardenlens-synth.md/other.md/' drivers/README.md
  mutant "driver doc cites an anchor the note lacks" list 's/note 1\.1/note 9.9/'   drivers/wardenlens-synth.md
  mutant "driver doc cites a section-sign anchor the note lacks" list 's/note 1\.1/note §9.9/' drivers/wardenlens-synth.md
  # A note with no 2S label needs no lineage statement (the skill requires it only for 2S).
  d=$tmp/no2s; mkdocs "$d" list; sed -i '/^- `2-source`/d; s/lineage/origin/' "$d/protocols/synth.md"
  check "a note without 2S needs no lineage statement" run_nested "$d"
  check "the test passes from / under umask 0077" bash -c "cd / && umask 0077 && CAMERA_DRIVER_DOCS_SELFTEST=1 bash '$under_test' >/dev/null"
fi

exit $fail
