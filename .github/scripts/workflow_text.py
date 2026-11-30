"""Reading GitHub workflow files for the guard tests.

    import workflow_text
    workflow_text.load(path.read_text())          # the YAML, as dicts, lists and scalars
    workflow_text.workflow_jobs(text)             # each job's block of text, by job name
    workflow_text.live_shell(run)                 # a `run:` script without its comments

`load` is PyYAML's safe loader with YAML 1.2's booleans, as GitHub reads a workflow: `on`, `yes`
and `off` stay strings, a second document is refused, escapes are decoded. PyYAML is installed by
the `scripts` CI job (`python3-yaml`); where it is missing, `require_yaml` fails the test under
GitHub Actions and skips it loudly anywhere else.
"""
import os
import re
import sys
import unittest

try:
    import yaml
except ImportError:  # pragma: no cover - depends on the machine
    yaml = None


def code_text(name: str, text: str) -> str:
    """A script or workflow without its whole-line comments and Python docstrings: a name
    mentioned in prose is not a call."""
    if name.endswith(".py"):
        text = re.sub(r'(?s)"""(.*?)"""', "", text)
    return "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))


def workflow_jobs(text: str) -> dict[str, str]:
    """A workflow's jobs, each key with the text of its block (two-space job keys under `jobs:`)."""
    jobs: dict[str, list[str]] = {}
    current = None
    inside = False
    for line in text.splitlines():
        if re.match(r"^jobs:\s*$", line):
            inside = True
            continue
        if inside and re.match(r"^\S", line):
            inside = False
            current = None
        if not inside:
            continue
        key = re.match(r"^  ([A-Za-z0-9_-]+):\s*$", line)
        if key:
            current = key.group(1)
            jobs[current] = []
        elif current is not None:
            jobs[current].append(line)
    return {key: "\n".join(lines) for key, lines in jobs.items()}


def live_shell(script: str) -> str:
    """A shell script as its live code: continuation lines joined, each comment removed (a `#`
    at a word's start outside quotes), so a flag behind a `#` is not code."""
    joined = re.sub(r"\s*\\\n\s*", " ", script)
    lines = []
    for line in joined.splitlines():
        quote = None
        kept = []
        for index, char in enumerate(line):
            if quote:
                if char == quote:
                    quote = None
            elif char in "'\"":
                quote = char
            elif char == "#" and (index == 0 or line[index - 1].isspace()):
                break
            kept.append(char)
        lines.append("".join(kept).rstrip())
    return "\n".join(lines)


def require_yaml(case: unittest.TestCase) -> None:
    """Fail `case` under GitHub Actions when PyYAML is missing; skip it loudly anywhere else."""
    if yaml is not None:
        return
    if os.environ.get("GITHUB_ACTIONS") == "true":
        case.fail("PyYAML is not installed: the scripts job installs python3-yaml before the tests")
    print(f"\n*** PyYAML is not installed: {case.id()} is SKIPPED here; CI runs it ***", file=sys.stderr)
    case.skipTest("PyYAML is not installed")


if yaml is not None:
    class _Loader(yaml.SafeLoader):
        """The safe loader, booleans as YAML 1.2 (and GitHub) read them."""

    _Loader.yaml_implicit_resolvers = {
        first: [(tag, pattern) for tag, pattern in resolvers if tag != "tag:yaml.org,2002:bool"]
        for first, resolvers in yaml.SafeLoader.yaml_implicit_resolvers.items()
    }
    _Loader.add_implicit_resolver(
        "tag:yaml.org,2002:bool", re.compile(r"^(?:true|True|TRUE|false|False|FALSE)$"), list("tTfF"))


def load(text: str):
    """The one YAML document in `text`; a second document raises `ValueError`."""
    if yaml is None:
        raise ImportError("PyYAML is not installed")
    try:
        return yaml.load(text, Loader=_Loader)  # noqa: S506 - a SafeLoader subclass
    except yaml.composer.ComposerError as error:
        raise ValueError(str(error)) from error
