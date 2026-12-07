# Start DuskWeave

## Setup scope

Use this guide for workflow navigation, not acceptance or implementation status.
Read [ENGINEERING_STATE](../ENGINEERING_STATE.md) for current decisions/seals,
[BUILD_ORDER](../BUILD_ORDER.md) for sequencing, and the assigned packet for the
authorized outcome. Historical packets do not establish current permission.

## ChatGPT Project

1. Keep DuskWeave in its own Project and use
   [PROJECT_INSTRUCTIONS](PROJECT_INSTRUCTIONS.md) as its instruction source.
2. Connect current DuskWeave authority; exclude unrelated project authority.
3. Use duskweave-engineering for architecture and packet preparation,
   build-duskweave for assigned delivery, and duskweave-adversarial-review
   for a distinct review session.
4. Before each new runtime assignment, apply PROJECT_INSTRUCTIONS' pre-prompt
   skeleton/vertical-increment check using current repository authority. Reuse
   unchanged sources within the session; reload after context loss.
5. Start one conversation per bounded outcome; preserve a compact handoff.

Project instructions guide behavior; they do not guarantee memory isolation or
automatically update application settings. Treat recalled status as unverified.

## IDE

Open D:/DuskWeave or a verified isolated worktree. Follow AGENTS.md.
Load the repository skill matching the task under .agents/skills/.
Preserve the offensive campaign identity and accepted boundaries. Authorized
active validation is not replaced by passive monitoring. A current local-only
milestone does not authorize target acquisition or execution.

The active candidate is the verified worktree named by the packet, not the
main folder by default: inspect `git worktree list`, confirm branch and base,
and preserve unrelated worktrees and drafts. A healthy clean worktree may be
reused for sequential delivery after its branch and base are reverified; a
recorded path in tracking documents is not proof of the active worktree.

## Local resources

Keep four lifetimes separate: the source worktree, compiled artifacts, the
local PostgreSQL service, and disposable test data. AGENTS.md owns the
conventions: process-scoped artifact paths with one owner per shared target
and per-packet coverage isolation, qualified reuse of a compatible owned
PostgreSQL service, and fresh disposable databases/restricted logins for
verification fixtures. Operational dev-host episodes may reuse explicitly
owned compatible DB/roles with current custody and campaign separation under
the [MVP dev/live direction](../MVP_AND_DEFERRED_SCOPE.md#17-mvp-devlive-delivery-direction-owner-direction-2026-12-07).
Reused resources and build artifacts never substitute for current-candidate
boundary checks or test results.

## Source ownership

- PRDs/accepted ADRs/contracts: product and architecture authority.
- AGENTS.md: contributor protocol and authority-loading rules.
- QUALITY_BAR.md: gates, evidence requirements and budgets.
- BUILD_ORDER.md: dependency navigation.
- ENGINEERING_STATE.md: active work, next action and milestone/seal evidence index.
- GitHub: actual PR/candidate/CI state; each PRD/ADR owns its acceptance scope.
- Skills: role-specific workflows, never runtime campaign agents.
- Packet: exact current task, edit map, tests and completion boundary.

Repository copies govern repository procedure. Use
[skill maintenance](SKILL_MAINTENANCE.md) to publish and verify installed copies.
Keep only short domain anchors in skills; do not copy current stage/HEAD/seals.
Follow AGENTS.md's documentation lifecycle: ordinary assignments/review evidence
stay in their PR; completed packet records are historical, not startup reading.

## Next permitted work

Resolve current work from engineering state, sequencing and the assigned packet.
Verify actual branch/HEAD and open delivery state before issuing a new packet.
Do not restart a historical design packet because an old prompt names it.
Distinguish unmerged candidate implementation from protected-branch state.

## Completion and handoff

Report verified base/head, packet, changed files, actual checks and environment,
wiring evidence when executable, findings, remaining blockers and next action.
Distinguish authored, reviewed, accepted, merged and sealed.
Do not claim local or remote checks that were not observed.

## Setup verification

Check frontmatter, resource links, size, authority consistency and domain anchors.
For skill changes, exercise realistic tasks before release as described in
skill maintenance. Document-only verification does not establish runtime quality.
