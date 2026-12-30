"""Checks one lane file without running it: `python3 lane_check.py LANE.py`. Prints one JSON object:
`{"problem": null}` or, in `problem`, `{"line": 3, "message": "..."}`."""
import ast
import inspect
import json
import sys

import lanefactory


def keywords(function):
    kinds = (inspect.Parameter.POSITIONAL_OR_KEYWORD, inspect.Parameter.KEYWORD_ONLY)
    return [p.name for p in inspect.signature(function).parameters.values() if p.kind in kinds and p.name != "self"]


NAMES = {n: v for n, v in vars(lanefactory.Lane).items() if not n.startswith("_")}
KEYWORDS = {n: keywords(v) for n, v in NAMES.items() if callable(v)}


def main_problem(tree):
    mains = [n for n in tree.body if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef)) and n.name == "main"]
    if not mains:
        return 1, "the lane has no `def main(lane)`"
    node, a = mains[-1], mains[-1].args
    if isinstance(node, ast.AsyncFunctionDef) or len(a.posonlyargs + a.args) != 1 or a.vararg or a.kwonlyargs or a.kwarg:
        return node.lineno, "main must be `def main(lane)`, with one parameter"
    # The names are checked on `lane`; under another name a wrong one would pass.
    if (a.posonlyargs + a.args)[0].arg != "lane":
        return node.lineno, "main must be `def main(lane)`: its parameter is called lane"
    return None


def name_problems(tree):
    for node in ast.walk(tree):
        if isinstance(node, ast.Attribute) and isinstance(node.value, ast.Name):
            if node.value.id == "lane" and node.attr not in NAMES:
                yield node.lineno, "unknown name lane.%s (known: %s)" % (node.attr, ", ".join(sorted(NAMES)))
        elif isinstance(node, ast.Call):
            f = node.func
            if isinstance(f, ast.Attribute) and isinstance(f.value, ast.Name) and f.value.id == "lane" and f.attr in KEYWORDS:
                for k in node.keywords:
                    if k.arg is not None and k.arg not in KEYWORDS[f.attr]:
                        known = ", ".join(KEYWORDS[f.attr])
                        yield k.value.lineno, "lane.%s has no argument %s (known: %s)" % (f.attr, k.arg, known)
                    elif k.arg == "inputs" and isinstance(k.value, (ast.List, ast.Tuple)):
                        for item in k.value.elts:
                            if (isinstance(item, ast.Attribute) and isinstance(item.value, ast.Name)
                                    and item.value.id == "lane" and item.attr in ("base", "head")):
                                yield item.lineno, "an input must be a result, a text or a Path, not a snapshot (lane.%s)" % item.attr
        elif isinstance(node, ast.ImportFrom) and node.module == "lanefactory" and not node.level:
            for name in node.names:
                if name.name != "*" and name.name not in lanefactory.__all__:
                    known = ", ".join(lanefactory.__all__)
                    yield node.lineno, "lanefactory has no %s to import (known: %s)" % (name.name, known)


def check(path):
    """The first problem, if any."""
    with open(path, "rb") as f:
        source = f.read()
    try:
        compile(source, path, "exec", dont_inherit=True)
        tree = ast.parse(source, path)
    except SyntaxError as e:
        return e.lineno or 1, "syntax error: %s" % e.msg
    except ValueError as e:
        return 1, "syntax error: %s" % e
    found = list(name_problems(tree))
    return min(found) if found else main_problem(tree)


if __name__ == "__main__":
    first = check(sys.argv[1])
    print(json.dumps({"problem": first and {"line": first[0], "message": first[1]}}))
