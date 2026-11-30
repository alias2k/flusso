"""The release workflows keep one copy of the publish and one place for each secret.

    python3 -m unittest discover -s .github/scripts -p 'test_*.py'

The workflows are parsed (`workflow_text.load`, standard library only), so what is checked is
structure: which job needs which, what a job's `if:` reads, which secrets a job can reach in any
spelling, and what a `run:` script runs once its comments are gone (`workflow_text.live_shell`).

- One copy: the button (`release-line.yml`) and a hand-pushed group tag (`publish.yml`) both call
  `publish-groups.yml`, the only workflow that runs `check-tag`, `group-tag` or `tag-and-release`.
- `publish` needs `verify` and `rehearse`; `tag` needs `publish`; neither's `if:` holds a status
  function, so neither runs past a failed or skipped job before it. `verify`'s report mode is the
  dry run's and nothing else's.
- CARGO_REGISTRY_TOKEN is read only by `publish-groups.yml`'s `publish` job, in the `release`
  environment, which runs no repository code (no repository action, no script) and nothing but
  `cargo publish --no-verify`; every other `cargo publish` is a `--dry-run`. The release App's key
  is read only by jobs in the `release-app` environment, and no token is minted before a wait.
  No secret is read by a dynamic subscript or as a whole, and `secrets: inherit` goes only to the
  reusable workflows these rules also cover.
- The button merges only after reading the line from its own ref, finding the App's own bump, and
  checking it; the merge pins the checked head (`-f sha="$HEAD"`, as live code) and compares the
  line's tip right before.
"""
import pathlib
import re
import sys
import unittest

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import workflow_text  # noqa: E402

WORKFLOWS = HERE.parents[1] / ".github/workflows"
SHARED = "publish-groups.yml"
STATUS_FUNCTION = re.compile(r"\b(always|success|failure|cancelled)\s*\(")
SECRET = re.compile(r"\bsecrets\b\s*(?:\.\s*([A-Za-z_][A-Za-z0-9_]*)|\[\s*'([^']*)'\s*\]|\[\s*\"([^\"]*)\"\s*\]|(\[)|(?=\s*\)))")
CALLS_WITH_SECRETS = {
    ("publish.yml", "publish"): SHARED,
    ("release-line.yml", "release"): SHARED,
    ("docker.yml", "image"): "docker-image.yml",
    ("prerelease.yml", "docker"): "docker-image.yml",
}
SECRET_HOMES = {
    "CARGO_REGISTRY_TOKEN": {(SHARED, "publish")},
}
ENVIRONMENT_OF_SECRET = {"CARGO_REGISTRY_TOKEN": "release", "RELEASE_PLZ_APP_PRIVATE_KEY": "release-app"}


def workflows() -> dict[str, dict]:
    return {path.name: workflow_text.load(path.read_text(encoding="utf-8")) for path in sorted(WORKFLOWS.glob("*.yml"))}


def jobs() -> dict[tuple[str, str], dict]:
    return {(name, job_name): job for name, flow in workflows().items() for job_name, job in (flow.get("jobs") or {}).items()}


def text_of(value) -> str:
    """Every string in a parsed value, joined: what a job can spell a secret in."""
    if isinstance(value, dict):
        return "\n".join(f"{key}\n{text_of(item)}" for key, item in value.items())
    if isinstance(value, list):
        return "\n".join(text_of(item) for item in value)
    return "" if value is None else str(value)


def needs(job: dict) -> set[str]:
    found = job.get("needs") or []
    return {found} if isinstance(found, str) else set(found)


def runs(job: dict) -> list[str]:
    return [step["run"] for step in job.get("steps") or [] if isinstance(step, dict) and "run" in step]


def secrets_read(job: dict) -> tuple[set[str], list[str]]:
    """The secrets a job names, and every dynamic or whole read of them."""
    named, dynamic = set(), []
    for match in SECRET.finditer(text_of({key: value for key, value in job.items() if key != "secrets"})):
        name = match.group(1) or match.group(2) or match.group(3)
        if name:
            named.add(name)
        else:
            dynamic.append(match.group(0))
    return named, dynamic


def environment(job: dict) -> str | None:
    found = job.get("environment")
    return found.get("name") if isinstance(found, dict) else found


class Structure(unittest.TestCase):
    def test_both_ways_to_release_call_the_shared_workflow_and_only_it_checks_and_tags(self) -> None:
        callers = {key for key, job in jobs().items() if job.get("uses") == f"./.github/workflows/{SHARED}"}
        self.assertEqual(callers, {("publish.yml", "publish"), ("release-line.yml", "release")})
        for (workflow, name), job in jobs().items():
            for command in ("check-tag", "tag-and-release", "group-tag"):
                if any(f"release_groups.py {command}" in workflow_text.live_shell(run) for run in runs(job)):
                    self.assertEqual(workflow, SHARED, f"{workflow} job {name} runs `{command}`")

    def test_publish_needs_verify_and_rehearse_and_tag_needs_publish_with_no_status_function(self) -> None:
        flow = workflows()[SHARED]["jobs"]
        self.assertLessEqual({"verify", "rehearse"}, needs(flow["publish"]))
        self.assertIn("publish", needs(flow["tag"]))
        for name in ("publish", "tag"):
            self.assertNotRegex(str(flow[name].get("if", "")), STATUS_FUNCTION, f"{name} must not run past a failure")
            self.assertIn("!inputs.dry-run", str(flow[name].get("if", "")))

    def test_report_mode_is_the_dry_runs_and_nothing_elses(self) -> None:
        verify = workflows()[SHARED]["jobs"]["verify"]
        [step] = [step for step in verify["steps"] if "check-tag" in str(step.get("run", ""))]
        self.assertEqual(step["env"]["REPORT"], "${{ inputs.dry-run && '--report' || '' }}")
        for (workflow, name), job in jobs().items():
            for run in runs(job):
                self.assertNotIn("--report", workflow_text.live_shell(run), f"{workflow} job {name} passes --report itself")

    def test_a_tag_the_button_pushed_is_not_published_twice(self) -> None:
        self.assertEqual(workflows()["publish.yml"]["jobs"]["publish"]["if"], "needs.origin.outputs.button != 'true'")


class Secrets(unittest.TestCase):
    def test_no_secret_is_read_whole_or_by_a_dynamic_name(self) -> None:
        for (workflow, name), job in jobs().items():
            _, dynamic = secrets_read(job)
            self.assertEqual(dynamic, [], f"{workflow} job {name} reads secrets dynamically: {dynamic}")

    def test_secrets_are_inherited_only_by_the_reusable_workflows_these_rules_cover(self) -> None:
        for key, job in jobs().items():
            if job.get("secrets") is not None:
                self.assertIn(key, CALLS_WITH_SECRETS, f"{key} passes secrets on")
                self.assertEqual(job.get("uses"), f"./.github/workflows/{CALLS_WITH_SECRETS[key]}")

    def test_each_release_secret_is_read_only_in_its_environment(self) -> None:
        for (workflow, name), job in jobs().items():
            named, _ = secrets_read(job)
            for secret, home in ENVIRONMENT_OF_SECRET.items():
                if secret in named:
                    self.assertEqual(environment(job), home, f"{workflow} job {name} reads {secret} outside `{home}`")
            for secret, allowed in SECRET_HOMES.items():
                if secret in named:
                    self.assertIn((workflow, name), allowed, f"{workflow} job {name} reads {secret}")

    def test_the_registry_token_job_runs_no_repository_code_and_only_publishes_without_verifying(self) -> None:
        job = workflows()[SHARED]["jobs"]["publish"]
        self.assertEqual(environment(job), "release")
        for step in job["steps"]:
            self.assertFalse(str(step.get("uses", "")).startswith("./"), f"a repository action in the publish job: {step}")
        scripts = [workflow_text.live_shell(run) for run in runs(job)]
        self.assertFalse(any(re.search(r"\bpython|\.github/scripts|\bbash\s+\S|\bsh\s+\S|make\b|\bjust\b", s) for s in scripts))
        publishes = [line for s in scripts for line in s.splitlines() if "cargo publish" in line]
        self.assertEqual(len(publishes), 1)
        self.assertIn("--no-verify", publishes[0])
        env = [step.get("env", {}) for step in job["steps"] if "cargo publish" in str(step.get("run", ""))][0]
        self.assertEqual(env.get("CARGO_REGISTRY_CREDENTIAL_PROVIDER"), "cargo:token")
        self.assertEqual(env.get("CARGO_REGISTRY_GLOBAL_CREDENTIAL_PROVIDERS"), "cargo:token")

    def test_every_other_cargo_publish_is_a_dry_run(self) -> None:
        for (workflow, name), job in jobs().items():
            if (workflow, name) == (SHARED, "publish"):
                continue
            for run in runs(job):
                for line in workflow_text.live_shell(run).splitlines():
                    if re.search(r"\bcargo\s+publish\b", line):
                        self.assertIn("--dry-run", line, f"{workflow} job {name}: {line.strip()}")
        for script in HERE.glob("*.py"):
            if script.name.startswith("test_"):
                continue
            code = workflow_text.code_text(script.name, script.read_text(encoding="utf-8"))
            self.assertNotRegex(code, r'"cargo",\s*"publish"', f"{script.name} builds a cargo publish")

    def test_no_app_token_is_minted_before_a_wait(self) -> None:
        for (workflow, name), job in jobs().items():
            steps = job.get("steps") or []
            minted = [i for i, step in enumerate(steps) if "create-github-app-token" in str(step.get("uses", ""))]
            for i in minted:
                for later in steps[i + 1:]:
                    script = workflow_text.live_shell(str(later.get("run", "")))
                    self.assertNotRegex(script, r"wait-checks|\bsleep\b", f"{workflow} job {name} waits after minting")


class Button(unittest.TestCase):
    def test_the_line_is_read_from_the_ref_before_anything_else(self) -> None:
        find = workflows()["release-line.yml"]["jobs"]["find"]
        scripts = [workflow_text.live_shell(run) for run in runs(find)]
        self.assertIn('check-line --ref "$GITHUB_REF_NAME" --ref-type "$GITHUB_REF_TYPE"', scripts[0])
        self.assertNotIn("line", workflows()["release-line.yml"]["on"]["workflow_dispatch"]["inputs"])

    def test_the_bump_is_found_by_author_and_repository_and_checked_before_the_merge(self) -> None:
        flow = workflows()["release-line.yml"]["jobs"]
        find = "\n".join(workflow_text.live_shell(run) for run in runs(flow["find"]))
        self.assertIn("release_groups.py bump-pull", find)
        self.assertNotIn("--head", find.split("bump-pull")[0].split("gh pr list")[-1])
        self.assertLess(find.index("wait-checks"), find.index("check-bump"))
        self.assertIn("find", needs(flow["merge"]))
        self.assertIn("needs.find.outputs.number", flow["merge"]["if"])
        self.assertNotRegex(flow["merge"]["if"], STATUS_FUNCTION)
        pr = workflows()["release-pr.yml"]["jobs"]["bump"]
        self.assertIn("release_groups.py bump-pull", "\n".join(workflow_text.live_shell(run) for run in runs(pr)))

    def test_the_merge_pins_the_checked_head_and_the_tip_as_live_code(self) -> None:
        merge = workflows()["release-line.yml"]["jobs"]["merge"]
        [script] = [workflow_text.live_shell(run) for run in runs(merge)]
        [call] = [line for line in script.splitlines() if "pulls/$NUMBER/merge" in line]
        self.assertIn('-f sha="$HEAD"', call)
        self.assertRegex(script, r'if \[ "\$now" != "\$TIP" \]')
        self.assertLess(script.index('"$now" != "$TIP"'), script.index("pulls/$NUMBER/merge"))


class CutButton(unittest.TestCase):
    def test_the_cut_creates_the_line_first_and_merges_mains_move_only_once_checked(self) -> None:
        flow = workflows()["cut-line.yml"]["jobs"]
        self.assertIn("plan", needs(flow["cut"]))
        self.assertLessEqual({"plan", "cut"}, needs(flow["open"]))
        self.assertIn("open", needs(flow["wait"]))
        self.assertIn("wait", needs(flow["merge"]))
        wait = "\n".join(workflow_text.live_shell(run) for run in runs(flow["wait"]))
        self.assertIn("release_groups.py own-pull", wait)
        self.assertLess(wait.index("wait-checks"), wait.index("check-move"))
        [script] = [workflow_text.live_shell(run) for run in runs(flow["merge"])]
        [call] = [line for line in script.splitlines() if "pulls/$NUMBER/merge" in line]
        self.assertIn('-f sha="$HEAD"', call)
        self.assertLess(script.index('"$now" != "$TIP"'), script.index("pulls/$NUMBER/merge"))
        for name in ("cut", "open", "merge"):
            self.assertEqual(environment(flow[name]), "release-app")
        self.assertNotIn("dry-run", str(flow["merge"]["if"]).replace("!inputs.dry-run", ""))

    def test_nothing_pushes_to_main_or_a_line(self) -> None:
        for (workflow, name), job in jobs().items():
            for run in runs(job):
                for line in workflow_text.live_shell(run).splitlines():
                    if re.search(r"\bgit\b.*\bpush\b", line):
                        self.assertNotRegex(line, r"refs/heads/(main|release/)|\borigin\s+(main|release/)",
                                            f"{workflow} job {name} pushes to main or a line: {line.strip()}")


class Reader(unittest.TestCase):
    def test_it_reads_every_workflow_as_pyyaml_does(self) -> None:
        try:
            import yaml
        except ImportError:
            self.skipTest("PyYAML is not installed here; the reader is checked where it is")

        def plain(value):
            if isinstance(value, dict):
                return {("on" if key is True else str(key)): plain(item) for key, item in value.items()}
            if isinstance(value, list):
                return [plain(item) for item in value]
            return value if isinstance(value, bool) or value is None else str(value)

        for path in sorted(WORKFLOWS.glob("*.yml")):
            text = path.read_text(encoding="utf-8")
            self.assertEqual(plain(workflow_text.load(text)), plain(yaml.safe_load(text)), path.name)

    def test_comments_are_not_code(self) -> None:
        script = 'gh api -X PUT x \\\n  -f a=1 # -f sha="$HEAD"\necho "#not a comment" # but this is'
        self.assertEqual(workflow_text.live_shell(script), 'gh api -X PUT x -f a=1\necho "#not a comment"')

    def test_what_it_cannot_read_is_refused(self) -> None:
        for text in ("a: &anchor 1\n", "a: [1,\n  2]\n", "a: 1\na: 2\n"):
            with self.assertRaises(ValueError):
                workflow_text.load(text)


if __name__ == "__main__":
    unittest.main()
