# DuskWeave Engineering State

Current-state index: active work, next action, milestone/seal status and the
evidence pointers needed to interpret authority. PR state, candidate SHA and CI
results belong to GitHub; scope and priorities belong to
[the roadmap](MVP_AND_DEFERRED_SCOPE.md); dependency navigation belongs to
[BUILD_ORDER](BUILD_ORDER.md). This file is not a merge log or episode
chronicle. The retired episode chronology remains readable at
[the immutable pre-compaction record](https://github.com/carlitotate12160-tech/DuskWeave/blob/9d6cd89d8349c57dfca67e0a246daf1e5125f339/docs/ENGINEERING_STATE.md);
entries below keep only outcome, tested-source identity, limits and owners.

## 1. Project Identity & Status

- **Project**: DuskWeave. Verify actual worktree, branch and HEAD before delivery.
- **Current phase**: M1 is unsealed. The HTTPS-loop successor amendment
  (DW-HTTPS-LOOP-SLIM-DESIGN-R1) is ACCEPTED by the product owner on
  2026-11-17 (Asia/Jakarta), by conversation approval of the amendment text at
  `0c2bbac4fa96f61504b66840a30b056c2fd1b8b2`. The isolated HTTPS LAB binding
  and its ADR-016 inference exception are ACCEPTED on 2026-11-19
  (Asia/Jakarta), by conversation approval of the amendment text at
  `20ecbcedc569fbac3caffd4bb53762652eecc15b`. The status lines add no rule.
  Delivery status lives on GitHub. No episode, host qualification, public
  LIVE, or seal.
- **Active seals**: `DW-FOUNDATION-001` and `DW-M0-001`; evidence in section 5
  is unchanged.
- **Platform direction**: per the owner direction recorded in
  [the roadmap](MVP_AND_DEFERRED_SCOPE.md#16-mvp-platform-direction-owner-direction-2026-11-17),
  Linux is the MVP core/Broker/acquisition runtime — consistent with accepted
  [ADR-015](adr/ADR-015-execution-boundary.md), which owns the M1
  execution-boundary lane. Windows remains an operator/developer workstation
  with WSL as the preferred development direction; terms and retained
  compatibility stay in the roadmap entry.

## 2. Stage 0 Artifact Checklist & Verification

Bootstrap verification is historical; the full checklist remains in
[the pre-retirement record](https://github.com/carlitotate12160-tech/DuskWeave/blob/d29a1fbb0cb6bdab18e705a0e085e774c0d7a325/docs/ENGINEERING_STATE.md).
Current contributor protocol and quality rules live in [AGENTS](../AGENTS.md)
and [QUALITY_BAR](../QUALITY_BAR.md).

## 3. Exit Criteria Evaluation for `DW-BOOTSTRAP-001`

Completed bootstrap evidence remains in the historical record above; it is not
a new acceptance or a claim that every current artifact was checked then.

## 4. Active Invariants Enforced

Use [PRD-000](prd/PRD-000-product-thesis.md) and
[the invariant index](build-order/00-authority-and-invariants.md).

## 5. Foundation Seal Evidence

- **Authority completeness**: PRD-000..006 and ADR-001..007 are `ACCEPTED`.
- **Coherence**: Historical F1–F7 reconciliation remains recorded. The accepted
  2026-09-29 INV-005 amendment preserves five operational models and
  ordinary-surface zero exposure while allowing bounded campaign-scoped
  operational-secret custody. Refreshed cross-foundation terminology and status
  scans found no new contradiction.
- **Document verification**: The reseal check covered 41 tracked Markdown files
  and 87 relative links with zero broken links; all documents remained below
  400 lines and `git show --check` passes for the sealed baseline.
- **Review**: One refreshed adversarial review covered initial access without a
  foothold, authorized reuse, resumable restart, custody loss, cross-campaign
  isolation, PostgreSQL/evidence contamination, safety freeze,
  termination/withdrawal, in-flight uncertainty, and the distinction between
  disposing DuskWeave-held copies and revoking the client-side credential. No
  blocking contradiction remains.
- **Scope**: This seal accepts the foundation design at baseline
  `f93087b52c480822544bad0fb5d99d17eedf8ac0`. No runtime, tool integration,
  payload implementation, or CI result is claimed.
- **Product-owner action**: The product owner explicitly authorized the
  `DW-FOUNDATION-001` reseal on 2026-09-29 after accepting PRD-010.

Accepted amendment exact-text records stay in their owning documents: the
[roadmap §1.2 entry](MVP_AND_DEFERRED_SCOPE.md#12-autonomous-campaign-delivery-order-owner-direction-2026-10-19)
records the 2026-10-19 autonomous-run amendment acceptance at exact text
`0615fb72c946fd6abf0823692be621096091377c`; the INV-005 foundation amendment is
recorded above; scoped R1/R2/R3 acceptances are recorded in the ADR-015/016 and
M1-contract revision rows. An amendment status not recorded in an owning
document or owner direction is proposed, not accepted.

## 5a. M0 Seal Evidence (`DW-M0-001`)

- **Scope**: accepts the bounded local M0 lane at verified commit
  `669f2f36bf2909f3c28f4018a6ae69e76364b286` — M0A registration/history, M0B
  planning/history, M0C withdrawal/refusal/recovery including C0
  fresh-authority confirmation and the C1a/C1b corrections, plus the assurance
  tooling merged alongside.
- **Evidence**: owner-accepted `DW-DEMO-M0-TWO-ASSETS` — register → assess →
  withdraw → refuse → restart → inspect on two operator-reviewed real-asset
  scopes with live C0 exchanges; bounded Work REVIEW_PASS recorded through the
  PR #31 reconciliation; merged runtime deliveries #21–#30 each with
  exact-master CI; parser boundary qualification 33/17/0/16 (PR #32, run
  37297574836); dependency gate with real negative controls (PR #33);
  exact-master run 37339827937 SUCCESS on the sealed commit.
- **Limits**: local loopback core only — no target observation, acquisition,
  execution, compromise, reachability or ownership proof is claimed; retained
  demo database `dw_m0_demo_two_assets_20261005` remains evidence, not
  authorization. The scoped historical RED-evidence gap remains
  UNVERIFIED-not-PASS; the DSN rotation/reference sync remains IDE attestation.
  The seal grants no `DW-DOMAIN-001`, no target runtime, no LLM integration and
  no five-model scaffolding. `DW-FOUNDATION-001` is unchanged.
- **Product-owner action**: the product owner explicitly accepted the
  Work-reviewed demo evidence and authorized the M0 seal on 2026-10-05.

## 6. Current slices and next action

**Active direction (owner, 2026-12-07):** the short dev-host delivery lane under
[roadmap section 1.7](MVP_AND_DEFERRED_SCOPE.md#17-mvp-devlive-delivery-direction-owner-direction-2026-12-07)
and [ADR-015 section 8](adr/ADR-015-execution-boundary.md#8-mvp-dev-host-delivery-and-formal-promotion-owner-direction-2026-12-07)
supersedes the fixed-slot `DW-M1-PUBLIC-HTTPS-RUNTIME-RELEASE-R2` and
`DW-M1-PUBLIC-HTTPS-R2-CLOSURE-R1` handoffs; do not restart their rollover,
repinning or artifact-only steps. `dw-qualify dev-deploy` and the embedded
`dw-boundary-launcher` native verifier (`dev_host_native`) are merged
([PR #184](https://github.com/carlitotate12160-tech/DuskWeave/pull/184), with
#185 and #186); they are not a pending delivery. Host activation, live
SQL/Docker qualification and any target contact remain unclaimed until
separately authorized and executed on coordinated infrastructure.

**Latest merged delivery:** `DW-M1-R1a` generic Execution Broker slice,
[PR #197](https://github.com/carlitotate12160-tech/DuskWeave/pull/197), merged as
`e7ab2557e38ebec62ac2ff19f753c7cc92df8f2b`: `migrations/0043_generic_broker_core.sql`,
`src/capability/**`, the CLI fixture `Broker::dispatch` wiring in
`src/m1_run_effect/https_loop/fixture.rs` and `tests/capability_broker.rs`, per
[the slice design](design/DW-M1-R1a-broker-slice.md). No live target contact or
M1 seal is claimed.

**Historical provenance (earlier merged delivery):**
`DW-M1-PUBLIC-HTTPS-CANDIDATE-BRIDGE-R1`,
[PR #183](https://github.com/carlitotate12160-tech/DuskWeave/pull/183), candidate
`a620ac596e22fb640dac8a75863543cd9b12f41c`, merged as
`71b774f10c0f022777d7cc2d8a63fde0b0ec0a0d` over PR #182 /
`82139e4be3ba4ffac5624be81382fb4f62c723aa`, added the operator-only
`dw-qualify public-release candidate-bridge` walking skeleton over retained
unapplied preparation `06696693-5b7b-4af4-8d22-5e38e8098bee`
(`PREPARED_UNAPPLIED`, fresh reconcile `CONSISTENT_UNAPPLIED`, intent SHA256
`87d9da6210e0b06d939929751fd2c15960be059464f76181fc8668105e9712c9`, descriptor
SHA256 `880d0fb88ff14360ce293f9a7fac9877646b622bb67aede6948cd76b8f223971`),
exercising a root-owned private mount-namespace candidate manifest view through
the unchanged installed core and sudo launcher to a deliberate
fail-before-connect sentinel without host activation
(`current_qualified=false`, `native_qualification="UNVERIFIED"`,
`pilot_ready=false`, `applied_manifest=false`, `applied_sql_row=false`; no
native PASS, acceptance, or seal claimed here). Prior merged PR #182
(`DW-M1-PUBLIC-HTTPS-RELEASE-PIN-R2`) advanced the opt-in
`dw-qualify public-release` (`--features operator-tooling`, Linux) baseline
source pins (`RELEASE_BASELINE_COMMIT` / `RELEASE_BASELINE_TREE`) to the
reviewed source containing merged PR #180 and PR #181; prior merged PR #181
(`DW-M1-SDK-PROVIDER-KEY-FILE-R1`) extended credentialed Genai SDK inference
profiles with explicit Linux protected provider-key file loading
(`DEEPSEEK_API_KEY_FILE`) while preserving `DEEPSEEK_API_KEY`, credential-free
fixtures, and legacy curl profiles; prior merged PR #180
(`DW-M1-PUBLIC-HTTPS-DEPLOYMENT-CLOSURE-R1`) extended opt-in
`dw-qualify public-release` with `prepare-deployment` (`PREPARED_UNAPPLIED`) and
fresh-process read-only `reconcile-deployment` (`CONSISTENT_UNAPPLIED`) over the
[PR #176](https://github.com/carlitotate12160-tech/DuskWeave/pull/176) schema-4
release bundle. Prior M1 delivery provenance — including R4 native
qualification ([PR #163](https://github.com/carlitotate12160-tech/DuskWeave/pull/163)),
the bounded Pro-v2 fixture-DNS/HEAD episode
(`08c56935-7ee7-4532-9383-89720fc74740`, D4 occurred 458ms before DNS expiry and
recorded 52712ms after; schema-repair expiry untested;
[PR #167](https://github.com/carlitotate12160-tech/DuskWeave/pull/167)), public
HTTPS worker/admission/lineage/integration/release-prep (#170–#176), and merged
CI shard balancing ([PR #177](https://github.com/carlitotate12160-tech/DuskWeave/pull/177))
— remains preserved in those owning PRs and the immutable pre-compaction record
at [`2763b2d61e1def391bec6a444579e69f35552a89`](https://github.com/carlitotate12160-tech/DuskWeave/blob/2763b2d61e1def391bec6a444579e69f35552a89/docs/ENGINEERING_STATE.md).
Same-run public DNS acquisition/refresh, native host/root/network release
qualification, pilot execution, historical evidence gaps, and M1 seal remain
closed/unclaimed; live PR/candidate/CI state belongs to GitHub.

**Delivered fixture orchestration:** `DW-M1-HTTPS-LOOP-SKELETON-R1` (merged via
PR #159 at `4b0bba6c956c3e853f248ff25759d9f5bc408f74`) delivered the bounded
four-decision HTTPS-loop walking skeleton (`m1_https_loop_v1`) over schema
`0037` (`migrations/0037_https_loop.sql`), `duskweave m1-run`, SDK fixture
transport (`127.0.0.1:18083`), and deterministic DNS/HEAD fixtures under the
accepted
[ADR-013 refresh exception](adr/ADR-013-capability-contract.md#candidate-https-loop-dns-refresh-2026-11-17),
[ADR-016 run](adr/ADR-016-execution-broker.md#4c-candidate-https-loop-run-2026-11-17),
[enabling contract](contracts/M1-enabling-architecture.md#9-candidate-https-loop-successor-2026-11-17),
and
[orientation consistency note](contracts/M1-external-orientation-decision-loop.md#candidate-https-loop-consistency-2026-11-17).
Fixture orchestration only: no live HTTPS readiness, execution permission, or
M1 seal is claimed.

**Latest completed product evidence (bounded historical observation):**
On 2026-11-16 the explicitly authorized Oracle ARM64 episode
`live-episode-niagamas-20261116r1` on tested source `7ea3b90` (delivered through
PR #155) completed D1 → real DNS → Terrain → D2 in 73.558 seconds, exit `0`:
two provider calls, two decisions/history entries, one effect and one Terrain
history. Resolver `1.1.1.1` returned `206.189.93.100` for `niagamas.com`
(rcode `0`, TTL `1799`); D2 retained the hypothesis on `terrain_0` with
predecessor feedback. This is a routing observation — not HTTPS proof, an M1
seal, permanent qualification or reusable provider/target authorization; its
binding windows were finite. Deployment detail, custody/inspect evidence and
the report root are in
[the immutable record](https://github.com/carlitotate12160-tech/DuskWeave/blob/9d6cd89d8349c57dfca67e0a246daf1e5125f339/docs/ENGINEERING_STATE.md).

**Also delivered:** the bounded Rust-genai SDK transport lane (accepted
[ADR-016 §4b](adr/ADR-016-execution-broker.md#4b-candidate-rust-genai-sdk-transport-amendment-2026-10-28)
and enabling contract §8, merge `a85afcb` via #132) and the DNS selector
contextual-reference/entity-ordinal fix (#120, `e11f62f`), qualified on Windows
fixtures. These are not a seal, paid-provider qualification or live
qualification; legacy libcurl remains only for its explicitly retained old
profiles and M0 consumers.

**Current assigned work (`DW-M1-R1b`, CI only, branch `m1-r1b-ci-gate`):**
require a pinned Gitleaks secret scan through `ci-ok` and classify plain Markdown under `docs/design/` into the
documentation lane; no runtime change. The scan is static credential-leak
detection supporting INV-005, not the complete sensitive-data boundary. PR, CI
and review state belong to GitHub.

**Next action:** complete R1b delivery (required CI and the assigned review).
The capability after it is selected from evidence; this section keeps no second
pilot sequence.

**Deferred outside this slice:** production campaign-run registration and
Mission/session-fence integration of `execution.campaign_runs`
([design section 8](design/DW-M1-R1a-broker-slice.md#8-explicitly-deferred-scope)).
AUD-005 remains open maintenance debt; neither R1a nor R1b completes it.

**Offline boundary carried from
[PR #190](https://github.com/carlitotate12160-tech/DuskWeave/pull/190)** (merged as `2409670`,
`DW-FIX-M1-PUBLIC-HTTPS-DECISION-CONTEXT-R1`): migration `0042` is a draft
overlay applied to no deployed database. That delivery is `NOT_READY_DEV_HOST`: schema `0041` lacks
the required effect-snapshot function, and schema `0042` differs from the
dev-host verifier's embedded `0041` assertion corpus (the autonomous and the
successor pack assertions). Compatible schema/verifier integration is a
remaining dependency of a later assigned delivery; it is not a reason to bypass
the dev-host probe, and it performed no release promotion, no `0042`
application on any host and no M1 seal. Earlier bounded observations (including
the retained `BLOCKED_NATIVE` debug-binary timing observation and the expired
retained preparation `06696693-5b7b-4af4-8d22-5e38e8098bee`) are historical
provenance: expired consent or windows grant no authority, and any later
episode needs fresh owner admission, a concrete window and consent. Same-run
public DNS acquisition/refresh remains deferred, and historical evidence gaps
remain open/unclaimed.

## 7. Unresolved constraints

Current open items with their owning references. Historical entries marked
FAIL/NOT READY/UNQUALIFIED describe those episodes, not present verdicts.

| Item | Status | Owning reference |
| --- | --- | --- |
| Native Windows M1 control-root/ACL qualification | OPEN — deferred for MVP; retained Windows code, tests and dev tooling unchanged, not relabeled PASS | [operator guide](RUN_M1_AUTONOMOUS_FIXTURE.md); retained evidence `D:/DuskWeave-build/rust-1.94.1/reports/deepseek-pro-profile-r4` |
| TTL-bounded premise and repair under a stale premise | OPEN | [enabling contract](contracts/M1-enabling-architecture.md) premise/freshness rules; [historical qualification ledger](M1_TERRAIN_INFORMED_DNS_QUALIFICATION.md) |
| HTTPS admission prerequisites | OPEN — fresh authorization, accepted profile and qualified live boundary required before execution | [roadmap §1.2](MVP_AND_DEFERRED_SCOPE.md#12-autonomous-campaign-delivery-order-owner-direction-2026-10-19) |
| Original R2 real-provider + fixture-DNS external harness | PARTIAL / NOT READY — incomplete snapshots can produce an unsupported COMPLETE verdict; a final persistence failure can retain a COMPLETE disposition; malformed typed receipts can interrupt the recovery schedule; missing/wrong-scope evidence can default to BLOCKED_BEFORE_SEND | 16 November handoff §14; evidence root `/home/ekoku/duskweave-build/rust-1.94.1/reports/real-provider-fixture-dns-r2-pro-v2-20261115/fix1-offline/`; a separate harness from the PR #139 LAB episode in section 8 |
| Original-recovery restricted-role credentials | BLOCKED/UNVERIFIED — five legitimate restricted-role credentials remain unavailable; positive direct-login and original inspect/recover/recover evidence remain BLOCKED/UNVERIFIED | 16 November handoff §14; same evidence root |
| Parked Rust operator release-descriptor port | PARKED — intentionally outside delivered scope | PR #155 delivery notes; branch `implement/operator-release-cli-r1` |
| GitGuardian dashboard disposition, incidents 40144272/40144273 | UNVERIFIED — repository literals verified as synthetic test sentinels; dashboard state not checked | PR #155 delivery notes |
| Attribution of the two recorded `current_authority_unavailable` refusals and populated-upgrade evidence | OPEN/UNATTRIBUTED — the confirmed heartbeat-fence mechanism does not establish historical cause; upgrade refresh stays UNVERIFIED | [historical record](https://github.com/carlitotate12160-tech/DuskWeave/blob/9d6cd89d8349c57dfca67e0a246daf1e5125f339/docs/ENGINEERING_STATE.md); PR #151 delivery notes |
| Audit debt: named McCabe debts, host-bound coverage, CI performance | OPEN | [roadmap §1.3–1.5](MVP_AND_DEFERRED_SCOPE.md#13-audit-disposition-attached-to-these-deliveries) |

## 8. Historical episode index

Outcome, tested-source identity and carried limits only; full detail lives in
the owning PRs and
[the immutable record](https://github.com/carlitotate12160-tech/DuskWeave/blob/9d6cd89d8349c57dfca67e0a246daf1e5125f339/docs/ENGINEERING_STATE.md).

| Episode | Outcome / status | Limits carried forward |
| --- | --- | --- |
| Run lease coordination fix (PR #151) | QUALIFIED (Linux): heartbeat-fence mechanism confirmed, then resolved by migration `0034`; 21/21 SQL cases on fresh schema `0034` and on `0033→0034`/`0032→0034` upgrades | Offline/Linux scope; no Windows ACL change; no deployment qualification |
| AUD-007 catalog resolution (PR #150) | Merged: 24 SECURITY DEFINER functions plus `terrain.admit_dns_request` resolved catalog relations through `pg_temp` first; migration `0032` pins `search_path`; fresh-0032 group passed 14/14 and populated-0031 refresh preserved bodies/ACLs/digests | Deployed databases stay unverified until they receive `0032`; no seal |
| Proposal-admission diagnostics + coverage classifier (PR #147) | Merged: closed diagnostic metadata settles on the original call; declarations-only recognizer accepts visibility-prefixed fields; new-head CI coverage gate passed (95.59%) | No deployment qualification; floors stay 90%/80% |
| Schema-0030 successor-pack compatibility (PR #146) | Merged: v2/v3/v4 admission matrix corrected (RED 8/10 → GREEN 10/10, harness `37f7fc9c…`); the bounded provider episode passed admission then refused `current_authority_unavailable` (unattributed) | LIVE readiness not verified by that packet; provider refusal unattributed |
| Final-release LAB qualification R1 + FIX2 (PRs #144/#145) | R1: 16/17 PASS, 1 FAIL classified as a VALID test defect; FIX2's corrected case passed once on fixture b — a 16+1 corpus for delta review, not a fresh 17/17 | Host UNQUALIFIED after finite window expiry; no M1 seal |
| Closed Pro candidate R4-FIX1 + D2 release diagnosis | Linux fresh-0033 group passed 17/17; populated-0032 attempt passed 13/14 with a second silent `current_authority_unavailable`; the heartbeat-fence mechanism was later confirmed and fixed (PR #151) | Both recorded refusals remain OPEN/UNATTRIBUTED — the confirmed mechanism does not establish their historical cause; populated-upgrade evidence stays incomplete; the diagnosis made no production change; Linux results do not qualify Windows |
| Live-DNS LAB lane r2.1/r2.2 (PR #139, closed) | 4/4 LAB scenarios PASS on Oracle ARM64 at `4c59ef2`, qualification `93318766-3139-423d-962b-c91bc588db04` | Witnesses do not qualify a release, M1 seal, provider or public-target run |
| Controlled skeleton → provider wiring → live-DNS direction | Delivered via #74, #107/#109, #116, #117, #118, #120, #122 and #132; merge IDs and per-episode detail are in the immutable record | Fixture/loopback scope only; no live or seal claim |

**Debt remains open:** use
[roadmap sections 1.3-1.5](MVP_AND_DEFERRED_SCOPE.md#13-audit-disposition-attached-to-these-deliveries)
and current candidate metrics. Legacy CLI/M0 behavior remains supported until
tested replacements and compatibility disposition exist. No M1/full-domain
seal, new provider support or blanket Windows full-suite PASS is implied.
