"""Tests for check-published-schemas.py, the check Pages runs before it publishes the schema tree.

    python3 -m unittest discover -s .github/scripts -p 'test_*.py'

Each case writes a small schema tree to a temporary directory; one runs the check over this
repository's own `config.schema.json`, as the next release will publish it.
"""
import importlib.util
import json
import pathlib
import subprocess
import sys
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
SCRIPT = HERE / "check-published-schemas.py"
REPO = HERE.parents[1]

spec = importlib.util.spec_from_file_location("check_published_schemas", SCRIPT)
guard = importlib.util.module_from_spec(spec)
spec.loader.exec_module(guard)

RESOLVED = {"properties": {"sinks": {"$ref": "#/definitions/SinkName"}}, "definitions": {"SinkName": {"type": "string"}}}
UNRESOLVED = {"properties": {"sinks": {"propertyNames": {"$ref": "#/definitions/SinkName"}}}, "definitions": {}}


class Tree:
    """A schema tree in a temporary directory."""

    def __init__(self, versions: dict[str, object]) -> None:
        self.directory = tempfile.TemporaryDirectory()
        self.path = pathlib.Path(self.directory.name)
        for version, schema in versions.items():
            (self.path / version).mkdir()
            text = schema if isinstance(schema, str) else json.dumps(schema)
            (self.path / version / "config.schema.json").write_text(text, encoding="utf-8")

    def check(self) -> tuple[list[str], list[str]]:
        return guard.check(self.path)


class References(unittest.TestCase):
    def test_a_reference_to_a_held_definition_resolves(self) -> None:
        self.assertIsNone(guard.problem(json.dumps(RESOLVED)))

    def test_a_reference_to_a_missing_definition_is_named(self) -> None:
        self.assertIn("#/definitions/SinkName", guard.problem(json.dumps(UNRESOLVED)))

    def test_a_reference_inside_a_list_is_followed(self) -> None:
        schema = {"oneOf": [{"$ref": "#/definitions/Gone"}], "definitions": {}}

        self.assertIn("#/definitions/Gone", guard.problem(json.dumps(schema)))

    def test_a_reference_into_a_list_resolves_by_position(self) -> None:
        schema = {"oneOf": [{"type": "string"}], "properties": {"a": {"$ref": "#/oneOf/0"}, "b": {"$ref": "#/oneOf/1"}}}

        self.assertEqual(guard.problem(json.dumps(schema)), "names what it does not hold: #/oneOf/1")

    def test_an_escaped_pointer_step_is_read(self) -> None:
        schema = {"definitions": {"a/b": {}, "c~d": {}}, "allOf": [{"$ref": "#/definitions/a~1b"}, {"$ref": "#/definitions/c~0d"}]}

        self.assertIsNone(guard.problem(json.dumps(schema)))

    def test_a_reference_to_another_document_does_not_resolve(self) -> None:
        schema = {"properties": {"a": {"$ref": "https://example.com/other.json#/definitions/A"}}}

        self.assertIn("https://example.com/other.json", guard.problem(json.dumps(schema)))

    def test_text_that_is_not_json_is_a_problem(self) -> None:
        self.assertIn("is not JSON", guard.problem("{"))


class Trees(unittest.TestCase):
    def test_a_tree_of_loadable_schemas_passes(self) -> None:
        self.assertEqual(Tree({"v1.0.0": RESOLVED, "v1.0.1": RESOLVED}).check(), ([], []))

    def test_a_new_release_with_an_unresolved_reference_fails(self) -> None:
        errors, warnings = Tree({"v1.0.0": RESOLVED, "v1.0.1": UNRESOLVED}).check()

        self.assertEqual(warnings, [])
        self.assertEqual(len(errors), 1)
        self.assertIn("v1.0.1", errors[0])
        self.assertIn("#/definitions/SinkName", errors[0])

    def test_a_release_published_broken_is_a_warning(self) -> None:
        errors, warnings = Tree({"v0.19.2": UNRESOLVED, "v1.0.0": RESOLVED}).check()

        self.assertEqual(errors, [])
        self.assertEqual(len(warnings), 1)
        self.assertIn("v0.19.2", warnings[0])

    def test_a_listed_release_that_loads_must_leave_the_list(self) -> None:
        errors, _ = Tree({"v0.19.2": RESOLVED}).check()

        self.assertEqual(len(errors), 1)
        self.assertIn("PUBLISHED_BROKEN", errors[0])

    def test_the_aliases_are_not_read(self) -> None:
        self.assertEqual(Tree({"v1.0.0": RESOLVED, "v1.0": "{", "latest": "{"}).check(), ([], []))

    def test_a_release_without_its_config_schema_fails(self) -> None:
        tree = Tree({"v1.0.0": RESOLVED})
        (tree.path / "v1.0.1").mkdir()

        errors, _ = tree.check()

        self.assertEqual(len(errors), 1)
        self.assertIn("is missing", errors[0])

    def test_an_empty_tree_fails(self) -> None:
        errors, _ = Tree({}).check()

        self.assertEqual(len(errors), 1)


class Cli(unittest.TestCase):
    def run_on(self, tree: Tree) -> subprocess.CompletedProcess:
        return subprocess.run([sys.executable, str(SCRIPT), str(tree.path)], capture_output=True, text=True, check=False)

    def test_a_broken_new_release_exits_1_and_names_it(self) -> None:
        result = self.run_on(Tree({"v1.0.0": UNRESOLVED}))

        self.assertEqual(result.returncode, 1)
        self.assertIn("::error::", result.stdout)

    def test_a_release_published_broken_exits_0_with_a_warning(self) -> None:
        result = self.run_on(Tree({"v0.16.0": UNRESOLVED, "v1.0.0": RESOLVED}))

        self.assertEqual(result.returncode, 0)
        self.assertIn("::warning::", result.stdout)

    def test_this_repositorys_schema_would_be_published(self) -> None:
        schema = (REPO / "libs/1-config/config.schema.json").read_text(encoding="utf-8")

        self.assertIsNone(guard.problem(schema))


if __name__ == "__main__":
    unittest.main()
