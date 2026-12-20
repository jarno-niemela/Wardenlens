---
name: camera-driver-docs
description: >-
  Rules for documenting camera drivers: a cited protocol note (docs/protocols/) and a driver doc
  (docs/drivers/) per driver, clean-room roles, synthetic test vectors, the change rule, both
  templates and the verifier checklist. Use before writing or changing a camera driver crate
  (wardenlens-onvif, -agentdvr, -baichuan, -dahua, -tapo and later ones), and when reviewing one.
---

# Camera driver documentation

ADR 0012 sets the driver architecture and its clean-room rule (5.1); ADR 0014 section 9 sets PR
provenance. This skill is the working rule for the two documents every driver needs. The provenance
check that reads them is #763 (ADR amendment) and #764 (implementation); do not build it here.
First worked example: `docs/protocols/baichuan.md` (#316).

## 1. Two documents per driver
- **Protocol note `docs/protocols/<protocol>.md`**: what goes on the wire. Written from public
  material, never from our code. Every fact has a **citation** (URL plus file or section, or a
  document title and page) and a **confidence**: `2-source` (two independent sources),
  `1-source`, or `inferred` (say from what). Sections: Sources (with licence each), Facts,
  Open questions. A byte layout nobody measured is an open question, not a fact.
- **Driver doc `docs/drivers/<crate>.md`**: what Wardenlens implements. Supported models and
  firmware **as observed** (vendor and model ids only, ARCH-7: no hosts, serials, credentials,
  site counts), messages used, limits, failure and reconnect behaviour, security notes
  (credentials, crypto, hostile-input bounds, SEC-2/3), test-vector strategy, unsupported.

## 2. Clean-room roles
- A **researcher** agent writes or updates the note from public material. An **implementer**
  reads the note and the driver doc, not the sources.
- **No code is copied** from any source, whatever its licence. AGPL projects (neolink) are
  facts only: a researcher may read them for facts; the implementer never opens them.
- **Owner rulings are recorded on the ticket** and cited **by date** in the note's Sources. Example:
  the 2026-12-20 ruling on #316 allows researchers to study public online material, AGPL
  projects included, for facts only. A ruling not on the ticket does not exist.
- Captures of the owner's cameras need an owner ruling on the ticket, are summarised as
  synthetic values, and are never pasted (ARCH-7, the vault scan).
- A layout that public material cannot establish is a question to the owner (`BLOCKED`), not a
  reason to read a forbidden source.

## 3. Test vectors
Synthetic only, built from the note. Every fact a test relies on is cited in the note; the test
names the note section in a comment. A fact the tests need that the note lacks is added to the
note first, with its citation (the change rule).

## 4. Change rule
- A driver change that alters wire behaviour updates the note **and** the driver doc in the same
  PR. A PR that adds a fact cites it. A message the driver newly sends or accepts is a new fact.
- Before DONE, grep the diff for message ids, field names and byte constants, and check each is
  in the note (P8: the doc matches the code in the round that changes it).
- No driver doc, or a driver doc older than the code: the PR is not DONE.

## 5. Templates
Protocol note:
```markdown
# <Protocol> protocol note
Status: draft | reviewed   Ticket: #N   Last updated: YYYY-MM-DD
## Sources
| id | source (URL, file/section or title) | licence | how used | ruling (date, ticket) |
## Facts
| id | fact (synthetic example values only) | citation (source id + location) | confidence |
## Open questions
- Q1: <what is unknown, what would settle it, who decides>
```
Driver doc:
```markdown
# <crate>
Protocol note: docs/protocols/<protocol>.md   Ticket: #N
## Supported       <vendor/model ids and firmware, as observed; how observed>
## Messages used   <message -> note fact ids>
## Limits          <size, depth, rate bounds; SEC-2/3>
## Failure and reconnect   <timeouts (monotonic), backoff, what is reported>
## Security        <credentials, crypto, hostile-input behaviour>
## Test vectors    <where they live, which fact ids each covers>
## Unsupported     <what is refused or ignored, and how it is counted>
```

## 6. Verifier checklist (reviewer, security-auditor, adversary)
1. Both documents exist and are linked from their README; the driver doc names the note.
2. Every fact in the diff's note changes has a citation that resolves, and a confidence.
3. Confidences honest: `2-source` really has two independent sources (a fork or a port of the
   first is not independent); a guess is `inferred`.
4. No copied code: no source snippet, identifier list or comment lifted from an AGPL or other
   source; a ruling it relies on is on the ticket with its date.
5. Open questions listed; none is answered in code without a note update.
6. The driver doc matches the code: messages, limits, failure behaviour (run the section 4 grep).
7. Every test vector traces to a cited fact and is synthetic; no capture, host, serial or credential.
8. Wire-behaviour change: note and driver doc changed in the same PR.

Self-check: `grep -rn 'docs/protocols\|docs/drivers' crates/<crate>` shows the code points at its
documents, and each fact id used in the driver doc exists in the note.
