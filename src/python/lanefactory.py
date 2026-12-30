"""The helper of lane scripts, API version 1: `def main(lane)` gets a `Lane`.

A lane says what comes next; the engine does it, records it and enforces the rules. A
resumed build runs the script again from the top and answers finished calls from its
records, so plain Python between two calls must give the same answers again.
"""
import collections.abc
import contextlib
import hashlib
import json
import os
import re
import sys
from pathlib import Path

__all__ = ["accepted", "Failed", "Lane", "LaneError", "Stopped"]

API = 1
PROMPT_MAX = 8000
CLASSES = ("author", "worker", "scout", "reviewer")
SCHEMA_KEYS = ("type", "required", "properties", "items", "enum")
SCHEMA_TYPES = ("object", "array", "string", "number", "integer", "boolean", "null")
SCHEMA_MAX = 8000
_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]*")
_DEPTH_MAX = 60
_HERE = os.path.dirname(os.path.abspath(__file__)) + os.sep


class Failed(Exception):
    """An agent could not do the work, or `accepted` ran out of tries. Uncaught, the build ends `fail`."""


class LaneError(Exception):
    """A mistake in the script, found by the helper."""


class Stopped(BaseException):
    """The engine ended the run. Not for lanes to catch."""


class Snapshot(collections.abc.Mapping):
    """A read-only map from repository to commit; `str()` gives the commit of the only repository."""

    __slots__ = ("_commits",)

    def __init__(self, commits):
        object.__setattr__(self, "_commits", dict(commits))

    def __setattr__(self, name, value):
        raise LaneError("a snapshot cannot be changed")

    def __getitem__(self, repo):
        return self._commits[repo]

    def __iter__(self):
        return iter(self._commits)

    def __len__(self):
        return len(self._commits)

    def __hash__(self):
        return hash(frozenset(self._commits.items()))

    def __str__(self):
        if len(self._commits) != 1:
            raise LaneError("str() of a snapshot needs exactly one repository")
        return next(iter(self._commits.values()))

    def __repr__(self):
        return "Snapshot(%r)" % (self._commits,)


class Args(dict):
    """The arguments of `start-build --arg`: a dict of texts that cannot be changed."""

    def _refuse(self, *_, **__):
        raise LaneError("lane.args cannot be changed")

    __setitem__ = __delitem__ = __ior__ = clear = pop = popitem = setdefault = update = _refuse


class Result:
    """What a call returned: `call`, `verdict`, `summary` and the fields of its operation."""

    def __init__(self, call, op, fields):
        self.__dict__.update(fields)
        self.__dict__.update(call=call, _op=op)

    def __setattr__(self, name, value):
        raise LaneError("a result cannot be changed")

    def __getattr__(self, name):
        known = ", ".join(sorted(k for k in self.__dict__ if not k.startswith("_")))
        raise AttributeError("the result of a %s call has no %r (it has: %s)" % (self.__dict__.get("_op"), name, known))

    def __repr__(self):
        return "<%s: %s>" % (self.call, self.verdict)


class Lane:
    """The engine, as a lane sees it. The label comes first and names the call."""

    def __init__(self, init, exchange, folder):
        self._goal = init["goal"]
        self._args = Args(init["args"])
        self._base = Snapshot(init["base"])
        self._head = Snapshot(init["head"])
        self._review_first = init.get("review_first", False)
        self._exchange = exchange
        self._folder = folder
        self._scopes = []
        self._uses = {}
        self._stopped = None

    @property
    def goal(self):
        return self._goal

    @property
    def args(self):
        return self._args

    @property
    def base(self):
        return self._base

    @property
    def head(self):
        return self._head

    @property
    def review_first(self):
        """Whether this build has a change reviewed before the full tests run on it. The same in every run."""
        return self._review_first

    def design(self, label="design", *, prompt=None, inputs=None):
        return self._call("design", label, prompt=_prompt(prompt), inputs=self._inputs(inputs))

    def author(self, label, *, prompt=None, inputs=None, schema=None, by="author"):
        return self._call("author", label, prompt=_prompt(prompt), inputs=self._inputs(inputs),
                          schema=_schema(schema), by=_unless(_class(by), "author"))

    def change(self, label="implement", *, prompt=None, inputs=None, repair=None, schema=None, by="worker"):
        return self._call("change", label, prompt=_prompt(prompt), inputs=self._inputs(inputs), repair=_repair(repair),
                          schema=_schema(schema), by=_unless(_class(by), "worker"))

    def check(self, label="verify"):
        return self._call("check", label)

    def review(self, label="review", *, prompt=None, inputs=None):
        return self._call("review", label, prompt=_prompt(prompt), inputs=self._inputs(inputs))

    def run(self, label, argv, *, commit=None, timeout_s=600):
        if isinstance(timeout_s, bool) or not isinstance(timeout_s, int) or timeout_s < 1:
            raise LaneError("timeout_s must be a whole number of seconds, 1 or more")
        argv = _texts("argv", argv)
        if not argv[0] or any("\0" in arg for arg in argv):
            raise LaneError("argv needs a program, and no entry may hold a NUL character")
        if commit is not None and (not _text("commit", commit).strip() or "\0" in commit):
            raise LaneError("commit must be a text that is not empty, the message of the commit, without a NUL character")
        return self._call("run", label, argv=argv, commit=commit, timeout_s=_unless(timeout_s, 600))

    def reset(self, to):
        if to is None:
            raise LaneError("reset needs a snapshot of this build, for example lane.base")
        self._call("reset", "reset", to=_commit("to", to))

    def finish(self, *, report=None, review=True, merge=True):
        for name, value in (("review", review), ("merge", merge)):
            if not isinstance(value, bool):
                raise LaneError("%s must be True or False" % name)
        self._call("finish", "finish", report=_plain("report", report), review=_unless(review, True), merge=_unless(merge, True))

    def done(self, summary):
        self._call("done", "done", summary=_text("summary", summary))

    def fail(self, reason):
        self._call("fail", "fail", reason=_text("reason", reason))

    @contextlib.contextmanager
    def scope(self, name):
        self._scopes.append(_name("a scope name", name))
        try:
            yield
        finally:
            self._scopes.pop()

    def _call(self, op, label, **args):
        if self._stopped is not None:
            raise Stopped(self._stopped)
        call = "/".join(self._scopes + [_name("a label", label)])
        self._uses[call] = self._uses.get(call, 0) + 1
        if self._uses[call] > 1:
            call = "%s#%d" % (call, self._uses[call])
        # An argument left at its default is not sent: a later optional one keeps old hashes.
        args = {k: v for k, v in args.items() if v is not None}
        answer = self._exchange({"call": call, "op": op, "args": args, "line": self._line()})
        if answer is None or "stop" in answer:
            self._stopped = "the engine is gone" if answer is None else answer["stop"]
            raise Stopped(self._stopped)
        self._head = Snapshot(answer["head"])
        if "failed" in answer:
            raise Failed(answer["failed"])
        return Result(call, op, answer["result"])

    def _line(self):
        frame = sys._getframe(1)
        while frame is not None:
            name = in_folder(frame.f_code.co_filename, self._folder)
            if name is not None:
                return "%s:%d" % (name, frame.f_lineno)
            frame = frame.f_back
        return None

    def _inputs(self, inputs):
        if inputs is None:
            return None
        if not isinstance(inputs, (list, tuple)):
            raise LaneError("inputs must be a list, not %s" % type(inputs).__name__)
        return [self._input(item) for item in inputs]

    def _input(self, item):
        if isinstance(item, Result):
            return {"result": item.call}
        if isinstance(item, str):
            return {"text": _text("an input", item)}
        if isinstance(item, Path):
            root = os.path.realpath(self._folder)
            path = os.path.realpath(os.path.join(self._folder, str(item)))
            name = in_folder(path, root)
            if name is None:
                raise LaneError("the input file %s is not in the script's folder" % item)
            try:
                with open(path, "rb") as f:
                    data = f.read()
            except OSError as e:
                raise LaneError("the input file %s cannot be read: %s" % (item, e.strerror)) from None
            return {"file": _text("an input file name", name), "sha256": hashlib.sha256(data).hexdigest()}
        raise LaneError("an input must be a result, a text or a Path, not %s" % type(item).__name__)


def in_folder(path, folder):
    """The path of `path` below `folder`, or None when it lies elsewhere. The helper's own files never
    count: their temporary folder is below the script's when the lane lies in the temporary folder."""
    if path.startswith(_HERE):
        return None
    top = folder.rstrip(os.sep) + os.sep
    return path[len(top):] if path.startswith(top) else None


def _unless(value, default):
    return None if value == default else value


def _name(what, name):
    if not isinstance(name, str) or not _NAME.fullmatch(name):
        raise LaneError("%s holds letters, digits, '.', '_' and '-' and starts with a letter or digit, not %r" % (what, name))
    return name


def _text(what, value):
    if not isinstance(value, str):
        raise LaneError("%s must be a text, not %s" % (what, type(value).__name__))
    try:
        value.encode("utf-8")
    except UnicodeEncodeError:
        raise LaneError("%s holds characters that are not valid Unicode text" % what) from None
    return value


def _texts(what, value):
    if not isinstance(value, (list, tuple)) or not value:
        raise LaneError("%s must be a list of texts with at least one entry" % what)
    return [_text("an entry of %s" % what, v) for v in value]


def _prompt(prompt):
    if prompt is not None and len(_text("prompt", prompt)) > PROMPT_MAX:
        raise LaneError("prompt has %d characters, more than the limit of %d; pass long texts through inputs"
                        % (len(prompt), PROMPT_MAX))
    return prompt


def _class(name):
    if _text("by", name) not in CLASSES:
        raise LaneError("by names a class of the profile (%s), not %r" % (", ".join(CLASSES), name))
    return name


def _at_least_one(what, value):
    if not isinstance(value, int) or isinstance(value, bool) or value < 1:
        raise LaneError("%s must be a whole number of 1 or more, not %r" % (what, value))


def _repair(repair):
    if repair is None:
        return None
    if not isinstance(repair, Result) or repair._op not in ("check", "review", "run"):
        raise LaneError("repair takes the result of a check, review or run call")
    return {"result": repair.call}


def _commit(what, value):
    if isinstance(value, Snapshot):
        return dict(value)
    if isinstance(value, str) and value:
        return _text(what, value)
    raise LaneError("%s must be a snapshot or the id of a commit" % what)


def _schema(schema):
    """`schema` as plain JSON. The engine checks the same again (`src/schema.rs`)."""
    if schema is None:
        return None
    # Tuples are lists from here on, and the depth is limited.
    schema = _plain("schema", schema)
    _schema_part(schema)
    if schema.get("type") != "object":
        raise LaneError("the root of a schema needs 'type': 'object'; a list is a property of it")
    size = len(json.dumps(schema, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))
    if size > SCHEMA_MAX:
        raise LaneError("the schema has %d bytes as JSON, more than the limit of %d" % (size, SCHEMA_MAX))
    return schema


def _schema_part(schema):
    if not isinstance(schema, dict):
        raise LaneError("a schema must be a dict, not %s" % type(schema).__name__)
    for key in schema:
        if key not in SCHEMA_KEYS:
            raise LaneError("unknown schema key %r (known: %s)" % (key, ", ".join(SCHEMA_KEYS)))
    if "type" in schema and schema["type"] not in SCHEMA_TYPES:
        raise LaneError("unknown schema type %r (known: %s)" % (schema["type"], ", ".join(SCHEMA_TYPES)))
    required = schema.get("required", [])
    if not isinstance(required, list) or not all(isinstance(name, str) for name in required):
        raise LaneError("the schema key 'required' must be a list of texts")
    if "enum" in schema and (not isinstance(schema["enum"], list) or not schema["enum"]):
        raise LaneError("the schema key 'enum' must be a list with at least one entry")
    properties = schema.get("properties", {})
    if not isinstance(properties, dict):
        raise LaneError("the schema key 'properties' must be a dict")
    for part in list(properties.values()) + ([schema["items"]] if "items" in schema else []):
        _schema_part(part)


def _plain(what, value, depth=0):
    """`value` as plain JSON. A set has no order and other objects no fixed form: refused."""
    if depth > _DEPTH_MAX:
        raise LaneError("%s is nested too deeply" % what)
    if value is None or isinstance(value, bool):
        return value
    if isinstance(value, str):
        return _text(what, value)
    if isinstance(value, int):
        if not -2 ** 63 <= value < 2 ** 64:
            raise LaneError("%s holds a whole number of more than 64 bits" % what)
        return int(value)
    if isinstance(value, float):
        if value != value or value in (float("inf"), float("-inf")):
            raise LaneError("%s holds a number that JSON does not have" % what)
        return float(value)
    if isinstance(value, Snapshot):
        return dict(value)
    if isinstance(value, (list, tuple)):
        return [_plain(what, v, depth + 1) for v in value]
    if isinstance(value, dict):
        for key in value:
            if not isinstance(key, str):
                raise LaneError("%s holds a dict key that is not a text: %r" % (what, key))
        return {_text(what, k): _plain(what, v, depth + 1) for k, v in value.items()}
    raise LaneError("%s holds a %s; use texts, numbers, lists and dicts" % (what, type(value).__name__))


def accepted(lane, *, prompt=None, inputs=None, repair=None, tries=5, rounds=3, change_first=True):
    """Change, check, review, repaired until check and review accept head; with lane.review_first the
    review comes before the check. Returns the accepting review. change_first=False judges
    the present head first. The reviews get the prompt too: they judge what it asks for, no more.
    Raises Failed when tries or rounds run out, or when nothing was changed. Only rejected reviews
    count as rounds."""
    _at_least_one("tries", tries)
    _at_least_one("rounds", rounds)
    rejected = 0
    for n in range(tries + 1):
        if n or change_first:
            if n == tries + (not change_first):
                break
            lane.change(prompt=prompt, inputs=inputs, repair=repair)
            if lane.head == lane.base:
                raise Failed("the agent found nothing to change")
        if not lane.review_first:
            repair = lane.check()
            if not repair.ok:
                continue
        repair = review = lane.review(prompt=prompt, inputs=inputs)
        if not review.ok:
            rejected += 1
            if rejected == rounds:
                break
            continue
        if lane.review_first:
            repair = lane.check()
            if not repair.ok:
                continue
        return review
    raise Failed(f"not accepted after {rejected} rejected reviews; newest result: {repair.call}")
