"""Call the Teardown MCP server from a script: one server process, any number of tool calls.

    python tools/mcp_call.py ping '{}' run_lua '{"code":"GetVersion()"}'
    python tools/mcp_call.py --out result.json run_lua '{"code":"return dofile(\"C:/x.lua\")"}'

Arguments come in pairs: tool name, JSON arguments. Prints each result; with --out, writes the
list of results (text parsed as JSON where possible) to a file instead, and each image (screenshot)
to <out>.<call index>.<n>.jpg.

As a module: `call([(tool, args), ...])`. Several sessions share the PC (server/src/broker.rs): a call belongs to the
Claude session above this process, and so does the test it starts. A script that starts a test of its own says
`own_session("name")` first: then it has its own place in line, its own command files and logs, can run next to
other scripts of the same session, and its test ends with it. `my_test()` tells the test's processes and logs.
"""
import base64
import contextlib
import json
import os
import subprocess
import sys

EXE = os.path.join(os.path.dirname(__file__), "..", "server", "target", "release", "teardown-mcp.exe" if os.name == "nt" else "teardown-mcp")


def own_session(name):
    """From now on this process is a session of its own to the server."""
    os.environ["TEARDOWN_MCP_SESSION"] = f"{name}-{os.getpid()}@{os.getpid()}"


def my_test():
    """This session's running test: test_queue's entry (host_pid, client_pids, slot, host_addr, ...) with `logs`,
    the paths of its log files by their plain names (log_0.txt, log_1.txt, log_d1.txt, log_dedicated_host.txt).
    None when there is none."""
    status = call([("test_queue", {})])[0]["data"] or {}
    t = next((t for t in status.get("tests", []) if t["mine"] and not t.get("program")), None)
    if t:
        folder = os.path.join(os.environ.get("LOCALAPPDATA", ""), "Teardown")
        names = ["log_dedicated_host.txt"] + [f"log_{k}.txt" for k in range(5)] + [f"log_d{k}.txt" for k in range(1, 5)]
        first = "log_" if t["slot"] == 1 else f"log_s{t['slot']}_"
        t["logs"] = {n: os.path.join(folder, first + n[len("log_"):]) for n in names}
    return t


def call(calls, exe=None, env=None):
    """calls: list of (tool, args dict). Returns list of dicts {ok, text, data}. `exe`: another server than `EXE`, the
    one built in this checkout; a script in a checkout without one can set `mcp_call.EXE` for all calls."""
    lines = [json.dumps({"jsonrpc": "2.0", "id": 0, "method": "initialize",
                         "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                                    "clientInfo": {"name": "mcp_call", "version": "0"}}})]
    for i, (tool, args) in enumerate(calls, 1):
        lines.append(json.dumps({"jsonrpc": "2.0", "id": i, "method": "tools/call",
                                 "params": {"name": tool, "arguments": args}}))
    e = dict(os.environ)
    e.update(env or {})
    p = subprocess.run([exe or EXE], input="\n".join(lines) + "\n", capture_output=True, text=True,
                       encoding="utf-8", env=e)
    out = []
    for line in p.stdout.splitlines():
        if not line.strip():
            continue
        msg = json.loads(line)
        if msg.get("id") in (0, None):
            continue
        res = msg.get("result", {})
        text = "\n".join(c.get("text", "") for c in res.get("content", []) if c.get("type") == "text")
        try:
            data = json.loads(text)
        except ValueError:
            data = None
        images = [c["data"] for c in res.get("content", []) if c.get("type") == "image"]
        out.append({"ok": not res.get("isError", False), "text": text, "data": data, "images": images})
    return out


@contextlib.contextmanager
def blocked_input(what, secs=300, queue_secs=600, front=None):
    """The user's own keyboard and mouse are blocked while this runs (block_input), for `secs` at most and never
    longer than this process lives. `what`: what is tested, for the notice on their screen. For a test that plays by
    a gamepad or needs its own window in front (`front`: the process whose window it is); send_input and aim work in
    it. The user can end it with Ctrl+Alt+Del. Gives the server's answer, which says whether that window came."""
    args = {"pid": os.getpid(), "what": what, "secs": secs, "queue_secs": queue_secs, "front": front}
    r = call([("block_input", args)])[0]
    if not r["ok"]:
        raise RuntimeError(r["text"])
    try:
        yield r["text"]
    finally:
        call([("block_input", {"done": True})])


def main():
    argv = sys.argv[1:]
    out_path = None
    if argv[:1] == ["--out"]:
        out_path, argv = argv[1], argv[2:]
    calls = [(argv[i], json.loads(argv[i + 1])) for i in range(0, len(argv), 2)]
    results = call(calls)
    if out_path:
        # Images (screenshot) go to files next to the results: <out>.<call>.<n>.jpg
        for k, r in enumerate(results):
            paths = []
            for n, b64 in enumerate(r.pop("images")):
                path = f"{out_path}.{k}.{n}.jpg"
                with open(path, "wb") as f:
                    f.write(base64.b64decode(b64))
                paths.append(path)
            r["image_files"] = paths
        with open(out_path, "w", encoding="utf-8") as f:
            json.dump(results, f, indent=1)
        print(f"{len(results)} results -> {out_path}; ok: {[r['ok'] for r in results]}")
    else:
        for r in results:
            print("ok" if r["ok"] else "ERROR", r["text"])


if __name__ == "__main__":
    main()
