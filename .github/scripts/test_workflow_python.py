"""Every workflow step that runs a release script runs it on a Python that has `tomllib` (3.11+).

    python3 -m unittest discover -s .github/scripts -p 'test_*.py'

`release_groups.py` needs Python 3.11 (`MINIMUM_PYTHON`), and so does every script that runs it:
one importing it, or one naming it in its code (`build-manuals.sh`; comments and docstrings name
nothing, as in `change_class.ci_scripts`). A step uses such a script when it names it by path
(`.github/scripts/release_groups.py`), imports it inline (`python3 -c 'import release_groups'`),
or runs a local composite action (`uses: ./.github/actions/<name>`) one of whose steps does,
before that action sets up a Python of its own.

Each such step needs a Python 3.11+ by the time it runs: the runner image's own (`MODERN_RUNNERS`,
by label) or an `actions/setup-python` step at 3.11 or later **earlier in the same job** (a
setup-python at an older version replaces the image's). dist's jobs run on `ubuntu-22.04`
(Python 3.10) and on a matrix of runners, which is why `release.yml` needs the setup step.

The workflows are read as text, job by job (`workflow_text.workflow_jobs`), then step by step: a
label written as an expression (a matrix) is never taken as modern. Not covered: a script reached
through a remote action or a reusable workflow's caller, which the called file's own steps cover.
"""
import pathlib
import re
import sys
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import workflow_text  # noqa: E402

REPO = HERE.parents[1]
# Runner labels whose image carries Python 3.11 or later (actions/runner-images: Ubuntu 24.04
# ships 3.12, 26.04 newer; `ubuntu-latest` is 26.04).
MODERN_RUNNERS = {"ubuntu-latest", "ubuntu-24.04", "ubuntu-24.04-arm", "ubuntu-26.04", "ubuntu-26.04-arm"}
SETUP_PYTHON = re.compile(r"uses:\s*actions/setup-python@\S+\s*\n(?:\s+.*\n)*?\s+python-version:\s*[\"']?(\d+)\.(\d+)")


def scripts_needing_python(scripts: pathlib.Path) -> set[str]:
    """`release_groups.py` and every script that runs it, transitively, by import or by name."""
    needing = {"release_groups.py"}
    texts = {
        path.name: workflow_text.code_text(path.name, path.read_text(encoding="utf-8", errors="replace"))
        for path in scripts.iterdir() if path.is_file()
    }
    grown = True
    while grown:
        grown = False
        for name, text in texts.items():
            if name in needing:
                continue
            for needed in list(needing):
                stem = needed.removesuffix(".py")
                if re.search(rf"(?m)^\s*(?:import|from)\s+{re.escape(stem)}\b", text) or needed in text:
                    needing.add(name)
                    grown = True
                    break
    return {name for name in needing if not name.startswith("test_")}


def runner(job: str) -> str | None:
    found = re.search(r"(?m)^    runs-on:\s*[\"']?([^\"'\s]+)[\"']?\s*$", job)
    return found.group(1) if found else None


def setup_python_version(step: str) -> tuple[int, int] | None:
    found = SETUP_PYTHON.search(step + "\n")
    return (int(found.group(1)), int(found.group(2))) if found else None


def steps(text: str) -> list[str]:
    """The items of the first `steps:` list in `text`, each with its lines."""
    lines = text.splitlines()
    begin = next((i for i, line in enumerate(lines) if re.match(r"^\s*steps:\s*$", line)), None)
    if begin is None:
        return []
    items: list[list[str]] = []
    indent = None
    for line in lines[begin + 1:]:
        if not line.strip():
            continue
        width = len(line) - len(line.lstrip())
        if indent is None:
            indent = width
        if width < indent:
            break
        if width == indent and line.lstrip().startswith("- "):
            items.append([line])
        elif items:
            items[-1].append(line)
    return ["\n".join(item) for item in items]


def scripts_used(step: str, needing: set[str]) -> set[str]:
    """The scripts of `needing` a step names by path or imports inline."""
    used = {script for script in needing if f".github/scripts/{script}" in step}
    for script in needing:
        stem = script.removesuffix(".py")
        if script.endswith(".py") and re.search(rf"\b(?:import|from)\s+{re.escape(stem)}\b", step):
            used.add(script)
    return used


def unready(step_list: list[str], ready: bool, needing: set[str], actions: pathlib.Path,
            seen: frozenset = frozenset()) -> tuple[list[tuple[int, set[str]]], bool]:
    """The steps (index, scripts) that run a script with no Python 3.11+ yet, and whether one is
    set up at the end. A local composite action's steps run in line, starting from `ready`."""
    found = []
    for index, step in enumerate(step_list):
        version = setup_python_version(step)
        if version is not None:
            ready = version >= (3, 11)
            continue
        used = scripts_used(step, needing)
        action = re.search(r"uses:\s*\./\.github/actions/([A-Za-z0-9_.-]+)", step)
        if action and action.group(1) not in seen:
            path = actions / action.group(1) / "action.yml"
            if path.is_file():
                inner, ready_after = unready(steps(workflow_text.code_text(path.name, path.read_text())), ready,
                                             needing, actions, seen | {action.group(1)})
                for _, scripts in inner:
                    used |= scripts
                ready = ready_after
        if used and not ready:
            found.append((index, used))
    return found, ready


def problems(root: pathlib.Path) -> list[str]:
    needing = scripts_needing_python(root / ".github/scripts")
    found = []
    for workflow in sorted((root / ".github/workflows").glob("*.yml")):
        text = workflow_text.code_text(workflow.name, workflow.read_text(encoding="utf-8"))
        for name, job in workflow_text.workflow_jobs(text).items():
            late, _ = unready(steps(job), runner(job) in MODERN_RUNNERS, needing, root / ".github/actions")
            for index, used in late:
                found.append(f"{workflow.name} job {name!r} step {index + 1} runs {', '.join(sorted(used))} on "
                             f"{runner(job)!r} without a Python 3.11+ before it (add actions/setup-python, "
                             "python-version 3.11 or later, ahead of that step)")
    return found


class WorkflowPython(unittest.TestCase):
    def test_every_job_running_a_release_script_has_python_3_11(self) -> None:
        self.assertEqual(problems(REPO), [])

    def test_the_scripts_running_release_groups_are_found(self) -> None:
        scripts = REPO / ".github/scripts"
        needing = scripts_needing_python(scripts)
        expected = {"release_groups.py", "release-bump.py", "check-release-trains.py"}
        manuals = scripts / "build-manuals.sh"
        if manuals.is_file() and "release_groups.py" in workflow_text.code_text(manuals.name, manuals.read_text()):
            expected.add("build-manuals.sh")

        self.assertTrue(expected <= needing, expected - needing)

    def test_a_job_on_an_old_runner_without_setup_python_is_named(self) -> None:
        job = "    runs-on: ubuntu-22.04\n    steps:\n      - run: python3 .github/scripts/release_groups.py latest\n"

        self.assertEqual(self.late(job), [(0, {"release_groups.py"})])

    def test_a_matrix_runner_needs_setup_python(self) -> None:
        job = "    runs-on: ${{ matrix.runner }}\n"

        self.assertNotIn(runner(job), MODERN_RUNNERS)

    def test_setup_python_after_the_step_that_needs_it_is_too_late(self) -> None:
        job = ("    runs-on: ubuntu-22.04\n    steps:\n      - run: python3 .github/scripts/release_groups.py latest\n"
               "      - uses: actions/setup-python@v7\n        with:\n          python-version: \"3.12\"\n"
               "      - run: python3 .github/scripts/release_groups.py latest\n")

        self.assertEqual(self.late(job), [(0, {"release_groups.py"})])

    def test_an_older_setup_python_replaces_the_images_python(self) -> None:
        job = ("    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/setup-python@v7\n        with:\n"
               "          python-version: \"3.10\"\n      - run: python3 .github/scripts/release_groups.py latest\n")

        self.assertEqual(self.late(job), [(1, {"release_groups.py"})])

    def test_an_inline_import_needs_python_too(self) -> None:
        job = ("    runs-on: ubuntu-22.04\n    steps:\n      - run: |\n"
               "          PYTHONPATH=.github/scripts python3 -c 'import release_groups; print(1)'\n")

        self.assertEqual(self.late(job), [(0, {"release_groups.py"})])

    def test_a_composite_action_running_a_script_needs_python_before_it(self) -> None:
        with tempfile.TemporaryDirectory() as base:
            actions = pathlib.Path(base)
            (actions / "versions").mkdir()
            (actions / "versions/action.yml").write_text(
                "runs:\n  using: composite\n  steps:\n    - shell: bash\n"
                "      run: python3 .github/scripts/release_groups.py latest\n")
            (actions / "own-python").mkdir()
            (actions / "own-python/action.yml").write_text(
                "runs:\n  using: composite\n  steps:\n    - uses: actions/setup-python@v7\n      with:\n"
                "        python-version: \"3.12\"\n    - shell: bash\n"
                "      run: python3 .github/scripts/release_groups.py latest\n")
            job = ("    runs-on: ubuntu-22.04\n    steps:\n      - uses: ./.github/actions/own-python\n"
                   "      - uses: ./.github/actions/versions\n")
            bare = "    runs-on: ubuntu-22.04\n    steps:\n      - uses: ./.github/actions/versions\n"

            self.assertEqual(self.late(job, actions), [])
            self.assertEqual(self.late(bare, actions), [(0, {"release_groups.py"})])

    def late(self, job: str, actions: pathlib.Path = pathlib.Path("/nonexistent")) -> list:
        needing = scripts_needing_python(REPO / ".github/scripts")
        return unready(steps(job), runner(job) in MODERN_RUNNERS, needing, actions)[0]

    def test_setup_python_is_read_with_its_version(self) -> None:
        job = (
            "    steps:\n      - name: Python\n        id: python\n        uses: actions/setup-python@v7\n"
            "        with:\n          python-version: \"3.12\"\n"
        )

        self.assertEqual(setup_python_version(job), (3, 12))
        self.assertEqual(setup_python_version(job.replace("3.12", "3.10")), (3, 10))


if __name__ == "__main__":
    unittest.main()
