"""The release workflows keep one copy of the publish, one place for each secret, and no step
that can stop a release is ever skipped or swallowed.

    python3 -m unittest discover -s .github/scripts -p 'test_*.py'

The workflows are read with PyYAML (`workflow_text.load`, as GitHub reads them), so what is checked
is structure: which job needs which, what a job's `if:` reads, which secrets a job can reach in any
spelling, and what a `run:` script runs once its comments are gone (`workflow_text.live_shell`).
The steps that guard a release are also **run**, as GitHub runs them (`bash -e`), over stand-in
`python3`, `cargo`, `gh`, `git` and `curl` commands: a refusal must reach its command and fail the
step, so `|| true`, `set +e` or a lost `exit 1` fails a test.

- One copy: the button (`release-line.yml`) and a hand-pushed group tag (`publish.yml`) both call
  `publish-groups.yml`, the only workflow that runs `check-tag`, `group-tag` or `tag-and-release`.
- `publish` needs `verify` and `rehearse`; `tag` needs `publish`; neither's `if:` holds a status
  function. `verify`'s report mode is the dry run's and nothing else's. No release workflow holds
  `continue-on-error` or picks its shell, and each guarding step is there with exactly the `if:`
  written here (`GUARDS`).
- CARGO_REGISTRY_TOKEN is read only by `publish-groups.yml`'s `publish` job, in the `release`
  environment, whose scripts run only the commands of `PUBLISH_COMMANDS` (no repository code) and
  whose one `cargo` is `cargo +"$RUST_CHANNEL" publish --no-verify`, the channel rust-toolchain.toml
  names; every other `cargo publish` is a `--dry-run`. The release App's key is read only by jobs in
  the `release-app` environment, and nothing waits after a token is minted. A secret is only ever
  read as a plain `secrets.NAME`, and `secrets: inherit` goes only to the reusable workflows these
  rules also cover.
- Each merge (the bump's, main's move) reads the base's tip and the pull request again right before
  it and pins the checked head (`-f sha="$HEAD"`): a moved tip, or a retargeted, pushed, closed,
  draft, forked or foreign pull request, is not merged.
- The publish skips a crate already on crates.io from this commit, and stops on one from another
  commit, a package it can't read, or any answer from crates.io but "there" or "not there".
"""
import io
import json
import os
import pathlib
import re
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import workflow_text  # noqa: E402

ROOT = HERE.parents[1]
WORKFLOWS = ROOT / ".github/workflows"
SHARED = "publish-groups.yml"
RELEASE_WORKFLOWS = ("release-line.yml", "cut-line.yml", SHARED, "publish.yml", "release-pr.yml")
STATUS_FUNCTION = re.compile(r"\b(always|success|failure|cancelled)\s*\(")
SECRET_WORD = re.compile(r"\bsecrets\b")
PLAIN_SECRET = re.compile(r"\$\{\{\s*secrets\.([A-Za-z_][A-Za-z0-9_]*)\s*\}\}")
CALLS_WITH_SECRETS = {
    ("publish.yml", "publish"): SHARED,
    ("release-line.yml", "release"): SHARED,
    ("docker.yml", "image"): "docker-image.yml",
    ("docker.yml", "dashboard"): "docker-image.yml",
    ("docker.yml", "design"): "docker-image.yml",
    ("prerelease.yml", "docker"): "docker-image.yml",
    ("prerelease.yml", "dashboard"): "docker-image.yml",
    ("prerelease.yml", "design"): "docker-image.yml",
}
SECRET_HOMES = {
    "CARGO_REGISTRY_TOKEN": {(SHARED, "publish")},
}
ENVIRONMENT_OF_SECRET = {"CARGO_REGISTRY_TOKEN": "release", "RELEASE_PLZ_APP_PRIVATE_KEY": "release-app"}
# Every step that can stop a release, with the `if:` it must have exactly (None: none).
GUARDS = {
    ("release-line.yml", "find"): {
        "Check the line": None,
        "Find the bump pull request": None,
        "No hand-pushed tag publishing this line": "${{ !inputs.dry-run }}",
        "Wait for the bump pull request's checks": "${{ !inputs.dry-run && steps.bump.outputs.number }}",
        "The line's tip": None,
        "No bump owed": "${{ !steps.bump.outputs.number }}",
        "The bump is exactly the bump script's, on the tip": "${{ steps.bump.outputs.number }}",
    },
    ("release-line.yml", "merge"): {"Merge the bump pull request": None},
    ("release-line.yml", "pending"): {"Wait for the line's checks": "${{ !inputs.dry-run }}", "What is pending": None},
    (SHARED, "verify"): {"Check every group": None, "The crates to publish": None},
    (SHARED, "rehearse"): {"cargo publish --dry-run": None},
    (SHARED, "publish"): {"Install the pinned toolchain": None, "cargo publish --no-verify": None},
    ("cut-line.yml", "plan"): {"Plan the cut": None, "Wait for main's checks on its tip": "steps.plan.outputs.create == 'true'"},
    ("cut-line.yml", "cut"): {"Create the line": None},
    ("cut-line.yml", "open"): {"Write the move on main's tip": None},
    ("cut-line.yml", "wait"): {"Find the move": None, "Wait for its checks": None,
                               "It is main's tip moved, and nothing else": None},
    ("cut-line.yml", "merge"): {"Merge it": None},
    ("publish.yml", "origin"): {"Pushed by the button?": None},
}
# The jobs whose guards run whatever the inputs.
UNCONDITIONAL_JOBS = {(SHARED, "verify"), (SHARED, "rehearse"), ("release-line.yml", "find"), ("cut-line.yml", "plan")}
# The commands the registry token's job may run, shell keywords and builtins included.
PUBLISH_COMMANDS = {
    "set", "if", "then", "else", "elif", "fi", "for", "in", "do", "done", "case", "esac", "echo", "exit",
    "continue", "[", "rustup", "cargo", "curl", "jq", "tar",
}
FAKE_SHA = "a" * 40


def workflows() -> dict[str, dict]:
    return {path.name: workflow_text.load(path.read_text(encoding="utf-8")) for path in sorted(WORKFLOWS.glob("*.yml"))}


def jobs() -> dict[tuple[str, str], dict]:
    return {(name, job_name): job for name, flow in workflows().items() for job_name, job in (flow.get("jobs") or {}).items()}


def text_of(value) -> str:
    """Every string in a parsed value, keys included, joined."""
    if isinstance(value, dict):
        return "\n".join(f"{key}\n{text_of(item)}" for key, item in value.items())
    if isinstance(value, list):
        return "\n".join(text_of(item) for item in value)
    return "" if value is None else str(value)


def needs(job: dict) -> set[str]:
    found = job.get("needs") or []
    return {found} if isinstance(found, str) else set(found)


def runs(job: dict) -> list[str]:
    return [each["run"] for each in job.get("steps") or [] if isinstance(each, dict) and "run" in each]


def step(workflow: str, job: str, name: str) -> dict:
    [found] = [each for each in workflows()[workflow]["jobs"][job]["steps"] if each.get("name") == name]
    return found


def secrets_named(job: dict) -> set[str]:
    return set(PLAIN_SECRET.findall(text_of({key: value for key, value in job.items() if key != "secrets"})))


def environment(job: dict) -> str | None:
    found = job.get("environment")
    return found.get("name") if isinstance(found, dict) else found


def _unquoted(text: str) -> str:
    """`text` with each quoted string replaced by `Q`, keeping the `$(…)` a double-quoted one runs."""
    out, i = [], 0
    while i < len(text):
        char = text[i]
        if char == "\\":
            out.append(text[i:i + 2])
            i += 2
        elif char == "'":
            end = text.find("'", i + 1)
            i = len(text) if end < 0 else end + 1
            out.append("Q")
        elif char == '"':
            i += 1
            inner = []
            while i < len(text) and text[i] != '"':
                if text[i] == "\\":
                    i += 2
                elif text.startswith("$(", i):
                    depth, start = 1, i + 2
                    i += 2
                    while i < len(text) and depth:
                        depth += {"(": 1, ")": -1}.get(text[i], 0)
                        i += 1
                    inner.append(" $(" + _unquoted(text[start:i - 1]) + ")")
                else:
                    i += 1
            i += 1
            out.append("Q" + "".join(inner))
        else:
            out.append(char)
            i += 1
    return "".join(out)


def commands(script: str) -> set[str]:
    """The command words of a shell script: each simple command's first word, in `$(…)` too."""
    text = _unquoted(workflow_text.live_shell(script))
    text = re.sub(r"\b[A-Za-z_][A-Za-z0-9_]*\+?=\([^()]*\)", "", text)
    text = re.sub(r"(?m)(^|\bin\b|;;)\s*[^\s()]+\)", r"\1 ;", text)
    found = set()
    for piece in re.split(r"\$\(|[;&|()\n]|\bthen\b|\bdo\b|\belse\b", text):
        words = [word for word in piece.split() if not re.match(r"^[A-Za-z_][A-Za-z0-9_]*\+?=", word)]
        while words and words[0] in ("if", "elif", "while", "until", "!"):
            found.add(words.pop(0))
        if words and not words[0].startswith(("$", "{", "}")) and words[0] != "]":
            found.add(words[0])
    return found - {"!"}


class Yaml(unittest.TestCase):
    def setUp(self) -> None:
        workflow_text.require_yaml(self)


class Reading(Yaml):
    def test_on_is_a_key_escapes_are_read_and_a_second_document_is_refused(self) -> None:
        self.assertEqual(workflow_text.load("on:\n  push: {}\nyes: no\n"), {"on": {"push": {}}, "yes": "no"})
        self.assertEqual(workflow_text.load('a: "\\u00e9"\nb: |\n  x\n  ---\n  y\n'), {"a": "é", "b": "x\n---\ny\n"})
        with self.assertRaises(ValueError):
            workflow_text.load("a: 1\n---\nb: 2\n")

    def test_every_workflow_and_action_reads(self) -> None:
        for path in [*WORKFLOWS.glob("*.yml"), *(ROOT / ".github/actions").glob("*/action.yml")]:
            self.assertIsInstance(workflow_text.load(path.read_text(encoding="utf-8")), dict, path)

    def test_comments_are_not_code(self) -> None:
        script = 'gh api -X PUT x \\\n  -f a=1 # -f sha="$HEAD"\necho "#not a comment" # but this is'
        self.assertEqual(workflow_text.live_shell(script), 'gh api -X PUT x -f a=1\necho "#not a comment"')

    def test_the_command_words_of_a_script(self) -> None:
        script = ('set -e\nx=$(curl -s "$U" | jq -r .a)\ncase "$x" in\n  4*) python3 a.py ;;\nesac\n'
                  'echo "said $(tr a b < f)" # cargo run\nif [ -z "$x" ]; then cargo publish; fi')
        self.assertEqual(commands(script),
                         {"set", "curl", "jq", "case", "python3", "esac", "echo", "tr", "if", "[", "cargo", "fi"})


class Structure(Yaml):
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
        self.assertIn("verify", needs(flow["rehearse"]))
        self.assertIn("publish", needs(flow["tag"]))
        for name in ("publish", "tag"):
            self.assertNotRegex(str(flow[name].get("if", "")), STATUS_FUNCTION, f"{name} must not run past a failure")
            self.assertEqual(flow[name].get("if"), "${{ !inputs.dry-run }}")

    def test_report_mode_is_the_dry_runs_and_nothing_elses(self) -> None:
        self.assertEqual(step(SHARED, "verify", "Check every group")["env"]["REPORT"],
                         "${{ inputs.dry-run && '--report' || '' }}")
        for (workflow, name), job in jobs().items():
            for run in runs(job):
                self.assertNotIn("--report", workflow_text.live_shell(run), f"{workflow} job {name} passes --report itself")

    def test_a_tag_the_button_pushed_is_not_published_twice(self) -> None:
        self.assertEqual(workflows()["publish.yml"]["jobs"]["publish"]["if"], "needs.origin.outputs.button != 'true'")

    def test_no_release_workflow_lets_a_failure_pass(self) -> None:
        for name in RELEASE_WORKFLOWS:
            for job_name, job in workflows()[name]["jobs"].items():
                self.assertNotIn("continue-on-error", job, f"{name} job {job_name}")
                self.assertNotIn("defaults", job, f"{name} job {job_name} sets its own shell defaults")
                for each in job.get("steps") or []:
                    where = f"{name} job {job_name} step {each.get('name')}"
                    self.assertNotIn("continue-on-error", each, where)
                    self.assertNotIn("shell", each, f"{where} picks its shell")
                    if "run" in each:
                        self.assertNotRegex(workflow_text.live_shell(each["run"]), r"\bset\s+\+[a-z]*e", f"{where} turns errexit off")
            self.assertNotIn("defaults", workflows()[name], f"{name} sets its own shell defaults")

    def test_each_guard_is_there_with_exactly_its_condition(self) -> None:
        for (workflow, job_name), guards in GUARDS.items():
            names = [each.get("name") for each in workflows()[workflow]["jobs"][job_name]["steps"]]
            for name, condition in guards.items():
                self.assertEqual(names.count(name), 1, f"{workflow} job {job_name}: step `{name}`")
                self.assertEqual(step(workflow, job_name, name).get("if"), condition, f"{workflow} job {job_name}: `{name}`")
        for workflow, job_name in UNCONDITIONAL_JOBS:
            self.assertNotIn("if", workflows()[workflow]["jobs"][job_name], f"{workflow} job {job_name}")


class Secrets(Yaml):
    def test_a_secret_is_only_ever_read_by_its_plain_name(self) -> None:
        def conditions(value):
            if isinstance(value, dict):
                for key, item in value.items():
                    if key == "if" and isinstance(item, str):
                        yield item
                    yield from conditions(item)
            elif isinstance(value, list):
                for item in value:
                    yield from conditions(item)

        for path in sorted(WORKFLOWS.glob("*.yml")):
            text = path.read_text(encoding="utf-8")
            for expression in re.findall(r"(?s)\$\{\{(.*?)\}\}", text):
                if SECRET_WORD.search(expression):
                    self.assertRegex(expression, r"^\s*secrets\.[A-Za-z_][A-Za-z0-9_]*\s*$",
                                     f"{path.name}: a secret read in another form: ${{{{{expression}}}}}")
            for condition in conditions(workflow_text.load(text)):
                if "${{" not in condition:
                    self.assertNotRegex(condition, SECRET_WORD, f"{path.name}: a secret in a condition: {condition}")

    def test_secrets_are_inherited_only_by_the_reusable_workflows_these_rules_cover(self) -> None:
        for key, job in jobs().items():
            if job.get("secrets") is not None:
                self.assertIn(key, CALLS_WITH_SECRETS, f"{key} passes secrets on")
                self.assertEqual(job.get("uses"), f"./.github/workflows/{CALLS_WITH_SECRETS[key]}")

    def test_each_release_secret_is_read_only_in_its_environment(self) -> None:
        for (workflow, name), job in jobs().items():
            named = secrets_named(job)
            for secret, home in ENVIRONMENT_OF_SECRET.items():
                if secret in named:
                    self.assertEqual(environment(job), home, f"{workflow} job {name} reads {secret} outside `{home}`")
            for secret, allowed in SECRET_HOMES.items():
                if secret in named:
                    self.assertIn((workflow, name), allowed, f"{workflow} job {name} reads {secret}")

    def test_the_registry_token_job_runs_only_its_allowed_commands(self) -> None:
        job = workflows()[SHARED]["jobs"]["publish"]
        self.assertEqual(environment(job), "release")
        for each in job["steps"]:
            if "uses" in each:
                self.assertRegex(each["uses"], r"^actions/checkout@v[0-9]+$", f"an action in the publish job: {each}")
        for run in runs(job):
            self.assertLessEqual(commands(run), PUBLISH_COMMANDS, run)
        cargo = [line.strip() for run in runs(job) for line in workflow_text.live_shell(run).splitlines()
                 if re.search(r"\bcargo\b", line)]
        self.assertEqual(cargo, ['cargo +"$RUST_CHANNEL" publish --no-verify "${args[@]}"'])
        env = step(SHARED, "publish", "cargo publish --no-verify")["env"]
        self.assertEqual(env.get("CARGO_REGISTRY_CREDENTIAL_PROVIDER"), "cargo:token")
        self.assertEqual(env.get("CARGO_REGISTRY_GLOBAL_CREDENTIAL_PROVIDERS"), "cargo:token")

    def test_the_publish_runs_rust_toolchain_tomls_channel(self) -> None:
        pinned = re.search(r'(?m)^channel\s*=\s*"([^"]+)"', (ROOT / "rust-toolchain.toml").read_text()).group(1)
        self.assertEqual(workflows()[SHARED]["jobs"]["publish"]["env"]["RUST_CHANNEL"], pinned)

    def test_every_other_cargo_publish_is_a_dry_run(self) -> None:
        for (workflow, name), job in jobs().items():
            if (workflow, name) == (SHARED, "publish"):
                continue
            for run in runs(job):
                for line in workflow_text.live_shell(run).splitlines():
                    if re.search(r"\bcargo\s+(\+\S+\s+)?publish\b", line):
                        self.assertIn("--dry-run", line, f"{workflow} job {name}: {line.strip()}")
        for script in HERE.glob("*.py"):
            if script.name.startswith("test_"):
                continue
            code = workflow_text.code_text(script.name, script.read_text(encoding="utf-8"))
            self.assertNotRegex(code, r'"cargo",\s*"publish"', f"{script.name} builds a cargo publish")

    def test_nothing_waits_after_an_app_token_is_minted(self) -> None:
        for (workflow, name), job in jobs().items():
            steps = job.get("steps") or []
            minted = [i for i, each in enumerate(steps) if "create-github-app-token" in str(each.get("uses", ""))]
            for later in steps[minted[0] + 1:] if minted else []:
                script = workflow_text.live_shell(str(later.get("run", "")))
                self.assertNotRegex(script, r"wait-checks|--watch|\bwatch\b|\bsleep\b|\buntil\b|\bwhile\b",
                                    f"{workflow} job {name} waits after minting a token")


def run_step(script: str, env: dict[str, str], stubs: dict[str, str], base: pathlib.Path) -> tuple[int, str, str]:
    """Run a step's script as GitHub does (`bash -e`), each stub a command on PATH logging its call."""
    bin_dir = base / "bin"
    bin_dir.mkdir(exist_ok=True)
    log = base / "calls.log"
    for name, body in stubs.items():
        path = bin_dir / name
        path.write_text(f'#!/usr/bin/env bash\necho "{name} $*" >> "{log}"\n{body}\n')
        path.chmod(0o755)
    for name in ("GITHUB_OUTPUT", "GITHUB_STEP_SUMMARY"):
        (base / name).touch()
    full = {
        "PATH": f"{bin_dir}:{os.environ['PATH']}", "HOME": str(base), "RUNNER_TEMP": str(base),
        "GITHUB_OUTPUT": str(base / "GITHUB_OUTPUT"), "GITHUB_STEP_SUMMARY": str(base / "GITHUB_STEP_SUMMARY"),
        "GITHUB_REPOSITORY": "alias2k/flusso", "GITHUB_REF_NAME": "release/0.19", "GITHUB_REF_TYPE": "branch",
        "GITHUB_SHA": FAKE_SHA, **env,
    }
    script_path = base / "step.sh"
    script_path.write_text(script)
    result = subprocess.run(["bash", "--noprofile", "--norc", "-e", str(script_path)], env=full, cwd=base,
                            capture_output=True, text=True, timeout=60)
    return result.returncode, log.read_text() if log.exists() else "", result.stdout + result.stderr


DEFAULT_ENV = {
    "TAGS": "libs-v0.19.1", "SHA": FAKE_SHA, "HEAD": FAKE_SHA, "TIP": FAKE_SHA, "MERGED": "", "LINE": "release/0.19",
    "NUMBER": "5", "GROUP": "all", "DRY_RUN": "false", "REPORT": "", "LINE_REF": "", "CRATES": "flusso-kernel",
    "VERSIONS": "flusso-kernel@0.19.1", "APP": "flusso-release", "BASE": "main", "NEXT": "0.21.0",
    "TITLE": "chore: main is 0.21", "BRANCH": "release-cut/0.21", "DEFAULT_BRANCH": "main", "GH_TOKEN": "t",
    "TAG": "libs-v0.19.1", "INDEX": "https://index", "DOWNLOAD": "https://dl", "RUST_CHANNEL": "1.95.0",
}
QUIET = {"gh": "exit 0", "git": f'case "$1" in rev-parse) echo {FAKE_SHA} ;; esac; exit 0', "cargo": "exit 0",
         "python3": "exit 0", "rustup": "exit 0"}


def step_env(each: dict) -> dict[str, str]:
    return {key: DEFAULT_ENV.get(key, "x") for key in (each.get("env") or {})}


class GuardsFail(Yaml):
    """Each guard, run with its refusing command failing, reaches that command and fails the step."""

    CASES = [
        ("release-line.yml", "find", "Check the line", "python3", "check-line"),
        ("release-line.yml", "find", "Find the bump pull request", "python3", "bump-pull"),
        ("release-line.yml", "find", "Wait for the bump pull request's checks", "python3", "wait-checks"),
        ("release-line.yml", "find", "No bump owed", "python3", "no-bump-owed"),
        ("release-line.yml", "find", "The bump is exactly the bump script's, on the tip", "python3", "check-bump"),
        ("release-line.yml", "pending", "Wait for the line's checks", "python3", "wait-checks"),
        ("release-line.yml", "pending", "What is pending", "python3", "pending"),
        (SHARED, "verify", "Check every group", "python3", "check-tag"),
        (SHARED, "verify", "The crates to publish", "python3", "publish-plan"),
        (SHARED, "rehearse", "cargo publish --dry-run", "cargo", "--dry-run"),
        ("cut-line.yml", "plan", "Plan the cut", "python3", "cut-plan"),
        ("cut-line.yml", "plan", "Wait for main's checks on its tip", "python3", "wait-checks"),
        ("cut-line.yml", "open", "Write the move on main's tip", "python3", "next-minor"),
        ("cut-line.yml", "wait", "Find the move", "python3", "own-pull"),
        ("cut-line.yml", "wait", "Wait for its checks", "python3", "wait-checks"),
        ("cut-line.yml", "wait", "It is main's tip moved, and nothing else", "python3", "check-move"),
        ("publish.yml", "origin", "Pushed by the button?", "python3", "made-by-button"),
    ]

    def test_every_refusing_script_fails_its_step(self) -> None:
        for workflow, job, name, command, word in self.CASES:
            with self.subTest(step=name), tempfile.TemporaryDirectory() as base:
                stubs = {**QUIET, command: f'case "$*" in *{word}*) exit 3 ;; esac; exit 0'}
                code, calls, said = run_step(step(workflow, job, name)["run"], step_env(step(workflow, job, name)),
                                             stubs, pathlib.Path(base))
                self.assertIn(word, calls, f"{workflow} `{name}` never reached {word}: {said}")
                self.assertNotEqual(code, 0, f"{workflow} `{name}` passed although {word} failed: {said}")

    def test_a_failed_publish_fails_its_step(self) -> None:
        each = step(SHARED, "publish", "cargo publish --no-verify")
        with tempfile.TemporaryDirectory() as base:
            stubs = {**QUIET, "curl": PublishSkips.CURL.replace("{dir}", base), "cargo": "exit 3"}
            env = {**step_env(each), "RUST_CHANNEL": "1.95.0"}
            code, calls, said = run_step(each["run"], env, stubs, pathlib.Path(base))
        self.assertIn("cargo +1.95.0 publish --no-verify -p flusso-kernel", calls, said)
        self.assertNotEqual(code, 0, said)

    def test_a_hand_pushed_tag_still_publishing_stops_the_button(self) -> None:
        each = step("release-line.yml", "find", "No hand-pushed tag publishing this line")
        with tempfile.TemporaryDirectory() as base:
            stubs = {**QUIET, "gh": 'echo "libs-v0.19.1 https://example/run/1"'}
            code, _, said = run_step(each["run"], step_env(each), stubs, pathlib.Path(base))
        self.assertNotEqual(code, 0, said)
        self.assertIn("still publishing", said)


GH = r'''url=""; jqx="."; method=GET
while [ $# -gt 0 ]; do
  case "$1" in
    api) shift ;;
    --jq) jqx="$2"; shift 2 ;;
    -X) method="$2"; shift 2 ;;
    -f|-F) shift 2 ;;
    *) url="$1"; shift ;;
  esac
done
case "$method $url" in
  "PUT "*/merge) echo merged ;;
  *"/branches/"*) jq -r "$jqx" "{dir}/branch.json" ;;
  *"/pulls/"*) jq -r "$jqx" "{dir}/pull.json" ;;
esac'''


class Merges(Yaml):
    """A merge happens only for the pull request that was checked, on the tip that was checked."""

    MERGES = {"release-line.yml": ("merge", "Merge the bump pull request", "release/0.19"),
              "cut-line.yml": ("merge", "Merge it", "main")}

    def pull(self, target: str, **change) -> dict:
        return {"state": "open", "draft": False, "base": {"ref": target},
                "head": {"sha": FAKE_SHA, "repo": {"full_name": "alias2k/flusso"}},
                "user": {"login": "flusso-release[bot]"}, **change}

    def merge(self, workflow: str, pull: dict, tip: str = FAKE_SHA) -> tuple[int, str, str]:
        job, name, _ = self.MERGES[workflow]
        each = step(workflow, job, name)
        with tempfile.TemporaryDirectory() as base:
            (pathlib.Path(base) / "pull.json").write_text(json.dumps(pull))
            (pathlib.Path(base) / "branch.json").write_text(json.dumps({"commit": {"sha": tip}}))
            return run_step(each["run"], step_env(each), {**QUIET, "gh": GH.replace("{dir}", base)}, pathlib.Path(base))

    def test_the_checked_pull_request_on_the_checked_tip_is_merged_by_its_head(self) -> None:
        for workflow, (_, _, base) in self.MERGES.items():
            code, calls, said = self.merge(workflow, self.pull(base))
            self.assertEqual(code, 0, said)
            [call] = [line for line in calls.splitlines() if "/merge" in line]
            self.assertIn(f"-f sha={FAKE_SHA}", call)

    def test_nothing_is_merged_once_the_tip_or_the_pull_request_changed(self) -> None:
        for workflow, (_, _, base) in self.MERGES.items():
            changes = {
                "the tip moved": (self.pull(base), "b" * 40),
                "retargeted": (self.pull(base, base={"ref": "release/0.18" if base == "main" else "main"}), FAKE_SHA),
                "pushed to": (self.pull(base, head={"sha": "c" * 40, "repo": {"full_name": "alias2k/flusso"}}), FAKE_SHA),
                "from a fork": (self.pull(base, head={"sha": FAKE_SHA, "repo": {"full_name": "someone/flusso"}}), FAKE_SHA),
                "closed": (self.pull(base, state="closed"), FAKE_SHA),
                "a draft": (self.pull(base, draft=True), FAKE_SHA),
                "another author": (self.pull(base, user={"login": "someone"}), FAKE_SHA),
            }
            for label, (pull, tip) in changes.items():
                with self.subTest(workflow=workflow, change=label):
                    code, calls, said = self.merge(workflow, pull, tip)
                    self.assertNotEqual(code, 0, said)
                    self.assertNotIn("/merge", calls)

    def test_the_pull_request_is_read_again_right_before_the_merge(self) -> None:
        for workflow, (job, name, _) in self.MERGES.items():
            lines = [line.strip() for line in workflow_text.live_shell(step(workflow, job, name)["run"]).splitlines()
                     if line.strip()]
            merge = next(i for i, line in enumerate(lines) if "pulls/$NUMBER/merge" in line)
            reread = max(i for i, line in enumerate(lines[:merge]) if 'gh api "repos/$GITHUB_REPOSITORY/pulls/$NUMBER"' in line)
            between = [line for line in lines[reread + 1:merge] if re.match(r"(gh|git|python3|curl)\b", line)]
            self.assertEqual(between, [], f"{workflow}: only the comparison sits between the re-read and the merge")


class PublishSkips(Yaml):
    """The publish asks crates.io for each crate right before it uploads."""

    CURL = r'''out=""; fmt=""; url=""; fail=0
while [ $# -gt 0 ]; do
  case "$1" in
    -o) out="$2"; shift 2 ;;
    -w) fmt="$2"; shift 2 ;;
    --retry) shift 2 ;;
    -*) case "$1" in *f*) fail=1 ;; esac; shift ;;
    *) url="$1"; shift ;;
  esac
done
key=$(printf '%s' "$url" | tr '/:' '__')
code=$(cat "{dir}/$key.code" 2>/dev/null || echo 404)
[ "$code" = 000 ] && exit 6
if [ -f "{dir}/$key" ]; then cp "{dir}/$key" "$out"; fi
[ -n "$fmt" ] && printf '%s' "$code"
if [ "$fail" = 1 ] && [ "$code" -ge 400 ]; then exit 22; fi
exit 0'''

    @staticmethod
    def key(url: str) -> str:
        return url.replace("/", "_").replace(":", "_")

    def publish(self, versions: str, registry: dict[str, tuple[str, str]], codes: dict[str, str] | None = None) \
            -> tuple[int, str, str]:
        """`registry`: crate → (its version on crates.io, the commit its package names); `codes`:
        a URL → the HTTP status the stand-in `curl` answers for it."""
        each = step(SHARED, "publish", "cargo publish --no-verify")
        with tempfile.TemporaryDirectory() as base:
            root = pathlib.Path(base)
            for name, (version, sha) in registry.items():
                index = self.key(f"https://index/{name[:2]}/{name[2:4]}/{name}")
                (root / index).write_text(json.dumps({"name": name, "vers": "0.0.1"}) + "\n"
                                          + json.dumps({"name": name, "vers": version}) + "\n")
                (root / f"{index}.code").write_text("200")
                buffer = io.BytesIO()
                with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
                    data = json.dumps({"git": {"sha1": sha}, "path_in_vcs": ""}).encode()
                    info = tarfile.TarInfo(f"{name}-{version}/.cargo_vcs_info.json")
                    info.size = len(data)
                    archive.addfile(info, io.BytesIO(data))
                package = self.key(f"https://dl/{name}/{name}-{version}.crate")
                (root / package).write_bytes(buffer.getvalue())
                (root / f"{package}.code").write_text("200")
            for url, code in (codes or {}).items():
                (root / f"{self.key(url)}.code").write_text(code)
            env = {**step_env(each), "VERSIONS": versions,
                   "RUST_CHANNEL": workflows()[SHARED]["jobs"]["publish"]["env"]["RUST_CHANNEL"]}
            code, calls, said = run_step(each["run"], env, {**QUIET, "curl": self.CURL.replace("{dir}", base)}, root)
            return code, calls, said + (root / "GITHUB_STEP_SUMMARY").read_text()

    def cargo(self, calls: str) -> list[str]:
        return [line for line in calls.splitlines() if line.startswith("cargo ")]

    def test_crates_absent_are_published_and_those_from_this_commit_skipped(self) -> None:
        code, calls, said = self.publish("flusso-kernel@0.19.1 flusso-config@0.19.1 flusso-engine@0.19.1",
                                         {"flusso-kernel": ("0.19.1", FAKE_SHA), "flusso-config": ("0.19.0", "f" * 40)})
        self.assertEqual(code, 0, said)
        channel = workflows()[SHARED]["jobs"]["publish"]["env"]["RUST_CHANNEL"]
        self.assertEqual(self.cargo(calls), [f"cargo +{channel} publish --no-verify -p flusso-config -p flusso-engine"])
        self.assertIn("skipped flusso-kernel 0.19.1: on crates.io already, from this commit", said)

    def test_everything_published_from_this_commit_calls_no_cargo(self) -> None:
        code, calls, said = self.publish("flusso-kernel@0.19.1", {"flusso-kernel": ("0.19.1", FAKE_SHA)})
        self.assertEqual(code, 0, said)
        self.assertEqual(self.cargo(calls), [])
        self.assertIn("nothing left to publish", said)

    def test_a_crate_from_another_commit_stops_it(self) -> None:
        code, calls, said = self.publish("flusso-kernel@0.19.1 flusso-config@0.19.1", {"flusso-kernel": ("0.19.1", "b" * 40)})
        self.assertNotEqual(code, 0, said)
        self.assertEqual(self.cargo(calls), [])
        self.assertIn("is on crates.io from bbbbbbbbbbbb", said)

    def test_any_other_answer_from_crates_io_stops_it(self) -> None:
        index = "https://index/fl/us/flusso-kernel"
        for answer in ("500", "403", "000", "301", "429"):
            with self.subTest(answer=answer):
                code, calls, said = self.publish("flusso-kernel@0.19.1", {}, {index: answer})
                self.assertNotEqual(code, 0, said)
                self.assertEqual(self.cargo(calls), [])

    def test_a_package_that_cannot_be_read_stops_it(self) -> None:
        package = "https://dl/flusso-kernel/flusso-kernel-0.19.1.crate"
        for answer in ("404", "500", "000"):
            with self.subTest(answer=answer):
                code, calls, said = self.publish("flusso-kernel@0.19.1", {"flusso-kernel": ("0.19.1", FAKE_SHA)},
                                                 {package: answer})
                self.assertNotEqual(code, 0, said)
                self.assertEqual(self.cargo(calls), [])

    def test_a_name_or_version_that_is_not_one_stops_it(self) -> None:
        for versions in ("serde@1.0.0", "flusso-kernel@main", "flusso-@0.19.1"):
            with self.subTest(versions=versions):
                code, calls, said = self.publish(versions, {})
                self.assertNotEqual(code, 0, said)
                self.assertEqual(self.cargo(calls), [])


class DistBuildsBothPrograms(Yaml):
    """`release.yml` builds `flusso` and `flusso-design` on the one `flusso-cli-v*` release."""

    def test_dist_is_handed_the_version_alone(self) -> None:
        each = step("release.yml", "plan", "The tag dist reads")
        for tag in ("v0.20.0", "v0.20.0-nightly"):
            with self.subTest(tag=tag), tempfile.TemporaryDirectory() as base:
                out = pathlib.Path(base) / "out"

                code, _, said = run_step(each["run"], {"TAG": f"flusso-cli-{tag}", "GITHUB_OUTPUT": str(out)}, {},
                                         pathlib.Path(base))

                self.assertEqual(code, 0, said)
                self.assertEqual(out.read_text(), f"tag={tag}\n")

    def test_the_installers_download_from_the_release_of_the_cli_tag(self) -> None:
        with (ROOT / "dist-workspace.toml").open("rb") as file:
            dist = tomllib.load(file)["dist"]
        self.assertEqual(dist["hosting"], "simple")
        self.assertEqual(dist["simple-download-url"],
                         "https://github.com/alias2k/flusso/releases/download/flusso-cli-{tag}")

    def test_a_pre_release_sets_every_version_dist_announces(self) -> None:
        # One crate left at the manifest's version would silently be left out of the announcement.
        with (ROOT / "release-groups.toml").open("rb") as file:
            programs = tomllib.load(file)["groups"]["cli"]["crates"]
        steps = [each for job in workflows()["release.yml"]["jobs"].values() for each in job.get("steps", [])
                 if each.get("name") == "Set the pre-release version"]
        self.assertEqual(len(steps), 4)
        for each in steps:
            self.assertEqual(sorted(re.findall(r"set-version (\S+)", each["run"])), sorted(programs))


class InstallsDist(Yaml):
    """`release.yml`'s two `Install dist` steps retry a failed installer download (issue #540).

    They are hand edits a `dist generate` drops; this is what notices."""

    JOBS = ("plan", "build-local-artifacts")
    # A download that fails until its `fetch.left` count runs out, piped as dist's installer is.
    FETCH = 'left=$(cat fetch.left); echo $((left - 1)) > fetch.left; [ "$left" -le 0 ]'

    def install(self, job: str, failures: int, shell: str = "sh") -> tuple[int, list[str], str]:
        each = step("release.yml", job, "Install dist")
        self.assertEqual(each.get("shell"), "bash")
        with tempfile.TemporaryDirectory() as base:
            root = pathlib.Path(base)
            (root / "fetch.left").write_text(str(failures))
            env = {"INSTALL": "fetch | cat", "INSTALL_SHELL": shell}
            stubs = {"fetch": self.FETCH, "sleep": "exit 0", "pwsh": "fetch"}
            code, calls, said = run_step(each["run"], env, stubs, root)
            return code, calls.splitlines(), said

    def test_a_download_that_fails_then_answers_installs(self) -> None:
        for job in self.JOBS:
            with self.subTest(job=job):
                code, calls, said = self.install(job, failures=2)
                self.assertEqual(code, 0, said)
                self.assertEqual(calls.count("fetch "), 3)
                self.assertEqual([call for call in calls if call.startswith("sleep")], ["sleep 5", "sleep 10"])

    def test_a_download_that_keeps_failing_fails_the_step(self) -> None:
        for job in self.JOBS:
            with self.subTest(job=job):
                code, calls, said = self.install(job, failures=99)
                self.assertEqual(code, 1, said)
                self.assertEqual(calls.count("fetch "), 5)
                self.assertIn("::error::dist was not installed", said)

    def test_the_windows_command_runs_in_powershell_and_is_retried(self) -> None:
        code, calls, said = self.install("build-local-artifacts", failures=1, shell="pwsh")
        self.assertEqual(code, 0, said)
        self.assertEqual([call for call in calls if call.startswith("pwsh")],
                         ["pwsh -NoProfile -Command $ErrorActionPreference = 'Stop'; fetch | cat"] * 2)


class Button(Yaml):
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
        self.assertEqual(flow["merge"]["if"], "${{ !inputs.dry-run && needs.find.outputs.number }}")
        pr = workflows()["release-pr.yml"]["jobs"]["bump"]
        self.assertIn("release_groups.py bump-pull", "\n".join(workflow_text.live_shell(run) for run in runs(pr)))


class CutButton(Yaml):
    def test_the_cut_creates_the_line_first_and_merges_mains_move_only_once_checked(self) -> None:
        flow = workflows()["cut-line.yml"]["jobs"]
        self.assertIn("plan", needs(flow["cut"]))
        self.assertLessEqual({"plan", "cut"}, needs(flow["open"]))
        self.assertIn("open", needs(flow["wait"]))
        self.assertIn("wait", needs(flow["merge"]))
        wait = "\n".join(workflow_text.live_shell(run) for run in runs(flow["wait"]))
        self.assertIn("release_groups.py own-pull", wait)
        self.assertLess(wait.index("wait-checks"), wait.index("check-move"))
        for name in ("cut", "open", "merge"):
            self.assertEqual(environment(flow[name]), "release-app")
        self.assertNotIn("dry-run", str(flow["merge"]["if"]).replace("!inputs.dry-run", ""))

    def test_a_move_that_writes_nothing_ends_with_its_own_message(self) -> None:
        each = step("cut-line.yml", "open", "Write the move on main's tip")
        with tempfile.TemporaryDirectory() as base:
            stubs = {**QUIET, "git": f'case "$1" in rev-parse) echo {FAKE_SHA} ;; diff) exit 0 ;; esac; exit 0'}
            code, calls, said = run_step(each["run"], step_env(each), stubs, pathlib.Path(base))
        self.assertNotEqual(code, 0)
        self.assertIn("main is at 0.21.0 already", said)
        self.assertNotIn("commit", calls)

    def test_nothing_pushes_to_main_or_a_line(self) -> None:
        for (workflow, name), job in jobs().items():
            for run in runs(job):
                for line in workflow_text.live_shell(run).splitlines():
                    if re.search(r"\bgit\b.*\bpush\b", line):
                        self.assertNotRegex(line, r"refs/heads/(main|release/)|\borigin\s+(main|release/)",
                                            f"{workflow} job {name} pushes to main or a line: {line.strip()}")


if __name__ == "__main__":
    unittest.main()
