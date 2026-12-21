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
# The crate list comes from crates/, not from the skill. Limits of the scan: it reads a single-line `description = ...` and
# matches a fixed vendor list, so a crate whose description names another vendor (or uses description.workspace) escapes
# it, and a non-driver crate that mentions one of these vendors is wrongly required in the README. A marker-based scan
# (a Cargo.toml key naming a camera driver crate) is a follow-up; the skill's "no driver doc: not DONE" rule backs this up.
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
amend=$(awk '/Amended by #762 \(owner ruling/{p=1} /^- \*\*Message subset/{p=0} p' "$adr")
# shellcheck disable=SC2016 # the bash -c bodies are meant to expand in the child
check "ADR 0012 5.1 amendment closes neolink-debug.patch to the implementer" bash -c 'grep -q "Closed to the" <<<"$1" && grep -q "neolink-debug.patch" <<<"$1"' _ "$amend"
# shellcheck disable=SC2016 # the bash -c bodies are meant to expand in the child
check "ADR 0012 5.1 amendment closes AGPL/GPL source to the implementer" bash -c 'grep -q "Closed to the" <<<"$1" && grep -q "AGPL/GPL" <<<"$1"' _ "$amend"
# The original 5.1 text below the amendment keeps its words (not rewritten) but each carries a pointer to the amendment.
# shellcheck disable=SC2016 # the bash -c bodies are meant to expand in the child
for pq in "confirm\*\*, not clean-room inputs:1" "not facts and not clean-room inputs\*\*:1" "hypotheses from ADR 0002 section 2:2" \
          "if it cannot without reading neolink:1" "ADR 0002's Baichuan statements are not inputs:2" "not a reason to read neolink:1" \
          "needs captures from a real camera:1"; do
  check "ADR 0012 qualifies '${pq%:*}' with a pointer to the #762 amendment" \
    bash -c 'grep -A"$2" -E -- "$1" "$3" | grep -q "#762 amendment"' _ "${pq%:*}" "${pq##*:}" "$adr"
done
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

# Anchors cited in a driver doc: the dotted section numbers (N.N or N.N.N) after a lowercase "note" or "note §", and every
# further dotted number in the same comma list. Prose such as "(Note 3: ...)" or "note 2026-12-20" is not an anchor.
# Lines are joined first so a citation wrapped over two lines is still read. (§) is byte-safe under LC_ALL=C.
anchors_cited() {
  tr '\n' ' ' <"$1" \
    | grep -oP '\bnote +(§)?[0-9]+(\.[0-9]+){1,2}\b(?:[ A-Za-z-]*, *(§)?[0-9]+(\.[0-9]+){1,2}\b)*' \
    | grep -oP '[0-9]+(\.[0-9]+){1,2}' | sort -u || true
}
# The skill allows the scale as a table row, a list item (bulleted or numbered), a "Confidence:" line naming the labels, or
# definition lines (**2S**: ...) under a heading whose text names the confidence scale.
# shellcheck disable=SC2016,SC2329 # literal backticks in the pattern; invoked through check
scale_defined() {
  grep -qiE '^\| *[*`]{0,2}(2S|2-source)\b|^ *([-*]|[0-9]+[.)]) +[*`]{0,2}(2S|2-source)\b|^[^|#]*confidence (scale|labels|grades|levels)|^confidence *:.*(2S|1S|INF|-source|inferred).*(2S|1S|INF|-source|inferred)' "$1" && return 0
  awk '/^#+ /{h = (tolower($0) ~ /confidence/)} h && /^ *[*`]{1,3}(2S|2-source)/{f=1} END{exit !f}' "$1"
}
# "ruling" and an ISO date in one paragraph (a blank line or heading ends it; the Status line is not part of any ruling),
# so a wrapped citation passes and "Ruling" with a date in another paragraph does not.
# shellcheck disable=SC2329 # invoked through check
ruling_dated() {
  awk 'function flush() { if (p ~ /[Rr]uling/ && p ~ /[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]/) f = 1; p = "" }
       /^$/ || /^#/ { flush(); next }
       /^Status:/ { next }
       { p = p " " $0 }
       END { flush(); exit !f }' "$1"
}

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
  check "$b defines its confidence scale (table row, list item, Confidence: line or headed definitions)" scale_defined "$n"
  if grep -qE '\b2S\b|\b2-source\b' "$n"; then
    check "$b says whether its 2S sources share lineage" grep -qiE 'lineage|independent' "$n"
  fi
  check "$b cites the ruling by date (ruling and an ISO date in one paragraph)" ruling_dated "$n"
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
  # The skill's self-check: each anchor cited in the driver doc ("note 4.2", "note §4.2", every item of "note 3.3, 10.2" or
  # "note 9.1 header bytes, 9.2 XOR table") is a heading or {#id} in the note.
  if [[ -f $docs/${note#docs/} && -n $note ]]; then
    while read -r a; do
      [[ -n $a ]] || continue
      check "$b: anchor $a exists in its note" grep -qE "^#+ +(§)?${a//./\\.}([. ]|\$)|\{#${a//./\\.}\}" "$docs/${note#docs/}"
    done < <(anchors_cited "$d")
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
      if [[ $style == list ]]; then c='1-source'; else c='1S'; fi
      printf 'Confidence: %s.\n### 1.2 Sizes\nA size field is 8 bytes (synthetic). Citation: [A] section 3. Confidence: %s.\n' "$c" "$c"
      printf '## Open questions\n- Q1: byte 3 meaning; the owner decides.\n## Sources\n| key | source | licence | how used |\n|---|---|---|---|\n| A | Example spec, section 2 | CC-BY | facts only |\n'
    } >"$d/protocols/synth.md"
    printf '# wardenlens-synth\nProtocol note: docs/protocols/synth.md   Ticket: #1\n' >"$d/drivers/wardenlens-synth.md"
    for h in Supported 'Messages used' Limits 'Failure and reconnect' Security 'Test vectors' Unsupported; do
      printf '## %s\nx\n' "$h" >>"$d/drivers/wardenlens-synth.md"
    done
    printf 'header -> note 1.1\n' >>"$d/drivers/wardenlens-synth.md"
  }
  # NESTED_LC runs the nested test under another locale (LC_ALL=C: a gate run from cron or a minimal container).
  run_nested() { LC_ALL=${NESTED_LC:-${LC_ALL:-}} CAMERA_DRIVER_DOCS_SELFTEST=1 WARDENLENS_DOCS_ROOT=$1 bash "$under_test" >"$tmp/out" 2>&1; }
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
  variant() { # name, style, sed expression, file: a conforming variant that must still pass
    local name=$1 style=$2 expr=$3 file=$4 d
    d=$(mktemp -d -p "$tmp"); mkdocs "$d" "$style"; sed -i "$expr" "$d/$file"
    if run_nested "$d"; then ok "variant accepted: $name"; else bad "variant accepted: $name: $(grep '^FAIL' "$tmp/out" | tr '\n' ';')"; fi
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
  # Anchor lists: every item is checked; prose that merely contains "note N" is not an anchor.
  D=drivers/wardenlens-synth.md
  variant "anchor list 'note 1.1, 1.2' resolves" list '$a sizes (note 1.1, 1.2)' $D
  variant "anchor list with descriptions 'note 1.1 header, 1.2 sizes' resolves" list '$a sizes (note 1.1 header, 1.2 sizes)' $D
  variant "a citation wrapped over two lines resolves" list '$a see note\n1.2 for sizes' $D
  variant "'note §1.2' resolves" table '$a sizes (note §1.2)' $D
  variant "'(Note 3: retries are capped.)' is not an anchor" list '$a (Note 3: retries are capped.)' $D
  variant "capitalised 'Note 9.9 of the vendor manual' is not an anchor (case-sensitive)" list '$a (Note 9.9 of the vendor manual says so.)' $D
  variant "'note 2026-12-20' is not an anchor" list '$a revised note 2026-12-20 by the researcher' $D
  variant "'note 7' (no dot) is not an anchor" list '$a see note 7 below' $D
  mutant "anchor list: second item 'note 1.1, 99.9' dangles" list '$a sizes (note 1.1, 99.9)' $D
  mutant "anchor list: third item of 'note 1.1 header, 1.2 sizes, 9.9 bad' dangles" list '$a x (note 1.1 header, 1.2 sizes, 9.9 bad)' $D
  mutant "anchor list: first item dangles, second resolves" table '$a x (note 9.9, 1.2)' $D
  mutant "wrapped citation 'note\n9.9' dangles" list '$a see note\n9.9 for sizes' $D
  # Locale: the same checks under LC_ALL=C (the section sign is two bytes there).
  NESTED_LC=C variant "LC_ALL=C: 'note §1.2' resolves" list '$a sizes (note §1.2)' $D
  NESTED_LC=C variant "LC_ALL=C: 'note 1.1, 1.2' resolves" table '$a sizes (note 1.1, 1.2)' $D
  NESTED_LC=C mutant "LC_ALL=C: 'note 9.9' dangles" list 's/note 1\.1/note 9.9/' $D
  NESTED_LC=C mutant "LC_ALL=C: 'note §9.9' dangles" list 's/note 1\.1/note §9.9/' $D
  # Scale forms the skill allows, and the cases that must still fail.
  variant "scale as a numbered list" list 's/^Confidence scale:/Scale:/; s/^- `/1. `/' protocols/synth.md
  variant "scale as bold definition lines under a 'Confidence scale' heading" list 's/^Confidence scale:/### Confidence scale/; s/^- `\([a-z0-9-]*\)`/**\1**/' protocols/synth.md
  variant "scale as a Confidence: line naming the labels" list '/^- `/d; s/^Confidence scale:.*/Confidence: `2S` two sources (lineage stated), `1S` one source, `INF` inferred./' protocols/synth.md
  mutant "bold definition lines under a heading that does not name confidence" list 's/^Confidence scale:/### Scale/; s/^- `\([a-z0-9-]*\)`/**\1**/' protocols/synth.md
  mutant "bold definition lines with no heading at all" list 's/^Confidence scale:/Scale:/; s/^- `\([a-z0-9-]*\)`/**\1**/' protocols/synth.md
  mutant "a Confidence: line naming one label only" list '/^- `/d; s/^Confidence scale:.*/Confidence: `1S` one source./' protocols/synth.md
  # Ruling: "ruling" and a date in one paragraph; a wrapped citation passes.
  variant "ruling and date wrapped over two lines" list 's/^Owner ruling 2026-12-20/Owner ruling of\n2026-12-20/' protocols/synth.md
  variant "'Ruling: owner, 2026-12-20' form" list 's/^Owner ruling 2026-12-20/Ruling: owner, 2026-12-20/' protocols/synth.md
  mutant "ruling without a date in its paragraph (a date in another paragraph)" list 's/^Owner ruling 2026-12-20 (recorded on #316)\./Owner ruling recorded on #316.\n\nUpdated 2026-12-20./' protocols/synth.md
  mutant "ruling without a date in its section (a date under the next heading)" list 's/^Owner ruling 2026-12-20 (recorded on #316)\./Owner ruling recorded on #316.\n## Update\nUpdated 2026-12-20./' protocols/synth.md
  mutant "date without the word ruling" list 's/^Owner ruling 2026-12-20/Decided 2026-12-20/' protocols/synth.md
  # A note with no 2S label needs no lineage statement (the skill requires it only for 2S).
  d=$tmp/no2s; mkdocs "$d" list; sed -i '/^- `2-source`/d; s/lineage/origin/' "$d/protocols/synth.md"
  check "a note without 2S needs no lineage statement" run_nested "$d"
  check "the test passes from / under umask 0077" bash -c "cd / && umask 0077 && CAMERA_DRIVER_DOCS_SELFTEST=1 bash '$under_test' >/dev/null"
  check "the test passes on the repo under LC_ALL=C (nested, no self-test)" bash -c "cd / && LC_ALL=C CAMERA_DRIVER_DOCS_SELFTEST=1 bash '$under_test' >/dev/null"
fi

exit $fail
