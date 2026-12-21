#!/usr/bin/env bash
# Adversarial tests (#268 round 2): installing the staged hooks must not break scripts/tests/hooks-staged.test.sh (the pins
# become stale: REVIEWED_DIFF says "nothing breaks in between"), and a stale pin must never let a NON-identical pair pass.
# Every case runs on a throwaway copy of scripts/ and the installed hooks under a mktemp dir; the repository is never written.
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
inst=.githooks

# mkcopy DIR: a copy of scripts/ and the installed hooks (the test files read them relative to their own location).
mkcopy() {
  rm -rf "$1"; mkdir -p "$1/$inst"
  cp -a "$root/scripts" "$1/"; cp -a "$root/$inst/." "$1/$inst/"
  # Other installed files the pin file covers (#366: the provenance allow-list is pinned by its installed hash).
  if [[ -d "$root/.claude/hooks/provenance" ]]; then mkdir -p "$1/.claude/hooks"; cp -a "$root/.claude/hooks/provenance" "$1/.claude/hooks/"; fi
}
# install_into DIR NAME...: the owner installs the named staged hooks (byte copies), and changes nothing else.
install_into() { local d=$1 n; shift; for n in "$@"; do cp "$d/scripts/hooks-staged/$n" "$d/$inst/$n"; done; }
suite_passes() { (cd "$1" && bash scripts/tests/hooks-staged.test.sh >"$tmp/out.log" 2>&1); }

c=$tmp/c
if [[ ! -d "$root/scripts/hooks-staged" ]]; then
  ok "the install-simulation cases are skipped: scripts/hooks-staged is already absent (the whole-suite runs below still run)"
else
mkcopy "$c"
if suite_passes "$c"; then ok "control: hooks-staged.test.sh passes on an uninstalled copy"; else bad "control: hooks-staged.test.sh passes on an uninstalled copy"; fi

mkcopy "$c"; install_into "$c" pre-commit pre-push
if suite_passes "$c"; then ok "after installing every staged hook (pins stale) hooks-staged.test.sh still passes"
else bad "after installing every staged hook (pins stale) hooks-staged.test.sh still passes: $(grep '^FAIL' "$tmp/out.log" | tr '\n' ';')"; fi

mkcopy "$c"; install_into "$c" pre-push
if suite_passes "$c"; then ok "after installing only pre-push hooks-staged.test.sh still passes"
else bad "after installing only pre-push hooks-staged.test.sh still passes: $(grep '^FAIL' "$tmp/out.log" | tr '\n' ';')"; fi

mkcopy "$c"; install_into "$c" pre-commit
if suite_passes "$c"; then ok "after installing only pre-commit hooks-staged.test.sh still passes"
else bad "after installing only pre-commit hooks-staged.test.sh still passes: $(grep '^FAIL' "$tmp/out.log" | tr '\n' ';')"; fi

# A stale pin never helps a non-identical pair.
# shellcheck disable=SC1091 # sourced helper
source "$root/scripts/tests/lib/hook-pairing.sh"
mkcopy "$c"; install_into "$c" pre-commit
printf '#' >>"$c/scripts/hooks-staged/pre-commit"   # installed, then the staged copy is edited again: no longer identical
g=$(hook_staged_gap "$c/scripts/hooks-staged" "$c/$inst" 2>/dev/null)
if [[ "$g" -gt 0 ]]; then ok "a stale pin does not pass a staged file edited after install"; else bad "a stale pin does not pass a staged file edited after install"; fi
mkcopy "$c"; install_into "$c" pre-commit pre-push
printf 'exit 0\n' >>"$c/scripts/hooks-staged/pre-push"
g=$(hook_staged_gap "$c/scripts/hooks-staged" "$c/$inst" 2>/dev/null)
if [[ "$g" -gt 0 ]]; then ok "after install, an appended exit 0 in the staged pre-push fails"; else bad "after install, an appended exit 0 in the staged pre-push fails"; fi
# A pin whose values are garbage is only stale when identical; once the staged file differs, it fails.
mkcopy "$c"; install_into "$c" pre-commit pre-push
sed -i 's/^pre-commit .*/pre-commit INSTALLED_SHA256='"$(printf 0%.0s {1..64})"' STAGED_SHA256='"$(printf 0%.0s {1..64})"'/' "$c/scripts/hooks-staged/REVIEWED_DIFF"
g=$(hook_staged_gap "$c/scripts/hooks-staged" "$c/$inst" 2>/dev/null)
if [[ "$g" -eq 0 ]]; then ok "control: a garbage pin for an identical pair is only stale"; else bad "control: a garbage pin for an identical pair is only stale"; fi
printf '\n' >>"$c/scripts/hooks-staged/pre-commit"
g=$(hook_staged_gap "$c/scripts/hooks-staged" "$c/$inst" 2>/dev/null)
if [[ "$g" -gt 0 ]]; then ok "a garbage pin fails once the pair differs"; else bad "a garbage pin fails once the pair differs"; fi
# A staged dir that is a symlink to the installed hooks dir has no pin file: it must not pass silently as a staged set.
mkcopy "$c"; rm -rf "$c/scripts/hooks-staged"; ln -s "$c/$inst" "$c/scripts/hooks-staged"
g=$(hook_staged_gap "$c/scripts/hooks-staged" "$c/$inst" 2>/dev/null)
if [[ "$g" -gt 0 ]]; then ok "a staged dir that is a symlink (no REVIEWED_DIFF) fails"; else bad "a staged dir that is a symlink (no REVIEWED_DIFF) fails"; fi
# Entries that are neither listed nor checked must still count (kills the mutants "bad entries without dotglob" and "bad
# entries without the symlink branch", which survive every other test).
mkcopy "$c"; printf 'exit 0\n' >"$c/scripts/hooks-staged/.evil hook"
g=$(hook_staged_gap "$c/scripts/hooks-staged" "$c/$inst" 2>/dev/null)
if [[ "$g" -gt 0 ]]; then ok "a hidden staged file whose name has a space fails"; else bad "a hidden staged file whose name has a space fails"; fi
mkcopy "$c"; mv "$c/scripts/hooks-staged/README.md" "$tmp/README.md"; ln -s "$tmp/README.md" "$c/scripts/hooks-staged/README.md"
g=$(hook_staged_gap "$c/scripts/hooks-staged" "$c/$inst" 2>/dev/null)
if [[ "$g" -gt 0 ]]; then ok "README.md that is a symlink to a regular file fails"; else bad "README.md that is a symlink to a regular file fails"; fi
mkcopy "$c"; mv "$c/scripts/hooks-staged/REVIEWED_DIFF" "$tmp/pins"; ln -s "$tmp/pins" "$c/scripts/hooks-staged/REVIEWED_DIFF"
g=$(hook_staged_gap "$c/scripts/hooks-staged" "$c/$inst" 2>/dev/null)
if [[ "$g" -gt 0 ]]; then ok "REVIEWED_DIFF that is a symlink to a regular pin file fails"; else bad "REVIEWED_DIFF that is a symlink to a regular pin file fails"; fi
fi

# The WHOLE hooks-staged.test.sh and every adversarial hooks-staged*.adv.sh (this file excepted) on a tree where every staged
# hook is installed (pins stale) and on a tree with scripts/hooks-staged removed: "nothing breaks" means every one of them
# passes. The suites of one tree run in parallel (each is hermetic: its own mktemp dir and HOME).
run_suites() {  # DIR LABEL: run every suite in DIR concurrently; report one line per suite
  local d=$1 label=$2 f n i=0 pid; local -a pids=() names=()
  (cd "$d" && exec bash scripts/tests/hooks-staged.test.sh >"$tmp/$label.main.log" 2>&1) & pids+=($!); names+=("hooks-staged.test.sh")
  for f in "$d"/scripts/tests/adversarial/hooks-staged*.adv.sh; do
    n=${f##*/}; [[ "$n" == hooks-staged-268-r2.adv.sh ]] && continue
    (cd "$d" && exec bash "scripts/tests/adversarial/$n" >"$tmp/$label.$n.log" 2>&1) & pids+=($!); names+=("$n")
  done
  for pid in "${pids[@]}"; do
    if wait "$pid"; then ok "$label: ${names[$i]} passes"; else bad "$label: ${names[$i]} passes"; fi
    i=$((i + 1))
  done
}
# the owner installed the staged hooks, then deleted the staged copies
mkcopy "$tmp/gone"; if [[ -d "$root/scripts/hooks-staged" ]]; then install_into "$tmp/gone" pre-commit pre-push; fi; rm -rf "$tmp/gone/scripts/hooks-staged"
if [[ -d "$root/scripts/hooks-staged" ]]; then
  mkcopy "$tmp/inst-all"; install_into "$tmp/inst-all" pre-commit pre-push
  run_suites "$tmp/inst-all" "all hooks installed"
fi
run_suites "$tmp/gone" "staged dir deleted"
exit $fail
