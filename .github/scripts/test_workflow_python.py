"""Every workflow job that runs a release script runs it on a Python that has `tomllib` (3.11+).

    python3 -m unittest discover -s .github/scripts -p 'test_*.py'

`release_groups.py` needs Python 3.11 (`MINIMUM_PYTHON`), and so does every script that runs it:
one importing it, or one naming it in its code (`build-manuals.sh`; comments and docstrings name
nothing, as in `change_class.ci_scripts`). A job that names any of them by path
must either run on a runner image whose own Python is new enough (`MODERN_RUNNERS`, by label) or
install one with `actions/setup-python` at 3.11 or later. dist's jobs run on `ubuntu-22.04`
(Python 3.10) and on a matrix of runners, which is why `release.yml` needs the setup step.

The workflows are read as text, job by job, with `change_class.workflow_jobs`: a label written as
an expression (a matrix) is never taken as modern.
"""
import pathlib
import re
import sys
import unittest

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import change_class  # noqa: E402

REPO = HERE.parents[1]
# Runner labels whose image carries Python 3.11 or later (actions/runner-images: Ubuntu 24.04
# ships 3.12, 26.04 newer; `ubuntu-latest` is 26.04).
MODERN_RUNNERS = {"ubuntu-latest", "ubuntu-24.04", "ubuntu-24.04-arm", "ubuntu-26.04", "ubuntu-26.04-arm"}
SETUP_PYTHON = re.compile(r"uses:\s*actions/setup-python@\S+\s*\n(?:\s+.*\n)*?\s+python-version:\s*[\"']?(\d+)\.(\d+)")


def scripts_needing_python(scripts: pathlib.Path) -> set[str]:
    """`release_groups.py` and every script that runs it, transitively, by import or by name."""
    needing = {"release_groups.py"}
    texts = {
        path.name: change_class.code_text(path.name, path.read_text(encoding="utf-8", errors="replace"))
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


def setup_python_version(job: str) -> tuple[int, int] | None:
    found = SETUP_PYTHON.search(job + "\n")
    return (int(found.group(1)), int(found.group(2))) if found else None


def problems(root: pathlib.Path) -> list[str]:
    needing = scripts_needing_python(root / ".github/scripts")
    found = []
    for workflow in sorted((root / ".github/workflows").glob("*.yml")):
        text = change_class.code_text(workflow.name, workflow.read_text(encoding="utf-8"))
        for name, job in change_class.workflow_jobs(text).items():
            used = sorted(script for script in needing if f".github/scripts/{script}" in job)
            if not used:
                continue
            version = setup_python_version(job)
            if version is not None and version >= (3, 11):
                continue
            if version is None and runner(job) in MODERN_RUNNERS:
                continue
            found.append(f"{workflow.name} job {name!r} runs {', '.join(used)} on {runner(job)!r} "
                         "without a Python 3.11+ (add actions/setup-python, python-version 3.11 or later)")
    return found


class WorkflowPython(unittest.TestCase):
    def test_every_job_running_a_release_script_has_python_3_11(self) -> None:
        self.assertEqual(problems(REPO), [])

    def test_the_scripts_running_release_groups_are_found(self) -> None:
        needing = scripts_needing_python(REPO / ".github/scripts")

        self.assertTrue({"release_groups.py", "release-bump.py", "check-release-trains.py", "build-manuals.sh"} <= needing)

    def test_a_job_on_an_old_runner_without_setup_python_is_named(self) -> None:
        job = "    runs-on: ubuntu-22.04\n    steps:\n      - run: python3 .github/scripts/release_groups.py latest\n"

        self.assertIsNone(setup_python_version(job))
        self.assertEqual(runner(job), "ubuntu-22.04")

    def test_a_matrix_runner_needs_setup_python(self) -> None:
        job = "    runs-on: ${{ matrix.runner }}\n"

        self.assertNotIn(runner(job), MODERN_RUNNERS)

    def test_setup_python_is_read_with_its_version(self) -> None:
        job = (
            "    steps:\n      - name: Python\n        id: python\n        uses: actions/setup-python@v7\n"
            "        with:\n          python-version: \"3.12\"\n"
        )

        self.assertEqual(setup_python_version(job), (3, 12))
        self.assertEqual(setup_python_version(job.replace("3.12", "3.10")), (3, 10))


if __name__ == "__main__":
    unittest.main()
