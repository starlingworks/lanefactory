"""Runs one lane file for the host: `python3 lane_runner.py LANE.py`, JSON lines on stdin and stdout."""
import json
import os
import sys
import traceback
import types

import lanefactory

TEXT_MAX = 16000
STARTS = ("subprocess.Popen", "os.system", "os.exec", "os.posix_spawn", "os.spawn", "os.fork", "os.forkpty", "pty.spawn")
WRITES = os.O_WRONLY | os.O_RDWR | os.O_CREAT | os.O_TRUNC | os.O_APPEND

guarding = False


def guard(event, args):
    if not guarding:
        return
    if event in STARTS:
        raise lanefactory.LaneError("a lane must not start a process; use lane.run()")
    if event in ("socket.connect", "socket.bind"):
        raise lanefactory.LaneError("a lane must not open a network connection; use lane.run()")
    if event == "open" and isinstance(args[2], int) and args[2] & WRITES:
        raise lanefactory.LaneError("a lane must not write files (%s); use lane.run()" % (args[0],))


class Pipe:
    """The protocol, on copies of the first descriptors; the lane's prints go to stderr."""

    def __init__(self):
        self.replies = os.fdopen(os.dup(0), "r", encoding="utf-8", newline="\n")
        self.requests = os.dup(1)
        os.dup2(2, 1)
        null = os.open(os.devnull, os.O_RDONLY)
        os.dup2(null, 0)
        os.close(null)

    def send(self, message):
        data = (json.dumps(message, allow_nan=False) + "\n").encode("ascii")
        try:
            while data:
                data = data[os.write(self.requests, data):]
        except BrokenPipeError:
            pass

    def receive(self):
        line = self.replies.readline()
        return json.loads(line) if line.endswith("\n") else None

    def exchange(self, message):
        self.send(message)
        return self.receive()


def load(path):
    """Runs the file as the module `__lane__`, so that its own name shadows nothing."""
    with open(path, "rb") as f:
        source = f.read()
    module = types.ModuleType("__lane__")
    module.__file__ = path
    sys.modules["__lane__"] = module
    exec(compile(source, path, "exec", dont_inherit=True), module.__dict__)
    main = getattr(module, "main", None)
    if not callable(main):
        raise lanefactory.LaneError("the lane has no `def main(lane)`")
    return main


def place(error, folder):
    """File and line of the innermost frame in the script's folder; of the text for a syntax error."""
    if isinstance(error, SyntaxError) and error.filename:
        name = lanefactory.in_folder(error.filename, folder)
        if name is not None:
            return name, error.lineno
    found = (None, None)
    for frame, line in traceback.walk_tb(error.__traceback__):
        name = lanefactory.in_folder(frame.f_code.co_filename, folder)
        if name is not None:
            found = (name, line)
    return found


def text_of(error):
    try:
        text = str(error)
    except Exception:
        text = "(no message)"
    return clean(text)


def clean(text):
    return text[-TEXT_MAX:].encode("utf-8", "replace").decode("utf-8")


def report(error, folder):
    file, line = place(error, folder)
    if isinstance(error, lanefactory.Failed):
        return {"failed": text_of(error), "file": file, "line": line}
    trace = "".join(traceback.format_exception(type(error), error, error.__traceback__))
    return {"error": {"type": type(error).__name__, "message": text_of(error), "file": file, "line": line,
                      "traceback": clean(trace)}}


def main():
    global guarding
    path = sys.argv[1]
    folder = os.path.dirname(path)
    pipe = Pipe()
    init = pipe.receive()
    if init is None:
        return
    pipe.send({"hello": lanefactory.API, "python": "%d.%d.%d" % sys.version_info[:3]})
    sys.path.append(folder)
    sys.addaudithook(guard)
    try:
        guarding = True
        load(path)(lanefactory.Lane(init, pipe.exchange, folder))
        last = {"returned": True}
    except lanefactory.Stopped:
        last = None
    except BaseException as error:
        guarding = False
        last = report(error, folder)
    guarding = False
    if last is not None:
        pipe.send(last)


if __name__ == "__main__":
    main()
