# Run the controlled autonomous fixture

The original deterministic lane uses the production supervisor and restricted
PostgreSQL owners with fixture inference and DNS. SDK qualification adds loopback
provider HTTP. The separately bound provider-fixture lane replaces only inference;
live acquisition remains a later, independently qualified slice. Fixture success
proves the connected workflow and makes no live target claim.

The SDK lane below uses fresh v5 permission / v3 run bindings. Existing v4
permission / v2 run bindings retain their explicitly selected legacy transport. [ENGINEERING_STATE](ENGINEERING_STATE.md#6-current-slices-and-next-action)
owns delivery/readiness; [the lifecycle record](workflows/DW-IMPLEMENT-M1-INFERENCE-LIFECYCLE.md#r2-completed-runtime-and-qualification-ledger)
indexes tested assertions. Neither a guide nor old qualification grants new consent.

## SDK loopback qualification and fresh consent

The SDK lane pairs `m1_inference_permission_v5`,
`m1_autonomous_run_request_v3` and `m1_context_pack_autonomous_v3` with
`autonomous-dns-fixture-v2`, `controlled_fixture` and the existing
`reasoning-bounded-v1` timers. Register fresh consent with the exact selected
profile/recipient; old permissions and old run versions cannot select SDK.
Keep the existing registration/context/seed fields and finite campaign limits.
The request explicitly names the same `inference_profile` as its permission.
SDK v5 requires the fixed 16384-byte per-call request budget because the SDK
performs serialization/counting internally. Lower request budgets refuse;
preflight is not an estimate authorizing a larger transfer. Context and intent
still obey their separately admitted caps.

| Explicit SDK profile | Fixed recipient | Infrastructure credential |
| --- | --- | --- |
| `fixture-genai-responses-v1` | `http://127.0.0.1:18083/responses` | Fixed synthetic fixture auth; no provider key |
| `deepseek-genai-responses-low-v1` | `https://api.deepseek.com/responses` | `DEEPSEEK_API_KEY_FILE` (Linux) or `DEEPSEEK_API_KEY`; separate fresh authorization required to call |
| `deepseek-genai-v4-pro-low-v1` | `https://api.deepseek.com/responses` | `DEEPSEEK_API_KEY_FILE` (Linux) or `DEEPSEEK_API_KEY`; fresh consent must explicitly name Pro |

For credentialed Genai SDK profiles (`deepseek-genai-responses-low-v1`,
`deepseek-genai-v4-pro-low-v1`, `deepseek-genai-v4-pro-low-v2`),
`DEEPSEEK_API_KEY_FILE` selects a Linux protected key file alongside compatible
historical `DEEPSEEK_API_KEY` environment use:

- **Selector-only handoff**: the supervisor forwards only `DEEPSEEK_API_KEY_FILE`
  to admitted credentialed SDK decision children and never opens, reads, or
  copies its bytes into child environment/argv. Credential-free fixtures,
  acquisition children, unknown explicit profiles, and legacy curl profiles
  never receive or resolve `DEEPSEEK_API_KEY_FILE`. Retained legacy curl
  profiles (`deepseek-responses-*` and v1 `autonomous-dns-provider-fixture-v1`)
  keep their existing `DEEPSEEK_API_KEY` environment behavior.
- **Linux file policy**: `DEEPSEEK_API_KEY_FILE` requires Linux and an absolute
  path opened via `openat2` with `NO_SYMLINKS` (rejecting symlinks in any path
  component), regular file, `nlink == 1`, owner `root` or effective process UID,
  exact mode `0400` or `0600`, raw content `<= 4096` bytes including at most one
  trailing LF or CRLF, and one non-empty UTF-8 token with no remaining
  whitespace or control characters. The file is read as a literal token;
  dotenv assignments and shell expressions are neither parsed nor evaluated.
  Store only the raw API key. A `DEEPSEEK_API_KEY=` prefix would become part of
  the token. Non-Linux file selection refuses safely as `live_key_invalid`.
- **Conflict and refusal**: when `DEEPSEEK_API_KEY_FILE` is set, `DEEPSEEK_API_KEY`
  must be absent (including an empty raw variable). Dual-source SDK launch
  refuses (`live_key_invalid`) without spawning a child, and an empty, missing,
  unsafe, or malformed file fails inside the SDK boundary (`live_key_invalid`)
  without falling back to `DEEPSEEK_API_KEY` or sending. Inspect/recover/stop
  still require neither key nor file selector.

The closed Pro profile uses `deepseek-v4-pro`, low effort, 4096
reasoning-inclusive output tokens, non-streaming, `store=false` and no tools.
It is recommended for new episodes after separate qualification and fresh
consent; Flash permission never upgrades to Pro. Pro requires forward migration
0033, with 0032 applied first where absent. Its v5 controlled-fixture and v6 LIVE
semantic admission grants no execution authority; LAB keeps the fixture profile.
Offline SQL, loopback and missing-key assertions do not qualify the provider or
a LIVE installation. Qualify the actual integrated installation separately before
an authorized real-provider episode.

Only the fixture profile permits loopback HTTP. Port 18083 has no override;
if occupied, refuse and preserve its owner. The owning `m1_genai_integration`
test target starts the synthetic HTTP provider, registers fresh consent and
invokes the actual CLI. It uses explicit schema revision 0022 through the
existing restricted native bootstrap; its default remains 0021 for legacy
qualification. The test custodian must hold the dedicated Cargo target and
cluster-role fixture ownership for the whole action.

```text
cargo test --locked --test m1_genai_integration sdk_real_cli_completes_feedback_and_fresh_key_free_recovery -- --exact --test-threads=1
```

Inside that authorized fixture session, the operator CLI remains:

```text
duskweave m1-run --input <fresh-registered-sdk-run.json> --timing-profile reasoning-bounded-v1
duskweave m1-run-stop --run <run-id>
duskweave m1-run-inspect --run <run-id>
duskweave m1-run-recover --run <run-id>
```

Inspect/recover/stop require their existing Broker configuration and no inference
key. They preserve durable identities and never repeat inference or DNS.
Possible sends remain charged; incomplete/unknown responses do not publish a
usable proposal or open repair. SDK repair is limited to the existing eligible
codec errors and one reserved repair call. Raw HTTP/provider content and private
reasoning do not enter ordinary output or persistence. Historical decisions
still require current owner admission before any consequence.

The offline episode is **synthetic provider + DNS fixture**. It qualifies
orchestration and executed adapter boundaries, not real-provider cognition,
paid-provider quality, live target facts, Linux acquisition or production
readiness. The installed DeepSeek profile is not invocation authority.

### Dependency and distribution obligations

The vendored SDK is pinned at `a9504f1fe3641b4d21a8c44bea4379bed4394f4b` with
the five identified boundary/evidence files patched and one exact trailing-
whitespace correction in `src/adapter/adapters/zai/mod.rs`. Source and combined
patch identities are in `third_party/genai/source-manifest.json`. Snapshot
hashes identify canonical Git LF text; the provenance guard also accepts a CRLF
checkout without changing content, membership or conflict-marker checks. Retain its
MIT/Apache notices and modified-source notices. The locked TLS graph also
contains permissive ISC, BSD-3-Clause, Zlib and CDLA-Permissive-2.0 components.
The manifest retains the exact `webpki-root-certs` certificate-data LICENSE
text/provenance. Redistributing that data, including in an embedding binary,
must make its license text available alongside the data. A Cargo cache alone
does not fulfill distribution obligations. This packet does not implement or
qualify release packaging. Dependency curation/audit still applies to the
complete graph and final candidate; no additional license is implicitly allowed.

## What the owner should see

The retained legacy v4/v2 successor qualification uses
`m1_inference_permission_v4`, `m1_autonomous_run_request_v2` and the provider-independent
`autonomous-dns-fixture-v2` run profile in `controlled_fixture` mode. The run
request explicitly selects `fixture-responses-v1` or
`fixture-chat-completions-v1`, bound to the registered permission. Its closed
CLI bootstrap hint is `--timing-profile reasoning-bounded-v1`; it grants no
authority. Local protocols require no provider key and cannot fall back to a
network provider. Numerical policy lives in
[ADR-016](adr/ADR-016-execution-broker.md#selected-successor-timing-policy-reasoning-bounded-v1).

Successor inspect/recover includes `inference_profile` and
`recorded_decisions`. Each retained proposal keeps its actual intent,
`disposition`, original times and separate `current_use` limitation. A
`recorded_stale_premises` first decision defers with zero DNS; a stale second
decision may complete historical recording. Neither grants current dispatch.
Diagnostic-v2's optional `reported_guard` records a delivered closed guard
report, separately from the parent's observed cause and exit code. Missing
reports and exit 124 do not establish an exact terminating guard.

One start completes two decisions and one fixture action, with no `continue`,
copying results or intermediate approval. The terminal JSON contains:

| Field | Completed fixture |
| --- | --- |
| `status` | `completed` |
| `execution_mode` | `controlled_fixture` |
| `decision_count`, `decision_history_count` | `2`, `2` |
| `effect_count`, `terrain_history_count` | `1`, `1` |
| `dispatch_granted` | `false` (proposals grant no execution permission) |
| Decision/attempt/result identifiers | Stable across inspect, duplicate start and recovery |

The regression inspects committed owner records and asserts that Decision 2
cites the actual first decision and newly qualified Terrain, rather than merely
printing these counts. An eight-seed scenario checks real producer/consumer fit.

## Isolated demonstration on the owned Windows fixture service

### Successor Windows qualification

The [final source-bound matrix](workflows/DW-FIX-M1-FIXTURE-SUPERVISOR-RUST.md#final-windows-qualification-2026-10-25)
records the completed four-action Rust-supervised Windows qualification. Do not
repeat it for documentation changes or reuse its evidence names. A future assigned
qualification uses fresh database/report names, one owner for normal/instrumented
targets and cluster-role fixtures, the rebuilt native helper's absolute path and
the existing `tests/support/m1_lifecycle_qualification.py` consumer.

Follow [native helper setup](RUN_M1_NATIVE_INFERENCE.md#native-fixture-qualification).
Clean only selected coverage workspace profiles, preserve compiled artifacts and
historical evidence, then run the qualifier with the assigned `--database-name`
and `--report`. It requires all four full action summaries and nested T8, stops
on first failure and preserves redacted logs/metadata and truthful cleanup/omissions.
The 900s Cargo-action policy is not a product timer or measured latency guarantee.
Pinned llvm-cov 0.9.1 refuses `--no-report` with `--no-clean`; the qualifier's
current tested commands own that invocation, not historical snippets.

### Previously delivered skeleton demonstration

Use the Rust 1.94.1 / PostgreSQL 17 [native setup guide](RUN_M1_NATIVE_INFERENCE.md#native-fixture-qualification).
[The skeleton record](workflows/DW-IMPLEMENT-M1-AUTONOMOUS-SKELETON.md) is historical implementation evidence.
No production/client database or old live consent is usable for this fixture.
With no other shared-target or role-fixture owner running, in PowerShell:

```powershell
Set-Location D:/DuskWeave-ci-complexity
$env:CARGO_TARGET_DIR='D:/DuskWeave-build/rust-1.94.1/normal'
Remove-Item Env:DEEPSEEK_API_KEY -ErrorAction SilentlyContinue
python tests/support/m1_native_bootstrap.py --database-name dw_native_skeleton_owner_demo_20261020 --report D:/DuskWeave-build/rust-1.94.1/reports/skeleton-owner-demo -- cargo test --locked --test m1_run_postgres -- --test-threads=1 --nocapture
```

The bootstrap qualifies/reuses owned `dwpg-r3`, creates a fresh disposable database
and narrow logins, applies actual migrations and keeps credential values private.
An existing database/report name is refused: choose a new owned name for a later
run; do not delete retained evidence to rerun. It prints a sanitized progress
heartbeat while building/testing, then the test result and terminal receipt.

## Operational commands

For runs on the retained legacy v4/v2 binding, use v4 permission and explicit
`inference_profile`, as exercised by `tests/m1_inference_lifecycle.rs` and its
private support. Launch with
`m1-run --timing-profile reasoning-bounded-v1 --input <registered-v2-run.json>`;
the timing hint is a CLI flag, not a request/context JSON field. Keep the registered
profile/recipient/settings and request binding identical. The following v1/v3
shape remains a supported legacy lane, not a v2 example.

A deployed legacy fixture run requires an already registered Mission with current
contact permission, all nine v3 disclosure classes, fixture profile/mode and
finite budgets for both decisions. Infrastructure connections remain the
existing [native-inference configuration boundary](RUN_M1_NATIVE_INFERENCE.md).
The run request version is `m1_autonomous_run_request_v1`; it carries `run_id`,
`run_profile`, `execution_mode`, absolute `deadline_at_ms`, the existing typed
`context` request and 1–8 ordered `seed_names` (`asset_ref`, `name`). Seeds must
match the admitted candidates/contact policy; names are never extracted from
LLM prose. Maximum request size is 16384 bytes. `m1-run-phase` is a private fixed
child protocol, not an operator step.

```text
duskweave m1-run --input <registered-fixture-run.json>
duskweave m1-run-inspect --run <run-id>
duskweave m1-run-stop --run <run-id>
duskweave m1-run-recover --run <run-id>
```

Stop prevents subsequent release; withdrawal continues to use the existing Mission
command. Hard parent death may prevent a final terminal receipt. Fresh inspect
reports a lost supervisor lease as UNKNOWN. Recovery makes at most three database
redelivery attempts; it does not restart phases, refill quota, repeat inference,
reacquire DNS or promise a successful outcome. Committed history remains historical.
An ACK outage can leave a durable result before the caller knows it committed.

Withdrawal and other fenced writers distinguish a *known transaction rejection*
from an unknown outcome. A failed exit whose receipt names the same operation
with a serialization rejection (`rejected` / `serialization_retry`) means the
transaction provably did not commit — for example when a concurrent
`session_fences` epoch bump aborts the serializable writer. Only that known
rejection may resubmit the same operation identity, bounded, after the premise
is re-checked. `commit_unknown`, storage errors, conflicts and unreadable
output are unknown: the durable state is not proven and resubmission must not
be assumed. Re-minting the operation UUID turns a known rejection into a false
new operation and must never be used to force a green result.

Lease and deadline qualification also depends on the database clock agreeing
with host monotonic time. On this Windows/WSL2 lane `clock_timestamp()` has
been observed stepping backwards by hundreds of milliseconds, which can admit
a lease renewal after the host-observed expiry. Such a host is UNQUALIFIED for
final serial qualification; environment clock recovery is an owner-managed
operations task, not a test or product change.

### Linux-local development qualification

Use native Linux Rust 1.94.1 CLI, test and fixture-supervisor ELF binaries, with
Linux-only Cargo artifacts and process-local `TMPDIR` on a private ext4 location;
product-control roots must be owned/private `0700` directories. The WSL source
worktree may remain on DrvFS. If its Git-for-Windows worktree link cannot be
resolved by native Git, point process-local `GIT_DIR`/`GIT_WORK_TREE` at the real
existing metadata/source; do not rewrite `.git` or global configuration.

The task-local driver uses the maintained `Fixture(..., ci=False)` owner against
the explicitly qualified `dwpg-r3` service and runs the registered SQL worker
through its native supervisor. A report-owned fixed executable bridge may forward
Docker argv/stdin literally to the existing Windows docker.exe; this is development
provisioning I/O, not Unix custody proof for Windows descendants. Keep provider
keys absent, fixture databases fresh, actions serial and full sanitized logs/counts.

The normal Linux SQL wrapper intentionally selects its hosted-CI `dwpg --ci`
service; leave that wrapper unchanged. Local direct-worker evidence and hosted
CI/coverage/security are separate. A fresh-worker PASS does not establish
populated forward-refresh preservation. Current results and remaining checks
belong in [engineering state](ENGINEERING_STATE.md#6-current-slices-and-next-action).
Native Windows control-root qualification remains unresolved; Linux success
neither repairs its ACL implementation nor qualifies a provider, deployment or
LIVE target episode. Preserve all product deadlines and explicit fresh consent.

### Run lease coordination and authority fencing

Builds containing run lease coordination require migration 0034. It replaces
`execution.private_live_mutation_guard()` and `execution.run_renew(uuid)` so that
heartbeat lease renewals on `execution.autonomous_control` validate liveness
monotonically before taking the campaign authority transaction lock. Pure
liveness updates (`lease_until_ms` monotonically forward up to `clock_timestamp() + 2000ms`,
`status` unchanged, matching caller `writer_oid`) update the row directly under
row lock, preventing `current_authority_unavailable` release refusal during active
supervisor heartbeats. Full authority mutations, non-monotonic candidates,
unqualified callers or stopped runs continue to take or enforce the campaign fence
and fail closed.

### Proposal-admission diagnostics

Builds containing proposal diagnostics require migration 0031 for detailed failure
retention. The frozen release does not emit this metadata. A diagnostic settlement
against an older schema fails conservatively; it never silently drops the detail
and reports confirmed accounting. Pair the supported schema with the candidate
before a provider episode; do not upgrade a retained evidence database in place.

The optional `inference[*].reported.proposal_diagnostic` object contains a version,
closed reason, and optional structural kind/known field. `unclassified` means the
member cannot be identified safely; it is not a raw member path or value. The
terminal `schema_repair_exhausted` disposition and execution refusal are unchanged.
Inspect/recover retain original call identities and metadata without new sends or
backfilling old rows. Absence on a historical row is unavailable evidence.

### Start configuration and terminal diagnostics

After input validation, start parses the selected configuration for core, Broker,
Cognition, Trajectory and Terrain before opening a connection, hashing the binary
or creating a run. Keep the existing `file` / `env-local` selection: file deployments
do not need URL environment variables, and conflicting sources refuse. Failure
prints only `config_owner` from the closed owner vocabulary and `error` category.
Windows also requires `SystemRoot`; the provider profile requires the configured
control root, whose actual ownership/ACL qualification remains at its existing boundary.
An API key is not a start prerequisite: an offline provider-profile decision can
durably report `live_key_missing`. Inspect/recover/stop need their existing Broker
configuration, without the other start configurations or an inference key.

The [diagnostics FIX](workflows/DW-FIX-M1-RUN-DIAGNOSTICS.md) adds optional
`diagnostics` containing closed `m1_run_phase_diagnostic_v1` records. Each phase
has at most one immutable record. `cause_source=child_report` labels an allowlisted
child error; `parent_observed` labels a parent observation. `exit_code` is the actual
signed process status, when available. Exit 124 alone does not identify a watchdog.
`elapsed_ms` measures parent time from child launch, including bounded terminal
observation; it does not measure a provider stage or prove an effect.

`diagnostic_publication=committed` means the started phases' diagnostic records are
available. `pending_or_unknown` means the current receipt has safe
`pending_diagnostics` whose SQL acknowledgment is unavailable; fresh inspect may
resolve a committed record. `unavailable` means durable diagnosis is absent or
incomplete. Old runs are never backfilled with inferred causes. If the summary
itself cannot be read, a local pending receipt reports `status=unavailable` and
does not invent effect/history counts. Existing UNKNOWN effect/commit semantics
remain; a diagnostic record cannot prove success or authorize replay.

After child termination, publication may use the remaining original run budget
even when the phase deadline has expired. If that budget or the database is
unavailable, the pending/unavailable distinction above still applies; recovery
does not reconstruct a missing record.

A single completed provider decision followed by `owner_view_requested` remains
distinct from `completed` with two decisions, one fixture DNS result, Terrain and
history. Recovery is database-only and never fabricates missing diagnostics or
continues an owner view, provider call, repair or fixture effect.

Existing v1/v2 inference, manual operator-reviewed Terrain intake, M0 assessment,
withdrawal and inspect/recovery commands remain supported. Fixture source labels
cannot promote a result into live authority. Foundation/M0 seals are unchanged;
there is no new M1 acceptance, deployment qualification or target authorization.

## Provider-fixture lane: opt-in, not inherited consent

Retained legacy instructions: this lane keeps the v4/v2 bindings on its
explicitly selected legacy transport. New SDK episodes instead use
`m1_inference_permission_v5`, `m1_autonomous_run_request_v3` and
`m1_context_pack_autonomous_v3` from the SDK section above; never mix the
bindings or their consent and timer values.

For this retained legacy successor lane, bind `m1_inference_permission_v4` and
`m1_autonomous_run_request_v2` to `autonomous-dns-fixture-v2`, `controlled_fixture`,
`inference_profile: deepseek-responses-low-v1`. Pass the CLI timing hint
`--timing-profile reasoning-bounded-v1` at start. Only inference contacts
`https://api.deepseek.com/responses`. The closed profiles select `deepseek-flash`,
text-only non-streaming output, no tools and 4096 output tokens; `low` selects
`reasoning.effort="low"` while `deepseek-responses-reasoning-v1` remains the
explicit `high` variant. Prefer `deepseek-responses-low-v1` for this measured
lane: one authorized episode observed the high variant exhausting all 4096
reasoning-inclusive tokens on Decision 2 while the low variant completed with
3343 reasoning + 460 visible tokens. That is one observation, not a latency or
reliability calibration; both profiles keep honest `incomplete` handling and
there is no endpoint/model fallback. DNS stays `dns-routing-fixture-v1`
with no target/resolver socket; Terrain source stays `fixture_dns_acquisition`.
Local protocol profiles never consume the key or fall back to DeepSeek.

Before any provider contact:
- Finish offline qualification on the actual candidate/platform and review the
  packet's measured limits, uncertainty and unresolved checks.
- Register a new campaign with explicit `m1_inference_permission_v4` binding that
  exact run/profile/mode/recipient, all nine permitted classes, current non-nil
  terms reference and explicit terms approval, finite capacity and UTC window.
- Review the actual initial Mission/seeds, disclosure and window. This guide,
  a key, accepted architecture and an old episode supply no consent. Operational
  campaign identities/window/terms are not prefilled or fabricated by tests.
- Provision/qualify the private operator-owned local control root before start.
  Set `DW_M1_RUN_CONTROL_ROOT` in the owning process to
  `D:/DuskWeave-build/rust-1.94.1/provider-fixture-control`. Existing roots require
  inspection and qualified reuse, never deletion or clearing stop markers.
  Windows ownership/DACL must restrict access to the operator, SYSTEM and
  Administrators; reparse/remote/traversal paths refuse. Do not change host policy.
- Supply `DEEPSEEK_API_KEY` only through the infrastructure environment boundary.
  The supervisor explicitly forwards it only to inference children after run
  admission; acquisition children, deterministic runs, inspect and recovery do
  not receive or need it. Never put it in input JSON, arguments or reports.

Use the same single `m1-run --input` entrypoint. There is no phase-by-phase
operator input. Keep the same trusted control-root configuration across
`m1-run`, `m1-run-stop`, `withdraw`, and `m1-terrain-record`. Run-stop and
withdrawal still write monotonic `<run>.run-stop` and `<e>.<c>.campaign-stop`
markers; retained legacy markers stay effective and are never deleted or
reassigned. `m1-terrain-record` instead uses a campaign lock and
generation/pending premise state (`<e>.<c>.premise.lock`,
`<e>.<c>.premise/state.json`), aborting before SQL if local control fails to
begin and invalidating prior runs before slow SQL. A new supervised run binds
its immutable `<run>.premise-binding/binding.json` once at initial `DecisionOne`
launch, while later phases and children load only. The parent keeps renewing the
run lease while local preparation waits, and spawns a phase only after the lease
renews and the original phase deadline still holds.
Markers/EOF only revoke local work: they do not commit SQL authority and
cannot resume a run. Direct SQL writers still require their common fence;
inspection and recovery remain database-only and never clear pending state or
create bindings.

`m1-terrain-record` reports the local-control acknowledgment separately from the
SQL `publication` and `history` fields:

| `local_control` | Meaning |
| --- | --- |
| absent | Nothing to report. Either an acquired guard published and acknowledged `pending=false`, or local control was not attempted: no control root is configured, the command does not record, or the input was refused before the guard. |
| `unresolved` | Local state is not resolved or not known. Pending history, a crash, a generic error or a failure before publication leave `pending=true`; after an ambiguous publication failure neither state is proven. |
| `published_durability_unconfirmed` | The resolved state is visible and a later run can bind it, but its directory acknowledgment failed. The command exits non-zero with `run_control_durability_unconfirmed`. Do not repeat the intake. |

The same acknowledgment failure before SQL refuses the intake with
`run_control_durability_unconfirmed` and leaves the visible `pending=true`
state. The acknowledgment is a directory sync on Linux. Windows has no such
step, so a successful rename is all that is confirmed there; neither platform
claim covers storage hardware that ignores flushes.

A new premise or run-baseline directory is also synced into the control root
before any record is written in it. If that fails, the command refuses with
`run_control_durability_unconfirmed`; the empty directory remains and later use
of it refuses.

There is no clear or resume procedure for a blocked campaign scope. Preserve its
control files and historical records, and reconcile outstanding durable
obligations under their existing no-effect recovery contracts. Retire the
blocked scope before any separately owner-authorized replacement campaign with
its own current registration, permission, qualification and premises. A new
campaign identifier is not permission to evade unresolved effects or budget
obligations.

The canonical finite successor allocations and independent clocks are in
[ADR-016's timing table](adr/ADR-016-execution-broker.md#selected-successor-timing-policy-reasoning-bounded-v1),
implemented by `src/m1_inference_profile.rs`. Bind that profile and full two-decision
capacity before start; insufficient original campaign/window/run remainder refuses.
No lease, repair, cancellation or accounting step renews permission or refreshes TTL.
Legacy v1/v3 profiles keep their original allocations; never mix their consent
or timer values into a successor request.

The second immutable pack must resolve to the actual first decision and issued
owner-qualified fixture result, retaining original perception/expiry. A genuine
retain, defer, stop, view request or capability gap is legal; do not force DNS or
restart a paid episode to obtain a preferred strategy. A second proposed effect
is recorded, not executed. Two HTTP responses alone do not demonstrate feedback.

Inspect durable generation/repair identities and states when attributing calls:
`completed_charged_unused_repair_reserved` alone does not prove repair was unused.
Unknown consumption remains charged. Inspect/recover with the key absent must
make zero further provider/effect requests; recovery is database-only.

For current demonstration evidence and missing prerequisites, read
[ENGINEERING_STATE](ENGINEERING_STATE.md#6-current-slices-and-next-action).
Offline fixtures prove owner wiring/failure semantics, not LLM cognition,
live target facts or an M1 seal. A failed/partial paid episode stays recorded;
do not replay it to obtain a preferred strategy or a successful-looking report.

## Accepted SDK transport transition (delivered)

The accepted amendment's trusted `rust-genai` SDK adapter replaced this lane's
owned direct-libcurl inference transport under the semantic
`dw-inference-intent-v1` binding; see
[ADR-016 section 4b](adr/ADR-016-execution-broker.md#4b-candidate-rust-genai-sdk-transport-amendment-2026-10-28)
and
[enabling contract section 8](contracts/M1-enabling-architecture.md#8-candidate-rust-genai-sdk-adapter-amendment-2026-10-28).
The SDK runtime was delivered by PR #132 (merge `a85afcb`). Its bindings,
profiles, consent, commands and qualification are owned by the
[SDK section](#sdk-loopback-qualification-and-fresh-consent) above and by
[ENGINEERING_STATE](ENGINEERING_STATE.md#6-current-slices-and-next-action);
the v4/v2 lanes above remain supported as retained legacy instructions.

Current SDK support: real inference may use the consented
`deepseek-genai-responses-low-v1` profile, but acquisition remains
`controlled_fixture`. Real target acquisition still requires a separately
delivered and qualified Linux runtime. Each episode still requires fresh
consent — no existing run, episode or approval carries over.

## Linux LAB build storage (owned Oracle ARM64)

The LAB deployment on `pica-arm-01` uses `boundary/qualify/qualify.sh`
(`service`, `release`, `install-bundle`, `lab-database`, `lab-bind`,
`build-storage`, `build-only`).
For the local exporter-attach candidate, Docker starts the exporter as PID1 with
its fixed UID and network disabled. The launcher connects to both containers
before READY, sends the exporter its independent REQUEST and START, and stages
one bounded capture frame through capture stdout EOF before forwarding it on
the exporter's parent-owned attach input. The exporter returns only the safe
RESULT; the launcher sends ACK after the core has durably handled that result.
The input stays open through ACK. Historical unresolved `transport.pending`
markers still block confirmed disposal, while new attempts dispose through
container and namespace custody.

Qualify that candidate from the fresh source with `build-storage`,
`lab-database`, `release`, then `lab-bind`, recording each exit status.
Preserve the prior installed binaries, manifest bytes and metadata, and image
digest before `release`; restore and verify them after the packet-owned tests
and workers finish. Do not run `prepare-host.sh` for this refactor. This
procedure does not make a candidate the permanent installed release.

The frozen final-release bundle instead uses explicit fresh destinations; its
no-argument legacy forms above stay reserved for the retained attach fixture.
The bundle and the SHA-tagged image name the frozen release source
(`8c6f752e27c8d47671d3e71a86bf55c9aae6f2db`); the checked-out driver carrying
`qualify.sh`, this guide and the test harness is a separate later commit —
never describe the bundle as a build of the driver. After the prior installed
binaries, exact manifest bytes/metadata and image digest are preserved in a
protected root:root/0700 backup:

The `lab-database` SOURCE_DIR is an operator-verified Git export. Before root
imports the export's bootstrap helper or executes its migrations, the operator
pins the intended committed driver revision by full SHA — the later
deployment-driver commit, a different identity from frozen release source
`8c6f752e27c8d47671d3e71a86bf55c9aae6f2db` — exports it with
`git -c core.autocrlf=false -c core.eol=lf archive --format=tar --output=<owned-path> <revision>`
(per-invocation options; never a machine or global Git configuration change),
transfers the archive as bytes (for example `scp`, never text redirection),
and compares the complete extracted tree against `git ls-tree -r <revision>`:
exact membership plus every file's raw blob OID via `git hash-object
--no-filters` or the equivalent Git blob SHA-1 over raw bytes — including
`tests/support/m1_native_bootstrap.py` and every migration input. Missing,
extra, type/mode or byte mismatches refuse the source; the pinned revision and
comparison result stay in the existing execution evidence. `tar -d` proves
only extracted-file/archive equality — useful for transfer, never Git
identity. This operator comparison is the Git-byte verification `lab-database`
requires; the command itself enforces only the separate custody checks below
(protected ancestry, root-owned regular files, link and write rules) and never
inspects Git content.

- `install-bundle <bundle-dir>` verifies the exact seven-file membership
  (four binaries plus the three `third_party/genai` notices), protected bundle
  directories/ancestry, root-owned regular members with nlink=1 and no
  group/other write, and all seven pinned digests before installation.
- `lab-database <source-dir> <database> <role-prefix> <config-dir>` requires
  Git-byte-verified source with protected root-owned directories/ancestry,
  bootstrap helper and migration inputs, all without group/other write. It
  provisions a fresh `dw_native_` schema-0030 fixture on the owned service and publishes
  protected configuration: root-owned/group-`duskweave-core` 0750 directory,
  six runtime DSNs and `environment.json` 0400 owned by core, and a
  root:root/0400 administrative `test-environment.json` core cannot read.
- `lab-bind <image-ref> <database> <report-dir>` binds only when the installed
  hashes equal the frozen bundle, reuses the image-worker byte check and
  writes one LAB qualification row plus the same manifest schema and finite
  86400000-ms validity.

The physical harness then requires absolute `DW_M1_LAB_CONFIG_ROOT` and
`DW_M1_LAB_REPORT_ROOT` in its own environment; absent or partial values
refuse before credentials are read or a connection is made. Run selected
physical cases one at a time with `--ignored --exact --test-threads=1
--nocapture`, requiring exactly one executed test per case.

For release preparation without deployment side effects, run
`bash boundary/qualify/qualify.sh build-only <name>:<tag>` from the verified
exported source tree. It reuses the same locked/offline build pipeline and
fixed worker Dockerfile as `release`, but derives its source from the
script's own export (`boundary/qualify/../..` resolved to a physical path)
rather than the retained attach export, and requires an explicit unqualified
`name:tag` image reference that must not already exist. It stops after the
image build: `install_release` and the service/lab-database/lab-bind steps
are never reached, so installed binaries, `deployment.json`, sudoers and
database state stay unchanged, and Go module resolution stays offline. The
image identity is bound to the exported candidate — for example
`dw-final-release-prep-20261109:<full candidate SHA>`. A build-only image is
a source-bound artifact for review, not an installed or qualified release;
binding, service/database provisioning and final qualification remain
separate later operations under their own fresh identities.

Build output, caches and temporary writes must land on a separately
mounted ext4 block volume at `/srv/duskweave-build`; source, reports,
toolchains, Docker, containerd and PostgreSQL stay on the boot
filesystem. The `release` and `build-storage` commands fail closed
before any compiler or Docker write when the mount is absent, not a
mountpoint, a symlink, shares a device with `/`, `/var/lib/docker` or
`/var/lib/containerd`, is not ext4, or carries foreign content —
including names beginning with dots. Each existing fixed output/cache/
temporary component (`normal`, `go-cache`, `tmp`, `tmp/go`, `tmp/build`,
`go-release`, `boundary-release`, `coverage`) must itself be a real
root-owned directory on the same filesystem: no symlink, file, nested
mount or group/world write. Newly created fixed directories receive the
same validation before consumption. The check emits only mount identity
and fixed failure categories.

Prerequisite: an operator-provisioned owned volume at the fixed path
(UUID fstab entry with `_netdev`; iSCSI auto-login). Rollback: the
volume holds only rebuildable outputs — losing it fails closed; the
retained `/srv/duskweave/build` tree is untouched: its retired
build outputs are never consulted, while the explicitly retained Cargo
dependency cache under it may still be read by builds.
Limits: the separate filesystem removes the demonstrated build-writeback
stall of containerd temporary-layer unmount; it is not a readiness
guarantee against other device/VM coupling. The original 5000-ms
preparation deadline is unchanged and re-measured, never raised.

### Pro v2 resource-profile successor (migration 0035 / fixture mirror)

`deepseek-genai-v4-pro-low-v2` uses timing hint
`--timing-profile reasoning-bounded-pro-v2` with a newly registered v5
controlled-fixture/run-v3 request explicitly naming that inference profile.
Use it only with schema migration `0035` installed and reviewed (`--schema-revision 0035`
for fixture bootstrap; companion loopback mirror `fixture-genai-v4-pro-low-v2`
exercises the deterministic fixture lane without provider calls or credentials).
Canonical limits are in
[ADR-016](adr/ADR-016-execution-broker.md#pro-v2-resource-policy-reasoning-bounded-pro-v2-2026-11-14);
never enlarge an existing registration or substitute the profile after failure.
The hint must match the actual request and durable run; it grants no authority.
Prepare binaries, database and fixture before obtaining fresh finite consent,
then require sufficient remaining Mission/permission time at admission.
Retain safe before/after PostgreSQL snapshots as files. A later provider
attempt stops on failure without automatic retry and must complete D2 plus
key-free inspect/recover before claiming full episode PASS. LIVE qualification
and real-target authorization remain separate from this fixture procedure.

### LIVE/LAB context clarification (schema 0036)

Current v4 producers require migration `0036_live_context_purpose.sql` before
new inference. It preserves existing identity/scope/disclosure checks and the
historical question while admitting the exact routing-oriented wording only
for matched v4 pack/run identities. Seeds remain premises behind opaque asset
references; DNS is optional. `view_request` still terminates explicitly as
`owner_view_requested`; it does not fetch a view or launch another decision.
Fixture success proves wiring, not consistent paid-model action selection.

The current tooling qualifies the reviewed context-purpose source baseline and
schema `0036`. Historical PR154 descriptors and reports remain archived; they do
not qualify the changed runtime. Retained database roles/configuration and build
cache are reused where compatible; no pilot database is reprovisioned.

### Candidate Linux Pro-v2 LIVE qualification tooling

`boundary/qualify/qualify.sh candidate <subcommand>` qualifies the fixed
Linux/ARM64 deployment using the existing custody, package, install and binding
owners. The release descriptor is version `2`, schema `0036`, with closed
`release_baseline_commit`/`release_baseline_tree` pins for the reviewed runtime.
Actual build-source and driver identities are the clean successor HEAD/tree;
no arbitrary baseline argument or source-verification bypass is exposed.

- `package`, `verify-descriptor`, and `render-binding` are offline operations.
  `release_descriptor.py verify-source` additionally verifies the pinned Git
  baseline tree and exact production/build-input equivalence. Production edits,
  including qualification test-registration edits, require a newly reviewed pin.
- Privileged operations retain root host/driver custody, `0400` ownership,
  pre-load `.live-dns-owner`, strict clean environment, read-only sudoers checks,
  ext4/nested-mount isolation and quiescence across retained databases/sinks.
- Current source remains `/srv/duskweave/src/linux-prov2-qual-r1`; retained build
  cache remains `/srv/duskweave-build/linux-prov2-qual-r1`. New bundle, install
  backup and binding receipts use `/srv/duskweave/reports/live-context-purpose-r1`.
  Historical `/srv/duskweave/reports/linux-prov2-qual-r1` is preserved.
- For this source-only runtime update, rebuild Rust core/launcher with the
  locked/offline build environment after `candidate build-storage`; reuse the
  verified unchanged Go workers/image. Package all four exact binaries. The
  full `candidate build` continues to require a fresh build root and image;
  it is not the incremental update procedure.
- Reuse `dw_native_linux_prov2_qual_20261115r1`, its seven owners and protected
  `/etc/duskweave/m1/linux-prov2-qual-r1` custody/config. Apply only the new atomic
  migration `0036` under its existing administrative owner after quiescence.
  The release verifier checks all ten unchanged `0035` definitions plus exact
  `0036` `execution.assert_successor_pack`, and all seven direct role sessions.
  `provision-db` remains a fresh-database command and now provisions `0036`.
- `install` retains staged replacements, prior-binary/manifest backups and
  honest `INCOMPLETE` receipts without automatic rollback. `bind` issues a fresh
  finite LIVE manifest/reference and one SQL INSERT; read-only `reconcile`
  independently verifies installed/package/image/database identities. Unknown
  write acknowledgements require reconciliation, never an automatic retry.
- Reconcile immediately before a freshly authorized LIVE episode. A successful
  provider call or legitimate defer/view-request terminal is not DNS/D2 success.
  Record actual decisions, calls, effects, Terrain and key-free recovery.

### HTTPS LAB schema 0038 and release tooling

The closed HTTPS LAB lane pairs `m1_https_loop_v1`,
`autonomous-https-genai-lab-v1`, `live`, purpose `HTTPS_LOOP_LAB`, and
loopback SDK profile `fixture-genai-v4-pro-low-v2` (`http://127.0.0.1:18083/responses`,
timing hint `--timing-profile reasoning-bounded-pro-v2`) with synthetic seed
`head.duskweave.test`, DNS resolver `192.0.2.53` (`dns-routing-v2`, `m1_dns_ipc_v1`),
HEAD target `198.51.100.10:443` (`https-head-v1`, `m1_https_ipc_v1`, path `/`),
and pinned synthetic root CA `duskweave-https-lab-root-v1`
(`boundary/fixtures/https-lab-root-v1.pem`). This closed tuple grants no public
LIVE authorization, redirect traversal, body ingestion, or paid-provider usage.

- Offline schema `0038` verification runs `tests/m1_https_lab_postgres.rs` through
  `tests/support/m1_native_bootstrap.py --schema-revision 0038` alongside retained
  schema `0037` (`tests/m1_https_loop_postgres.rs`) and `0036` (`tests/m1_live_dns_sql.rs`).
- `boundary/qualify/https_lab.sh` provides offline `package`, `verify-descriptor`,
  `verify-source`, and `render-binding` commands. Privileged host commands (`build-storage`,
  `build`, `provision-db`, `install`, `bind`, `reconcile`) target the pinned ARM64 Linux
  host under clean-environment custody and are executed only after exact-candidate review.

### Dev-host deployment lane (`dw-qualify dev-deploy`)

Under [the dev/live delivery direction](MVP_AND_DEFERRED_SCOPE.md#17-mvp-devlive-delivery-direction-owner-direction-2026-12-07),
an authorized operator updates the existing owned Linux ARM64 dev host
(`dw_native_public_https_deploy_r1_20261202` and `/etc/duskweave/m1/public-https-deployment-r1`
over `dw-live-dns-20261030-pg`) using locked release-profile binaries without
per-iteration R2 rollover or formal release repinning:

**Host forwarding prerequisites (operator-owned; `dev-deploy` does not change
them):** when the host firewall denies routed traffic by default, it needs narrow
accept rules for TCP 443 from `10.203.0.0/24` entering on `dvh+`:

- **Rule A**, required for every `dev-deploy`: out `dvrh+`, destination
  `203.0.114.10` only (the native verifier's synthetic target).
- **Rule B**, required before a public HTTPS functional episode: out the host
  uplink interface.

Return traffic relies on the firewall's established/related accept. A rule being
present is not evidence of readiness. Changing host firewall rules needs the
owner's explicit authorization.

1. **Stage protected input (`0o400`/`0o600`, root-owned, `<= 32768` bytes):**
   write a closed `m1_dev_host_deploy_v1` JSON document at
   `/etc/duskweave/m1/dev-host-deploy/request.json` naming a fresh `operation_id`,
   clean `source_root`/`source_commit`/`source_tree`, `operator_sha256`,
   `artifact_dir` and the four binary `(size, sha256)` specs, `image_digest`,
   `native_test_exe`/`native_test_sha256`, global `resolver_ipv4`, and an
   active finite validity window `[valid_from_ms, valid_until_ms)`.
2. **Execute one dev-deploy operation:**
   `dw-qualify dev-deploy --input /etc/duskweave/m1/dev-host-deploy/request.json`.
   It acquires the deployment lock, verifies custody/quiescence and compatible DB
   state (blocking active runs, session fences, protected steps, unconfirmed
   disposal, or unexpired grants while preserving terminal history), backs up
   prior binaries/manifest and disables any expired active manifest, installs
   the four binaries cleanly, runs the ignored native boundary verifier in
   `native_test_exe` with exclusive `native-completion-witness.json`, publishes
   `/etc/duskweave/m1/deployment.json`, verifies real `duskweave m1-run`
   `HostQualify` (`config_owner=core` / `missing_database_url_file`), and
   commits/reads back the matching `execution.live_qualifications` row (`READY_DEV_HOST`).
3. **Failure and inspection:** on any post-manifest fault or SQL `UNKNOWN`,
   the operator attempts confirmed removal/fsync of `/etc/duskweave/m1/deployment.json`.
   Inspect read-only via `dw-qualify dev-deploy --inspect --operation-id UUID`.
   For a native verifier that exits without success, `dev-deploy` tries, best
   effort, to keep `native-verifier-failure.json` (exit code, output byte counts
   and its `DW_DEV_NATIVE_` marker lines only), shown by `--inspect` as
   `native_verifier_failure`. A timed-out verifier leaves no such record, and an
   absent record never indicates that the verifier succeeded.
   Never restore an old manifest over uncertain binaries or retry an uncertain SQL
   write without inspecting `/srv/duskweave/reports/dev-host-deploy/<operation_id>`.
   Following `READY_DEV_HOST`, run `duskweave m1-run` directly with current DB
   selectors, `DEEPSEEK_API_KEY_FILE`, and fresh authorized apex+www input.
