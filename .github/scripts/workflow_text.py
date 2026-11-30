"""Reading GitHub workflow files with the standard library only, for the guard tests.

    import workflow_text
    workflow_text.load(path.read_text())          # the YAML, as dicts, lists and scalars
    workflow_text.workflow_jobs(text)             # each job's block of text, by job name
    workflow_text.live_shell(run)                 # a `run:` script without its comments

`load` reads the block-style YAML the workflows here are written in: mappings, sequences (compact
`- key: value` items included), plain and quoted scalars, `|`/`>` block scalars with their
chomping indicator, one-line flow sequences and mappings, and comments. Anything else (anchors,
tags, multi-document files, multi-line flow collections) is refused with `ValueError`, so a
workflow written another way fails the tests instead of being read wrongly.
`test_release_workflows.py` checks it against PyYAML on every workflow when PyYAML is installed.

No third-party module: the `scripts` CI job and the release lines run these tests on a bare Python.
"""
import re

_TRUE = {"true", "True", "TRUE"}
_FALSE = {"false", "False", "FALSE"}
_NULL = {"null", "Null", "NULL", "~", ""}
_INT = re.compile(r"^[-+]?(0|[1-9][0-9]*)$")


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


def _strip_comment(line: str) -> str:
    quote = None
    for index, char in enumerate(line):
        if quote:
            if char == quote:
                quote = None
        elif char in "'\"" and (index == 0 or line[index - 1] in " [{,:"):
            quote = char
        elif char == "#" and (index == 0 or line[index - 1].isspace()):
            return line[:index].rstrip()
    return line.rstrip()


def _indent(line: str) -> int:
    return len(line) - len(line.lstrip(" "))


def _scalar(text: str):
    text = text.strip()
    if text.startswith(("&", "*", "!")):
        raise ValueError(f"anchors, aliases and tags are not read: {text!r}")
    if text.startswith("'"):
        if not text.endswith("'") or len(text) < 2:
            raise ValueError(f"unterminated quote: {text!r}")
        return text[1:-1].replace("''", "'")
    if text.startswith('"'):
        if not text.endswith('"') or len(text) < 2:
            raise ValueError(f"unterminated quote: {text!r}")
        body = text[1:-1]
        return re.sub(r'\\(["\\/nt])', lambda m: {"n": "\n", "t": "\t"}.get(m.group(1), m.group(1)), body)
    if text.startswith("["):
        if not text.endswith("]"):
            raise ValueError(f"multi-line flow sequences are not read: {text!r}")
        return [_scalar(item) for item in _split_flow(text[1:-1])]
    if text.startswith("{"):
        if not text.endswith("}"):
            raise ValueError(f"multi-line flow mappings are not read: {text!r}")
        found = {}
        for item in _split_flow(text[1:-1]):
            key, value = _split_key(item)
            found[_scalar(key)] = _scalar(value)
        return found
    if text in _TRUE:
        return True
    if text in _FALSE:
        return False
    if text in _NULL:
        return None
    if _INT.match(text):
        return int(text)
    return text


def _split_flow(body: str) -> list[str]:
    items, depth, quote, start = [], 0, None, 0
    for index, char in enumerate(body):
        if quote:
            if char == quote:
                quote = None
        elif char in "'\"":
            quote = char
        elif char in "[{":
            depth += 1
        elif char in "]}":
            depth -= 1
        elif char == "," and depth == 0:
            items.append(body[start:index])
            start = index + 1
    tail = body[start:]
    if tail.strip():
        items.append(tail)
    return [item.strip() for item in items if item.strip()]


def _split_key(text: str) -> tuple[str, str]:
    """`key: value` (or `key:`) split at the first `:` outside quotes followed by a space or the end."""
    quote = None
    for index, char in enumerate(text):
        if quote:
            if char == quote:
                quote = None
        elif char in "'\"" and index == 0:
            quote = char
        elif char == ":" and (index + 1 == len(text) or text[index + 1] == " "):
            return text[:index].strip(), text[index + 1:]
    raise ValueError(f"not a `key: value` line: {text!r}")


def _is_item(text: str) -> bool:
    return text == "-" or text.startswith("- ")


class _Reader:
    def __init__(self, text: str) -> None:
        if re.search(r"(?m)^---\s*$", text) and not text.lstrip().startswith("---"):
            raise ValueError("multi-document files are not read")
        self.raw = [line for line in text.splitlines() if line.strip() != "---"]
        self.lines = [_strip_comment(line) for line in self.raw]

    def skip(self, i: int) -> int:
        while i < len(self.lines) and not self.lines[i].strip():
            i += 1
        return i

    def block(self, i: int, indent: int):
        i = self.skip(i)
        if i >= len(self.lines) or _indent(self.lines[i]) < indent:
            return None, i
        at = _indent(self.lines[i])
        if _is_item(self.lines[i].strip()):
            return self.sequence(i, at)
        return self.mapping(i, at)

    def sequence(self, i: int, indent: int):
        items = []
        while True:
            i = self.skip(i)
            if i >= len(self.lines) or _indent(self.lines[i]) != indent or not _is_item(self.lines[i].strip()):
                return items, i
            content = self.lines[i].strip()[1:].lstrip()
            if not content:
                value, i = self.block(i + 1, indent + 1)
                items.append(value)
                continue
            column = indent + (len(self.lines[i].strip()) - len(content))
            if self._looks_like_key(content):
                self.lines[i] = " " * column + content
                value, i = self.mapping(i, column)
            else:
                value, i = self.value(content, i, indent)
            items.append(value)

    @staticmethod
    def _looks_like_key(text: str) -> bool:
        if text.startswith(("'", '"', "[", "{")):
            try:
                _split_key(text)
            except ValueError:
                return False
            return not text.startswith(("[", "{"))
        return bool(re.match(r"^[^\s:][^:]*?:( |$)", text))

    def mapping(self, i: int, indent: int):
        found = {}
        while True:
            i = self.skip(i)
            if i >= len(self.lines) or _indent(self.lines[i]) != indent or _is_item(self.lines[i].strip()):
                return found, i
            key_text, rest = _split_key(self.lines[i].strip())
            key = _scalar(key_text)
            if key in found:
                raise ValueError(f"key {key!r} given twice")
            found[key], i = self.value(rest.strip(), i, indent)

    def value(self, rest: str, i: int, indent: int):
        if rest.startswith(("|", ">")):
            return self.block_scalar(rest, i, indent)
        if rest:
            lines = [rest]
            j = i + 1
            while j < len(self.lines) and (not self.lines[j].strip() or _indent(self.lines[j]) > indent) \
                    and not rest.startswith(("'", '"', "[", "{")):
                if self.lines[j].strip():
                    lines.append(self.lines[j].strip())
                j += 1
            if len(lines) > 1:
                return " ".join(lines), j
            return _scalar(rest), i + 1
        j = self.skip(i + 1)
        if j < len(self.lines) and _indent(self.lines[j]) == indent and _is_item(self.lines[j].strip()):
            return self.sequence(j, indent)
        return self.block(i + 1, indent + 1)

    def block_scalar(self, header: str, i: int, indent: int):
        style, chomp = header[0], header[1:].strip()
        if chomp not in ("", "-", "+"):
            raise ValueError(f"block scalar header {header!r} is not read")
        body = []
        j = i + 1
        block_indent = None
        while j < len(self.raw):
            line = self.raw[j]
            if line.strip():
                if _indent(line) <= indent:
                    break
                if block_indent is None:
                    block_indent = _indent(line)
            body.append(line)
            j += 1
        while body and not body[-1].strip():
            body.pop()
            j -= 1
        text_lines = [line[block_indent or 0:] if line.strip() else "" for line in body]
        if style == "|":
            text = "\n".join(text_lines)
        else:
            text = re.sub(r"(?<!\n)\n(?!\n)", " ", "\n".join(text_lines))
        if chomp != "-":
            text += "\n"
        return text, self.skip(j) if j < len(self.raw) else j


def load(text: str):
    """The YAML document in `text` (see the module doc for what is read)."""
    reader = _Reader(text)
    value, i = reader.block(0, 0)
    i = reader.skip(i)
    if i < len(reader.lines):
        raise ValueError(f"line {i + 1} is not read: {reader.raw[i]!r}")
    return value
