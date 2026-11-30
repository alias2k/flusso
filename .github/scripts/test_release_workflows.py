"""The release workflows keep one copy of the publish and one place for its secret.

    python3 -m unittest discover -s .github/scripts -p 'test_*.py'

The button (`release-line.yml`) and a hand-pushed group tag (`publish.yml`) must run the same
checks and the same publish: both call `publish-groups.yml`, the only workflow that runs
`release_groups.py check-tag`, `publish` (outside a dry run) or `tag-and-release`. The registry
token is read only by a job in the `release` environment, whose required reviewers approve it.
The workflows are read as text, job by job (`change_class.workflow_jobs`).
"""
import pathlib
import re
import sys
import unittest

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import change_class  # noqa: E402

WORKFLOWS = HERE.parents[1] / ".github/workflows"
SHARED = "publish-groups.yml"


def jobs() -> dict[tuple[str, str], str]:
    found = {}
    for workflow in sorted(WORKFLOWS.glob("*.yml")):
        text = change_class.code_text(workflow.name, workflow.read_text(encoding="utf-8"))
        for name, job in change_class.workflow_jobs(text).items():
            found[(workflow.name, name)] = job
    return found


class ReleaseWorkflows(unittest.TestCase):
    def test_only_the_shared_workflow_checks_publishes_and_tags(self) -> None:
        for (workflow, name), job in jobs().items():
            for command in ("check-tag", "tag-and-release", "group-tag"):
                if f"release_groups.py {command}" in job:
                    self.assertEqual(workflow, SHARED, f"{workflow} job {name} runs `{command}`")
            if re.search(r"release_groups\.py publish\b", job) and "--dry-run" not in job:
                self.assertEqual((workflow, name), (SHARED, "publish"))

    def test_both_ways_to_release_call_the_shared_workflow(self) -> None:
        callers = {workflow for (workflow, _), job in jobs().items() if f"uses: ./.github/workflows/{SHARED}" in job}

        self.assertEqual(callers, {"publish.yml", "release-line.yml"})

    def test_the_registry_token_is_read_only_behind_the_release_environment(self) -> None:
        readers = [key for key, job in jobs().items() if "secrets.CARGO_REGISTRY_TOKEN" in job]

        self.assertEqual(readers, [(SHARED, "publish")])
        self.assertRegex(jobs()[(SHARED, "publish")], r"(?m)^    environment: release\s*$")
        self.assertRegex(jobs()[(SHARED, "publish")], r"if: \$\{\{ !inputs\.dry-run \}\}")

    def test_the_button_reads_its_workflow_from_the_line_it_releases(self) -> None:
        prepare = jobs()[("release-line.yml", "prepare")]

        self.assertIn('check-line --ref "$GITHUB_REF_NAME" --ref-type "$GITHUB_REF_TYPE"', prepare)
        self.assertNotIn("inputs.line", prepare)
        self.assertLess(prepare.index("check-line"), prepare.index("pulls/$NUMBER/merge"))

    def test_the_button_merges_only_the_head_whose_checks_it_read(self) -> None:
        prepare = jobs()[("release-line.yml", "prepare")]

        self.assertIn('-f sha="$HEAD"', prepare)
        self.assertLess(prepare.index('--sha "$HEAD"'), prepare.index("pulls/$NUMBER/merge"))

    def test_a_tag_the_button_pushed_is_not_published_twice(self) -> None:
        call = jobs()[("publish.yml", "publish")]

        self.assertIn("if: needs.origin.outputs.button != 'true'", call)


if __name__ == "__main__":
    unittest.main()
