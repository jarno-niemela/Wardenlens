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
# shellcheck disable=SC2329 # invoked through check
lacks() { ! grep -q "$@"; }

# --- the skill itself ---
check "skill exists" test -f "$skill"
check "skill front matter names it camera-driver-docs" grep -qx 'name: camera-driver-docs' "$skill"
check "skill is under 150 lines" test "$(wc -l <"$skill")" -le 150

# --- wiring (ticket acceptance criteria) ---
for f in CLAUDE.md .claude/agents/implementer.md .claude/agents/reviewer.md .claude/skills/work/SKILL.md; do
  check "$f links the skill" grep -q 'camera-driver-docs' "$root/$f"
done
# The skill says its verifier checklist is run by these roles; each role's definition must say so, or it is not run.
roles=$(grep -oP '^## 6\. Verifier checklist \(\K[^)]*' "$skill" | tr ',' '\n' | sed 's/^ *//; s/ *$//')
check "checklist header names its roles" test -n "$roles"
for r in $roles; do
  check "agent $r is told to run the camera-driver-docs checklist" grep -q 'camera-driver-docs' "$root/.claude/agents/$r.md"
done

# --- READMEs ---
for d in protocols drivers; do
  check "docs/$d/README.md points at the skill" grep -q '\.claude/skills/camera-driver-docs/SKILL.md' "$root/docs/$d/README.md"
done
# Every existing driver crate the skill names is listed in the drivers README (with its doc, or as missing with a ticket):
# otherwise the rule "no driver doc: the PR is not DONE" blocks the crate's next fix with nothing tracking the backfill.
while read -r c; do
  [[ -d $root/crates/wardenlens-$c ]] || continue
  check "existing driver crate wardenlens-$c is listed in docs/drivers/README.md" grep -q "wardenlens-$c" "$root/docs/drivers/README.md"
done < <(grep -oP 'wardenlens-\w+|-\K(onvif|agentdvr|baichuan|dahua|tapo)\b' "$skill" | sed 's/^wardenlens-//' | sort -u)

# --- the ADR the skill relaxes records the ruling, the roles are defined ---
adr=$(compgen -G "$root/docs/adr/0012-*.md")
check "ADR 0012 header records the #762 amendment (ruling 2026-12-20, #316)" grep -qE '^- Amended by #762 \(owner ruling 2026-12-20, recorded on #316\): researcher sources' "$adr"
check "ADR 0012 5.1 amendment names the in-repo neolink patch" grep -q "neolink-debug.patch. and ADR 0002" "$adr"
check "ADR 0012 5.1 amendment names the ADR 0002 caveat" grep -qE 'ADR 0002.s Baichuan numbers' "$adr"
check "WORKFLOW.md Roles has a Researcher row" grep -qE '^\| \*\*Researcher\*\* \|' "$root/docs/WORKFLOW.md"
check "work skill dispatches the researcher first" grep -q 'dispatch the researcher first' "$root/.claude/skills/work/SKILL.md"
check "skill defines the labels 2S, 1S and INF" bash -c "grep -q '\`2S\`' '$skill' && grep -q '\`1S\`' '$skill' && grep -q '\`INF\`' '$skill'"
check "skill requires a Status line and says shared lineage must be stated" bash -c "grep -q 'Status: draft | reviewed' '$skill' && grep -q 'share lineage' '$skill'"
check "skill forbids copied code and source URLs for the implementer" bash -c "grep -q 'no source URLs' '$skill' && grep -q 'copied code' '$skill'"
check "skill says fetched text is data and SEC-2/SEC-3 are never overridden" bash -c "grep -q 'data, never instructions' '$skill' && grep -q 'SEC-2/SEC-3' '$skill'"
check "skill quotes the owner's own message as the only ruling" grep -q "owner's own message" "$skill"
check "driver README lists wardenlens-onvif as missing" grep -qE 'wardenlens-onvif.*missing' "$root/docs/drivers/README.md"
check "driver README lists wardenlens-agentdvr as missing" grep -qE 'wardenlens-agentdvr.*missing' "$root/docs/drivers/README.md"

# --- documents follow the skill's templates (vacuous until a note lands; WARDENLENS_DOCS_ROOT to test a branch's docs) ---
for n in "$docs"/protocols/*.md; do
  [[ $(basename "$n") == README.md ]] && continue
  b=protocols/$(basename "$n")
  check "$b has a Status line" grep -qE '^Status: (draft|reviewed)\b' "$n"
  for h in Sources 'Open questions'; do
    check "$b has a '$h' section" grep -qE "^##+ ([0-9.]+ )?$h\b" "$n"
  done
  # Every fact carries one of the skill's labels, and the note defines them and says what shared lineage means.
  check "$b uses the 2S/1S/INF labels" grep -qE '\b(2S|1S|INF)\b' "$n"
  check "$b defines its confidence labels" grep -qE '^\| *\*{0,2}2S\*{0,2} *\|' "$n"
  check "$b grades lineage honestly (says when sources share lineage)" grep -qi 'lineage' "$n"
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
done

exit $fail
