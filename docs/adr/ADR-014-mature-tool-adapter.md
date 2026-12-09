# ADR-014: Mature Tool Adapter Capability Model

| Metadata | Value |
| --- | --- |
| Status | ACCEPTED — product owner, 2026-12-09 |
| Date | 2026-12-09 |
| Revision | R1 |
| Product authority | Accepted PRD-000, PRD-003, PRD-004, PRD-010; no new product breadth beyond what those PRDs already describe as bounded execution, scoped identity, and temporary reversible state |
| Direct dependencies | ADR-013 (reserves this slot as "the registry model"); supersedes ADR-015 for all capability work other than the already-merged DNS/HTTPS fixture lane |
| Scope | Shell execution, post-exploitation enumeration, and exploit/proxy capability profiles for M1 and later |

## 1. Context and problem statement

ADR-013 fixed three narrow profiles (CT lookup, DNS, HTTPS HEAD) and explicitly said generic shell/registry authority was out of scope, deferring it to a reserved, unwritten "ADR-014." ADR-015 built a disposable capture/egress container pair to isolate DuskWeave's own raw-protocol speech to a target.

Shell execution, post-exploitation, and exploit capability are a different kind of effector. The campaign does not need to speak a raw wire protocol itself — it needs to invoke tools that already exist, are already audited, and already own their isolation and session handling (Metasploit's `msfrpcd`, `nuclei`, native OS commands). Building a bespoke raw-capture boundary for this is solving a problem the adapted tool has already solved, and risks DuskWeave authoring or generating exploit logic itself, which no accepted authority permits (ADR-013 §4: a generated implementation "cannot create a new externally visible effect semantic... a new protocol/method, credential operation, raw-data parser lane or privileged execution mechanism requires its owning design decision").

This ADR is that owning design decision for the mature-tool-adapter lane.

## 2. Decision drivers

- Never author, generate, or extend exploit/payload code; only invoke modules, templates, or commands that already exist in an adapted tool's own catalog.
- Keep the two safety properties that hold regardless of who wrote the underlying technique: a pre-dispatch authorization gate (scope, consent, budget), and redaction of secret-shaped output before it reaches LLM context or durable storage.
- Avoid re-deriving raw-protocol isolation (ADR-015's capture/egress pattern) for an effector that already owns its process and network boundary.
- Keep evidence representation simple enough to actually ship: a flat fact/finding graph, not a three-tier epistemic reconciliation engine, for this lane.

## 3. Considered options

| Option | Benefit | Conflict / disposition |
| --- | --- | --- |
| Extend ADR-015 capture/egress to wrap tool stdin/stdout | Reuses existing isolation code | Built for raw sockets; forces reinventing session/pivot handling the adapted tool already solved; reject |
| No authorization/redaction layer, reasoner calls tools directly | Fastest to build | Scope/consent/budget unchecked before state-changing action; raw secrets flow into LLM context; reject |
| Fixed adapter profiles over mature tools' own APIs, behind one authorization gate and one secret-redaction boundary | Small surface, reuses audited tools, keeps the two safety properties that matter | Select |

## 4. Decision outcome

### Capability profiles

Each profile is a thin, versioned adapter to one already-mature tool's existing interface. A profile never implements a new protocol, exploit technique, or payload; it only selects and parameterizes what the adapted tool already offers.

| Profile | Effector | Request shape | Output |
| --- | --- | --- | --- |
| `post-exploit-enum-v1` | Native OS command | One argv from a declared allow-list (identity check, network interfaces, process list) | Captured stdout/stderr, size-capped |
| `shell-exec-v1` | Native OS command via an established session (Metasploit session, SSH) | One declared argv, never a free-form string; timeout; output cap | Captured stdout/stderr, size-capped |
| `msf-module-v1` | Metasploit `msfrpcd` RPC | Module name from an allow-listed catalog, target, options map | Structured session/result via RPC; DuskWeave never handles the raw exploit socket |
| `nuclei-scan-v1` | `nuclei` CLI | Target, template set from an allow-listed catalog | Parsed JSON findings |

### Dispatch sequence

1. The reasoner proposes exactly one call to one profile.
2. **Authorization gate** (one function, not a container pair): checks that the target is within mission scope, that current consent/ROE permits this profile's action class, and that budget/rate-limit remains. `shell-exec-v1` and `msf-module-v1` are state-changing and dispatch only from a FootholdGraph position that is **validated**, never transient (PRD-003 Invariant A-2). `post-exploit-enum-v1` may dispatch from a transient position under PRD-003 §4.2's bounded provisional-observation allowance. A denial is recorded in CampaignTrajectory with its reason; it never silently retries.
3. **Dispatch** to the adapted tool's own interface (RPC call, subprocess, native command). Isolation of the effector process is the adapted tool's own responsibility (Metasploit's own session handling; a standard least-privilege container for a native command) plus ordinary least-privilege containment of the DuskWeave orchestrator process itself — not a bespoke raw-capture/egress boundary.
4. **Secret-redaction boundary**: before any output is persisted or enters LLM context, scan for credential-shaped content (`password=`, bearer tokens, private-key blocks, hash-length hex/base64 runs) and replace each with an opaque reference stored in campaign-scoped secret custody (PRD-010, INV-005). The reasoner receives the reference, never the value.
5. Scrubbed output becomes one flat fact or finding node (CyberTerrain asset, or a finding) with an edge to the action that produced it. This lane does not require ADR-002/PRD-002's three-tier epistemic promotion machinery; a single admitted/rejected distinction is sufficient for an adapter-sourced observation.

### Explicit exclusion of exploit authorship

A profile may only invoke a module, template, or command that already exists in the adapted tool's own catalog, or an explicit argv allow-list reviewed outside runtime. No profile accepts a free-form shell string, free-form code, or a reasoner-authored payload body. This holds ADR-013's existing limit on generated workers unchanged: no profile under this ADR creates a new privileged execution mechanism: the catalog is in the adapted tool, not in DuskWeave.

## 5. Consequences

ADR-015's capture/egress container pattern is no longer the required or recommended isolation model for shell, post-exploitation, exploit, or proxy capability. It remains the historical basis for the already-merged DNS/HTTPS fixture lane only (see the status note added to ADR-015). New capability work follows this ADR instead.

The engineering surface for this lane is small: one authorization-check function, one redaction function, thin RPC/CLI/subprocess wrappers per adapted tool, and a flat fact/finding graph. It does not require a dedicated Linux container pair, nftables rules, or the timer/lease choreography in ADR-015 §4.

Operational risk shifts to catalog curation (which modules/templates/argv are allow-listed) rather than to isolation engineering. That curation is deployment configuration, not architecture, and is this ADR's one explicit non-goal below.

## 6. Invariant compliance matrix

| Invariant | Obligation |
| --- | --- |
| INV-001 | A profile is a fixed adapter spec with no campaign-model references; no generic tool registry or workflow engine is introduced. |
| INV-002 | Terrain, Foothold, Path, Objective, and Trajectory retain distinct owners; a profile's output reaches only its declared owner. |
| INV-003 | A proposal to call a profile is not dispatch; the authorization gate is the sole dispatch point. |
| INV-004 | Adapter output is an Observation (PRD-007), not an accepted fact, until its receiving owner reconciles it. |
| INV-005 | Secret-shaped output is redacted to an opaque reference before persistence or LLM context; raw values stay in campaign-scoped custody only. |
| INV-006 | Dispatch, denial, and result are appended to CampaignTrajectory; a profile cannot alter prior audit evidence. |
| INV-007 | Defender-privileged sources remain excluded from blind-mode adapter dispatch decisions, unchanged from PRD-000 INV-007. |

## 7. Explicit non-goals

This ADR does not author or select specific exploit modules, CVE techniques, or argv allow-list contents — that is deployment-time catalog curation. It does not define the Metasploit/nuclei version pin or hosting (operational configuration). It does not retroactively invalidate the DNS/HTTPS lane built under ADR-013/015. It does not replace ADR-016's attempt-identity/budget accounting discipline — a profile dispatch still reserves an attempt and checks current authority before acting; it only replaces the raw-capture isolation mechanism, not the admission bookkeeping around it.

## 8. Verification and acceptance boundary

DESIGN checks links, ownership, and counterexamples under QUALITY_BAR §7. The product owner accepted this ADR for the mature-tool-adapter lane on 2026-12-09. Runtime requires an issued bounded packet per profile; acceptance grants no target permission, qualified deployment, merge, or seal.
