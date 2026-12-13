"""Required Gitleaks result, its workflow wiring and the docs/design lane."""
import re
import subprocess
import unittest

import test_ci_scope as support

WORKFLOW = support.SCRIPT.parents[1] / ".github/workflows/doc-check.yml"
SCAN_ACTION = "gitleaks/gitleaks-action@e0c47f4f8be36e29cdc102c57e68cb5cbf0e8d1e # v3.0.0"
CHECKOUT = "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1"
SMOKE_STEP = "Synthetic scanner smoke check"
RANGE_STEP = "Scan every introduced commit"
DOCS_SKIPS = {"rust": "skipped", "go-boundary": "skipped"}


class GitleaksRequiredResult(unittest.TestCase):
    def setUp(self):
        self.gate = support.RequiredGate(methodName="runTest").run_gate

    def test_successful_required_results_pass_on_both_scopes(self):
        self.assertEqual(self.gate("full").returncode, 0)
        self.assertEqual(self.gate("docs").returncode, 0)
        self.assertEqual(self.gate("docs", DOCS_SKIPS).returncode, 0)

    def test_unsuccessful_or_missing_gitleaks_result_fails_both_scopes(self):
        for scope, others in (("full", {}), ("docs", DOCS_SKIPS)):
            self.assertEqual(self.gate(scope, others).returncode, 0, scope)
            for result in ("failure", "cancelled", "skipped"):
                with self.subTest(scope=scope, result=result):
                    states = dict(others, gitleaks=result)
                    self.assertNotEqual(self.gate(scope, states).returncode, 0)
            with self.subTest(scope=scope, result="missing"):
                self.assertNotEqual(self.gate(scope, others, "gitleaks").returncode, 0)


class GitleaksWorkflowWiring(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.jobs = support.job_blocks(WORKFLOW)

    def job(self):
        self.assertIn("gitleaks", self.jobs)
        return self.jobs["gitleaks"]

    def test_ci_ok_requires_the_scanner_job(self):
        needs = support.needs_of(self.jobs["ci-ok"])
        self.assertIn("gitleaks", needs)
        self.assertEqual(set(needs), set(support.JOBS))

    def test_scanner_job_is_unconditional_bounded_and_read_only(self):
        block = self.job()
        self.assertIn("    runs-on: ubuntu-latest\n", block)
        self.assertIn("    timeout-minutes: 5\n", block)
        for key in ("needs", "if", "continue-on-error", "permissions"):
            with self.subTest(key=key):
                self.assertIsNone(re.search(rf"^\s*(?:-\s+)?{key}:", block, re.M))
        workflow = WORKFLOW.read_text(encoding="utf-8")
        self.assertIn("\npermissions:\n  contents: read\n\njobs:\n", workflow)

    def test_scanner_action_engine_and_environment_are_pinned(self):
        block = self.job()
        for text in (CHECKOUT, "fetch-depth: 0", f"uses: {SCAN_ACTION}\n",
                     "GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}\n",
                     'GITLEAKS_VERSION: "8.24.3"\n',
                     'GITLEAKS_ENABLE_COMMENTS: "false"'):
            with self.subTest(text=text):
                self.assertIn(text, block)
        self.assertLess(block.index(SCAN_ACTION), block.index(SMOKE_STEP))
        self.assertLess(block.index(SMOKE_STEP), block.index(RANGE_STEP))
        for text in ("PR_BASE: ${{ github.event.pull_request.base.sha }}",
                     "PR_HEAD: ${{ github.event.pull_request.head.sha }}",
                     "PUSH_BEFORE: ${{ github.event.before }}",
                     "PUSH_HEAD: ${{ github.sha }}", "EVENT: ${{ github.event_name }}"):
            self.assertIn(text, block)

    def test_smoke_step_reuses_the_installed_engine_and_asserts_exact_results(self):
        body = support.step_body(self.job(), SMOKE_STEP)
        for text in ("set -euo pipefail", 'command -v gitleaks', '[ -x "$engine" ]',
                     '"$("$engine" version)" != "8.24.3"',
                     'mktemp -d "$RUNNER_TEMP/', 'trap \'rm -rf -- "${work:?}"\' EXIT',
                     '--source "$fixture"', "--redact", "--exit-code=2",
                     "--report-format=json", 'type == "array" and length == 0',
                     '[ "$status" -ne 2 ]', '.RuleID == "aws-access-token"',
                     '.File == "canary.txt"', "'AK' 'IA' 'BCDEFGHI' 'JKLMNOPQ'"):
            with self.subTest(text=text):
                self.assertIn(text, body)
        self.assertLess(body.index("commit -qm clean"), body.index("canary.txt"))
        for forbidden in ("set -x", "xtrace", "curl", "wget", "EXAMPLE"):
            self.assertNotIn(forbidden, body)

    def test_ignore_file_lists_only_the_two_accepted_historical_sentinels(self):
        lines = (support.SCRIPT.parents[1] / ".gitleaksignore").read_text(
            encoding="utf-8").splitlines()
        self.assertEqual(
            [line for line in lines if line and not line.startswith("#")],
            ["9d6cd89d8349c57dfca67e0a246daf1e5125f339:"
             "tests/test_ci_candidate_database.py:generic-api-key:154",
             "49ecb848213301ce4769df7000883a688350a7ef:"
             "tests/m1_permission_cli.rs:generic-api-key:243"])

    def test_canary_is_never_stored_assembled(self):
        canary = "".join(("AK", "IA", "BCDEFGHI", "JKLMNOPQ"))
        self.assertNotIn(canary, WORKFLOW.read_text(encoding="utf-8"))


class IntroducedRangeScan(unittest.TestCase):
    """Execute the real range-scan body; the stub logs what that range would walk."""

    def setUp(self):
        self.history = support.ScopeHistory(methodName="runTest")
        self.addCleanup(self.history.doCleanups)
        self.history.setUp()
        git = self.history.git
        git("checkout", "-qb", "feature")
        self.commit("feature.txt", "feature clean")
        git("checkout", "-qb", "side")
        self.commit("side.txt", "side branch")
        git("checkout", "-q", "feature")
        git("merge", "-q", "--no-ff", "side", "-m", "merge side")
        self.head = git("rev-parse", "HEAD").strip()

    def commit(self, name, subject):
        self.history.write(name, f"{subject}\n")
        self.history.git("add", name)
        self.history.git("commit", "-qm", subject)

    def scan(self, event, base, stub_exit=0):
        step = support.step_body(support.job_blocks(WORKFLOW)["gitleaks"], RANGE_STEP)
        root = self.history.root
        (root / "stub").mkdir(exist_ok=True)
        (root / "stub/gitleaks").write_bytes(
            b'#!/usr/bin/env bash\nfor a in "$@"; do case "$a" in --log-opts=*) '
            b'git log --format=%s ${a#--log-opts=} > seen.txt ;; esac; done\n'
            + f"exit {stub_exit}\n".encode())
        preamble = (f'chmod +x stub/gitleaks\nexport PATH="$PWD/stub:$PATH" EVENT={event}\n'
                    f'export PR_BASE={base} PR_HEAD={self.head}\n'
                    f'export PUSH_BEFORE={base} PUSH_HEAD={self.head}\n')
        (root / "range.sh").write_bytes((preamble + step).encode())
        (root / "seen.txt").unlink(missing_ok=True)
        result = subprocess.run(["bash", "range.sh"], cwd=root, capture_output=True, text=True)
        seen = root / "seen.txt"
        return result.returncode, seen.read_text().splitlines() if seen.exists() else None

    def test_range_includes_commits_the_first_parent_walk_hides(self):
        hidden = self.history.git("log", "--format=%s", "--no-merges", "--first-parent",
                                  f"{self.history.base}..{self.head}").splitlines()
        self.assertNotIn("side branch", hidden)
        for event in ("pull_request", "push"):
            with self.subTest(event=event):
                code, seen = self.scan(event, self.history.base)
                self.assertEqual(code, 0)
                self.assertEqual(sorted(seen), ["feature clean", "merge side", "side branch"])

    def test_push_without_a_usable_before_scans_all_reachable_history(self):
        for base in ("0" * 40, "1" * 40):
            with self.subTest(base=base):
                code, seen = self.scan("push", base)
                self.assertEqual((code, len(seen)), (0, 4))

    def test_unusable_pull_request_base_and_findings_fail_the_step(self):
        self.assertEqual(self.scan("pull_request", "1" * 40), (1, None))
        self.assertNotEqual(self.scan("pull_request", self.history.base, stub_exit=2)[0], 0)

    def test_full_history_events_add_no_range_scan(self):
        for event in ("schedule", "workflow_dispatch"):
            with self.subTest(event=event):
                self.assertEqual(self.scan(event, self.history.base), (0, None))


class DesignDocumentLane(unittest.TestCase):
    def setUp(self):
        # Composition reuses the synthetic history fixture without rerunning its tests.
        self.history = support.ScopeHistory(methodName="runTest")
        self.addCleanup(self.history.doCleanups)
        self.history.setUp()

    def change(self, *names):
        for name in names:
            self.history.write(name, f"synthetic {name}\n")
        self.history.commit()
        return self.history.classify()

    def rebase_on_head(self):
        self.history.base = self.history.git("rev-parse", "HEAD").strip()

    def test_plain_design_markdown_selects_document_lane(self):
        self.assertEqual(self.change("docs/design/slice.md"), "scope=docs")
        self.assertEqual(self.history.classify(event="push"), "scope=docs")

    def test_eligible_document_mixture_selects_document_lane(self):
        self.assertEqual(self.change("docs/design/slice.md", "docs/adr/ADR-001.md",
                                     "README.md"), "scope=docs")

    def test_design_with_runtime_or_non_document_input_requires_full(self):
        for name in ("src/lib.rs", "docs/design/fixture.json", "docs/design/probe.py"):
            with self.subTest(name=name):
                self.assertEqual(self.change("docs/design/slice.md", name), "scope=full")
                self.rebase_on_head()
                self.history.write("docs/design/slice.md", f"reset after {name}\n")
                self.history.commit()
                self.rebase_on_head()

    def test_executable_design_document_requires_full(self):
        self.history.write("docs/design/tool.md", "document\n")
        self.history.git("add", "docs/design/tool.md")
        self.history.git("update-index", "--chmod=+x", "docs/design/tool.md")
        self.history.git("commit", "-qm", "executable document")
        self.assertEqual(self.history.classify(), "scope=full")

    def test_design_symlink_requires_full(self):
        self.history.write("docs/design/link.md", "../../src/lib.rs")
        self.history.git("add", "docs/design/link.md")
        blob = self.history.git("hash-object", "docs/design/link.md").strip()
        self.history.git("update-index", "--cacheinfo", f"120000,{blob},docs/design/link.md")
        self.history.git("commit", "-qm", "synthetic symlink")
        self.assertEqual(self.history.classify(), "scope=full")

    def test_document_to_design_rename_stays_in_document_lane(self):
        self.change("docs/adr/ADR-001.md")
        self.rebase_on_head()
        (self.history.root / "docs/design").mkdir(parents=True)
        self.history.git("mv", "docs/adr/ADR-001.md", "docs/design/slice.md")
        self.history.commit()
        self.assertEqual(self.history.classify(), "scope=docs")

    def test_document_runtime_boundary_renames_require_full(self):
        for source, target in (("src/lib.rs", "docs/design/lib.md"),
                               ("docs/design/slice.md", "src/slice.rs")):
            with self.subTest(source=source, target=target):
                self.change(source)
                self.rebase_on_head()
                (self.history.root / target).parent.mkdir(parents=True, exist_ok=True)
                self.history.git("mv", source, target)
                self.history.commit()
                self.assertEqual(self.history.classify(), "scope=full")
                self.rebase_on_head()

    def test_unavailable_history_requires_full_for_design_changes(self):
        self.change("docs/design/slice.md")
        for event, base in (("pull_request", "0" * 40), ("pull_request", "1" * 40),
                            ("pull_request", ""), ("schedule", None)):
            with self.subTest(event=event, base=base):
                self.assertEqual(self.history.classify(event, base), "scope=full")


if __name__ == "__main__":
    unittest.main()
