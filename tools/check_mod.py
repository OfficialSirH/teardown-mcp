r"""Check a Teardown mod's scripts without the game: server / client mistakes, multiplayer traps,
undefined functions, registry keys that never reach joined clients, and a few level XML traps.

    python tools/check_mod.py "C:/path/to/mod"                 # errors and warnings
    python tools/check_mod.py <mod> --info                     # also cost hints
    python tools/check_mod.py <mod> --only wrong-side,host-player
    python tools/check_mod.py <mod> --file weapons/guns/AK74.lua   # one entry script (path in the mod)
    python tools/check_mod.py <mod> --json out.json
    python tools/check_mod.py <mod> --run [--joiners 2 --seconds 3]   # also run each script in the mock
    python tools/check_mod.py --list                           # what each check means

How it works: every file whose first line is `#version 2` is an entry script. It is parsed together
with its #include chain, and code is followed from each callback (server.tick, client.draw, targets
of ServerCall / ClientCall, ...) through the functions it calls. A finding names that path.
`if server then` / `if client then` blocks count for that half only. It is static: it does not know
which branches run, values in tables, or functions called by a computed name.

A line can opt out:  -- check: ignore            or  -- check: ignore host-player, wrong-side

--run executes each script in the mock engine (tools/mock/teardown_mock.lua; needs a Lua 5.1
interpreter, see tools/mock/README.md) and adds what went wrong there.

Facts behind the checks: skill/teardown-modding/references/quirks.md.
"""
import argparse, fnmatch, json, os, re, subprocess, sys
import xml.etree.ElementTree as ET

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)  # -I leaves the script dir off sys.path
import luaparse

sys.setrecursionlimit(20000)
DEFAULT_GAME = os.environ.get("TEARDOWN_DIR", r"C:\Program Files (x86)\Steam\steamapps\common\Teardown")

# code: (severity, what it means)
CHECKS = {
    "syntax": ("error", "The file does not parse as Lua 5.1; the script will not load."),
    "missing-include": ("error", "The #include target was not found (entry script's folder, then the including file's, "
                                 "then the game's data folder). It keeps the whole script from loading, even when the "
                                 "line is inside a comment."),
    "wrong-side": ("error", "A server-only function reached from client code, or the reverse. The engine does not raise "
                            "an error: it stops that half of the script until the level reloads."),
    "wrong-side-flag": ("warning", "A wrong-side call behind a flag whose name tells one machine from another (doWorld, "
                                   "isLocal, ...): fine as long as the flag is only set on the right side."),
    "cross-half": ("error", "Server code calls client.x directly (or the reverse). The other half's table does not "
                            "exist there; use ClientCall / ServerCall."),
    "ui-outside-draw": ("error", "A Ui* function reached from code other than client.draw. They are nil there."),
    "internal-function": ("error", "Mods cannot use this function (it raises, or does not exist in the game)."),
    "toplevel-api": ("error", "An engine function called while the file loads; only registry reads, parameters, GetTime and "
                              "vector math work there."),
    "undefined-call": ("error", "A function is called that nothing in the script, its includes or the API defines."),
    "call-name": ("error", "The function named in ServerCall / ClientCall must be 'server.x' / 'client.x'."),
    "call-variable": ("warning", "ServerCall / ClientCall with a computed function name; the engine asks for a string "
                                 "literal."),
    "call-missing": ("error", "ServerCall / ClientCall names a function that the script does not define."),
    "clientcall-in-init": ("error", "The engine refuses ClientCall in init."),
    "constrain-in-tick": ("warning", "Constrain* from server.tick waits for the frame's first physics step; a body any "
                                     "script deletes before it (in tick or update) leaves the server half holding a "
                                     "request on freed memory, which crashed the game. Call it from server.update."),
    "find-all-empty": ("error", "FindEntities with no tag, global true and no type always returns an empty list "
                                "(measured, 2.3.0). Pass a tag, or call it once per type name (\"body\", \"shape\", ...)."),
    "delete-self": ("error", "A script deleting its own entity inside its own callback crashes the game."),
    "callback-nil": ("warning", "A callback set to nil at run time floods the log; assign GetTime to switch it off."),
    "callback-late": ("warning", "A callback that does not exist when the script loads is never called."),
    "v1-callback": ("warning", "init / tick / update / draw as plain globals are never called in a #version 2 script."),
    "no-version": ("warning", "A level script without '#version 2' is switched off in multiplayer."),
    "host-player": ("warning", "A player function without a player id in server code means the host; other players are "
                               "ignored."),
    "local-player-on-server": ("warning", "GetLocalPlayer / IsPlayerLocal in server code is the host."),
    "shared-write-client": ("warning", "Client code writes to shared; the value stays on that client."),
    "unsynced-key": ("warning", "Server code writes this registry key without the sync flag, client code reads it: "
                                "joined clients never get it."),
    "redefined": ("warning", "The same function is defined twice in one file; the later one wins silently."),
    "missing-script": ("warning", "XML names a MOD/ script that does not exist."),
    "missing-file": ("info", "XML names a MOD/ file that does not exist (the prefab may be unused)."),
    "xml-other-mod": ("warning", "Level and prefab XML cannot use another mod's files by id (Spawn from Lua can)."),
    "xml-scaled-dynamic": ("info", "A scaled <vox> in a dynamic body: it has no collision and no mass."),
    "xml-water-order": ("warning", "Polygon water with this vertex order is invisible; reverse the vertices."),
    "client-key": ("info", "Client code writes this key, server code reads it: only the host's own client reaches the "
                           "server this way (fine for host-only commands)."),
    "shared-replace": ("info", "A shared table replaced from per-frame server code; write changed fields in place."),
    "per-tick-effect": ("info", "A replicated call made unconditionally every frame by the server: it goes to every "
                                "client each time."),
    "xml-scaled": ("info", "A scaled <vox> has no collision: scenery only."),
}

STD = set("""assert collectgarbage dofile error getfenv getmetatable ipairs load loadfile loadstring next pairs pcall
print rawequal rawget rawset select setfenv setmetatable tonumber tostring type unpack xpcall newproxy coroutine
string table math _G _VERSION server client shared""".split())
PLAYER_LUA = {"Players", "PlayersAdded", "PlayersRemoved"}
SERVER_CB = {"init", "tick", "update", "postUpdate", "destroy", "handleCommand"}
CLIENT_CB = SERVER_CB | {"render", "draw"}
EFFECTS = {"SpawnParticle", "PointLight", "DrawLine", "PlaySound", "PlayLoop", "DrawSprite", "SetBodyTransform",
           "ClientCall", "SetShapeLocalTransform", "SetEnvironmentProperty", "SetPostProcessingProperty"}
REG = re.compile(r"^(Get|Set)(Int|Float|Bool|String|Color)$")
# Registry roots the game itself owns, or that are per machine by design.
REG_SKIP = re.compile(r"^(game|options|savegame|hud|mods|spawn|promo|characters|loading|steam|dev)\b")


def load_api():
    api = {}
    with open(os.path.join(HERE, "mock", "api.tsv"), encoding="utf-8") as f:
        for line in f:
            if line.startswith("#"):
                continue
            name, side, params, player, ret, load = line.rstrip("\n").split("\t")
            api[name] = {"side": side, "params": params.split(",") if params else [], "player": int(player),
                         "load": bool(load)}
    return api


API = load_api()


# ---------------------------------------------------------------- facts of one file

class Fn:
    """One function body (or a file's top level) and what it does."""
    __slots__ = ("key", "name", "file", "line", "parent", "params", "calls", "refs", "shared_writes", "callback_sets",
                 "regs", "is_top", "anonymous", "plain")

    def __init__(self, key, name, file, line, parent, params=(), is_top=False, anonymous=False):
        self.key, self.name, self.file, self.line, self.parent = key, name, file, line, parent
        self.params, self.is_top, self.anonymous = params, is_top, anonymous
        self.plain = False      # an unconditional definition at the file's top level
        self.calls, self.refs, self.shared_writes, self.callback_sets, self.regs = [], [], [], [], []


class Call:
    __slots__ = ("path", "method", "line", "args", "guard", "cond", "tested", "flags", "needs")

    def __init__(self, path, method, line, args, guard, cond, tested, flags, needs):
        self.path, self.method, self.line, self.args = path, method, line, args
        self.guard, self.cond, self.tested, self.flags, self.needs = guard, cond, tested, flags, needs


class FileFacts:
    def __init__(self, path, rel):
        self.path, self.rel = path, rel
        self.functions = []        # Fn
        self.defs = {}             # path -> [Fn]  (globals, dotted names, local paths "@...")
        self.def_lines = {}        # global function name -> [line] of plain top-level definitions
        self.assigned = set()      # global names assigned anywhere
        self.truthy = set()        # global names given a value other than nil, false or themselves
        self.alias = []            # (target path, source path)
        self.includes = []         # (line, text)
        self.version2 = False
        self.dynamic = False       # uses loadstring / setfenv / metatables on _G
        self.error = None
        self.ignore = {}           # line -> set of codes or {"*"}
        self.top = None


class Walker:
    def __init__(self, facts, tree):
        self.f = facts
        self.uid = 0
        self.scopes = [{}]
        self.guard = None
        self.cond = 0
        self.tested = []
        self.flags = []         # `if doWorld then`: flags whose name tells one machine from another
        self.needs = []         # globals that must be set for this code to run
        top = Fn(f"{facts.rel}#top", None, facts.rel, 1, None, is_top=True)
        facts.top = top
        facts.functions.append(top)
        self.fn = top
        self.block(tree, new_scope=False)

    # scopes
    def declare(self, name):
        self.uid += 1
        p = f"@{self.f.rel}:{self.uid}:{name}"
        self.scopes[-1][name] = p
        return p

    def global_names(self, names):
        return [n for n in names if not self.lookup(n)]

    def lookup(self, name):
        for s in reversed(self.scopes):
            if name in s:
                return s[name]
        return None

    def path(self, e):
        """A dotted path for a name or constant index, or None."""
        if e.kind == "Name":
            return self.lookup(e.id) or e.id
        if e.kind == "Paren":
            return self.path(e.e)
        if e.kind == "Index":
            base = self.path(e.obj)
            if base is None or e.key.kind != "String":
                return None
            if base == "_G":
                return e.key.value
            return base + "." + e.key.value
        return None

    # statements
    def block(self, b, new_scope=True):
        if new_scope:
            self.scopes.append({})
        extra, nf, nn = 0, len(self.flags), len(self.needs)
        for s in b.body:
            self.stmt(s)
            if s.kind == "If" and s.orelse is None and any(has_exit(c[1]) for c in s.clauses):
                self.cond += 1      # code after `if x then return end` runs only sometimes
                extra += 1
                if len(s.clauses) == 1:
                    self.flags.extend(side_flags(s.clauses[0][0]))
                    self.needs.extend(self.global_names(needed(s.clauses[0][0], False)))
        self.cond -= extra
        del self.flags[nf:], self.needs[nn:]
        if new_scope:
            self.scopes.pop()

    def stmt(self, s):
        k = s.kind
        if k == "Local":
            for i, v in enumerate(s.values):
                if v.kind in ("Func", "Table"):
                    continue
                self.expr(v)
            paths = []
            for n in s.names:
                paths.append(None)
            # `local f = function` does not see itself, a table's functions may use the local
            pend = [(i, v) for i, v in enumerate(s.values) if v.kind in ("Func", "Table")]
            for i, n in enumerate(s.names):
                paths[i] = self.declare(n)
            for i, v in pend:
                self.define(paths[i] if i < len(paths) else None, v)
            for i, v in enumerate(s.values):
                if i < len(paths) and v.kind in ("Name", "Index"):
                    src = self.path(v)
                    if src:
                        self.f.alias.append((paths[i], src))
        elif k == "Assign":
            for v in s.values:
                if v.kind not in ("Func", "Table"):
                    self.expr(v)
            for i, t in enumerate(s.targets):
                p = self.path(t)
                v = s.values[i] if i < len(s.values) else None
                self.target(t, p, v, s.line)
                if v is not None and v.kind in ("Func", "Table"):
                    self.define(p, v)
                elif v is not None and p:
                    src = self.path(v) if v.kind in ("Name", "Index") else None
                    if src:
                        self.f.alias.append((p, src))
            for v in s.values[len(s.targets):]:
                if v.kind in ("Func", "Table"):
                    self.expr(v)
        elif k == "CallStat":
            self.expr(s.call)
        elif k == "Do":
            self.block(s.block)
        elif k == "While":
            self.expr(s.cond)
            self.block(s.block)
        elif k == "Repeat":
            self.block(s.block)
            self.expr(s.cond)
        elif k == "If":
            rest = None
            for cond, b in s.clauses:
                self.expr(cond)
                if never(cond):
                    continue
                g = side_guard(cond)
                old, oldt = self.guard, len(self.tested)
                nf, nn = len(self.flags), len(self.needs)
                self.flags.extend(side_flags(cond))
                self.needs.extend(self.global_names(needed(cond, True)))
                if g:
                    self.guard = g
                    rest = "client" if g == "server" else "server"
                self.tested.extend(tested_names(cond))
                self.cond += 0 if g else 1
                self.block(b)
                self.cond -= 0 if g else 1
                self.guard = old
                del self.tested[oldt:], self.flags[nf:], self.needs[nn:]
            if s.orelse is not None:
                old, nf = self.guard, len(self.flags)
                if rest and len(s.clauses) == 1:
                    self.guard = rest
                for cond, _ in s.clauses:
                    self.flags.extend(side_flags(cond))
                self.cond += 1
                self.block(s.orelse)
                self.cond -= 1
                self.guard = old
                del self.flags[nf:]
        elif k == "ForNum":
            for v in s.values:
                self.expr(v)
            self.scopes.append({})
            self.declare(s.var)
            self.block(s.block)
            self.scopes.pop()
        elif k == "ForIn":
            for v in s.values:
                self.expr(v)
            self.scopes.append({})
            for n in s.names:
                self.declare(n)
            self.block(s.block)
            self.scopes.pop()
        elif k == "Function":
            p = self.path(s.target)
            self.target(s.target, p, s.func, s.line, is_function=True)
            self.define(p, s.func)
        elif k == "LocalFunction":
            p = self.declare(s.name)
            self.define(p, s.func)
        elif k == "Return":
            for v in s.values:
                self.expr(v)

    def target(self, t, p, v, line, is_function=False):
        """An assignment to t (path p)."""
        if t.kind == "Index":
            self.expr(t.obj)
            self.expr(t.key)
        if p is None:
            root = t
            while root.kind == "Index":
                root = root.obj
            if root.kind == "Name" and root.id == "shared" and not self.lookup("shared"):
                self.fn.shared_writes.append((line, "shared[...]", v, self.guard, self.cond))
            return
        if not p.startswith("@"):
            if "." not in p:
                self.f.assigned.add(p)
                if not (v is not None and (v.kind in ("Nil", "False") or v.kind == "Name" and v.id == p)):
                    self.f.truthy.add(p)
                if is_function and self.fn.is_top and not self.cond:
                    self.f.def_lines.setdefault(p, []).append(line)
            elif is_function and self.fn.is_top and not self.cond:
                self.f.def_lines.setdefault(p, []).append(line)
        if p == "shared" or p.startswith("shared."):
            self.fn.shared_writes.append((line, p, v, self.guard, self.cond))
        m = re.match(r"(server|client)\.(\w+)$", p)
        if m and m[2] in (SERVER_CB if m[1] == "server" else CLIENT_CB):
            self.fn.callback_sets.append((line, p, v, self.cond))

    def define(self, p, v):
        """A function or table constructor stored under path p."""
        if v.kind == "Func":
            self.func(v, p)
        else:
            for key, item in v.items:
                sub = None
                if key is not None:
                    if key.kind == "String" and p:
                        sub = p + "." + key.value
                    else:
                        self.expr(key)
                if item.kind in ("Func", "Table") and (sub or item.kind == "Table"):
                    self.define(sub, item)
                else:
                    self.expr(item)

    def func(self, v, p):
        """Walk a function body. p: its path, or None for an anonymous function."""
        parent = self.fn
        fn = Fn(f"{self.f.rel}#{v.line}:{len(self.f.functions)}", p, self.f.rel, v.line, parent, tuple(v.params),
                anonymous=p is None)
        self.f.functions.append(fn)
        if p:
            fn.plain = parent.is_top and not self.cond
            self.f.defs.setdefault(p, []).append(fn)
        else:
            parent.refs.append((fn.key, v.line, self.guard, self.cond, tuple(self.flags), tuple(self.needs)))
        self.fn = fn
        old = self.guard, self.cond, self.tested, self.flags, self.needs
        self.guard, self.cond, self.tested = None if p else self.guard, 0, list(self.tested)
        self.flags, self.needs = ([], []) if p else (list(self.flags), list(self.needs))
        self.scopes.append({})
        for n in v.params:
            self.declare(n)
        self.block(v.body)
        self.scopes.pop()
        self.guard, self.cond, self.tested, self.flags, self.needs = old
        self.fn = parent
        return fn

    # expressions
    def expr(self, e):
        k = e.kind
        if k in ("Call", "Method"):
            if k == "Method":
                self.expr(e.obj)
                path, method = None, e.name
            else:
                path, method = self.path(e.fn), None
                if path is None:
                    self.expr(e.fn)
                elif e.fn.kind == "Index":
                    self.expr(e.fn.obj) if e.fn.obj.kind not in ("Name", "Index") else None
            c = Call(path, method, e.line, e.args, self.guard, self.cond, frozenset(self.tested),
                     tuple(self.flags), tuple(self.needs))
            self.fn.calls.append(c)
            if path in ("loadstring", "setfenv", "load", "dofile", "loadfile") and not only_reads(path, e.args):
                self.f.dynamic = True
            if path == "setmetatable" and e.args and e.args[0].kind == "Name" and e.args[0].id in (
                    "_G", "server", "client"):
                self.f.dynamic = True
            if path and REG.match(path) or path in ("HasKey", "ClearKey"):
                key = key_of(e.args[0]) if e.args else None
                if key:
                    self.fn.regs.append((path, key, e))
            if path in ("table.insert", "table.remove", "table.sort") and e.args:
                p0 = self.path(e.args[0])
                if p0 and (p0 == "shared" or p0.startswith("shared.")):
                    self.fn.shared_writes.append((e.line, p0, None, self.guard, self.cond))
            for a in e.args:
                self.expr(a)
        elif k == "Func":
            self.func(e, None)
        elif k in ("Name", "Index"):
            p = self.path(e)
            if p:
                self.fn.refs.append((p, e.line, self.guard, self.cond, tuple(self.flags), tuple(self.needs)))
            else:
                self.expr(e.obj)
                self.expr(e.key)
        elif k == "Bin":
            self.expr(e.a)
            if e.op == "and" and never(e.a):
                return
            if e.op in ("and", "or"):
                n, nf = len(self.tested), len(self.flags)
                self.tested.extend(tested_names(e.a))
                self.flags.extend(side_flags(e.a))      # local Hole = doWorld and MakeHole or nothing
                self.cond += 1
                self.expr(e.b)
                self.cond -= 1
                del self.tested[n:], self.flags[nf:]
            else:
                self.expr(e.b)
        elif k == "Un":
            self.expr(e.a)
        elif k == "Paren":
            self.expr(e.e)
        elif k == "Table":
            self.define(None, e)


def only_reads(path, args):
    """loadstring("return " .. text), setfenv(f, {}): reading a value, sets no globals."""
    if path == "setfenv":
        return len(args) > 1 and args[1].kind == "Table"
    e = args[0] if args else None
    while e is not None and e.kind == "Bin" and e.op == "..":
        e = e.a
    return path in ("loadstring", "load") and e is not None and e.kind == "String" and e.value.startswith("return ")


def has_exit(block):
    return any(s.kind in ("Return", "Break") for s in block.body)


def never(cond):
    """`if false then`, `if x and false then`: switched off by hand."""
    if cond.kind == "Paren":
        return never(cond.e)
    return cond.kind in ("False", "Nil") or (cond.kind == "Bin" and cond.op == "and" and
                                             (never(cond.a) or never(cond.b)))


SIDE_FLAG = re.compile(r"world|server|client|host|local|remote|authorit|owner|owned|mine$|visual|fx$|effects?$", re.I)


def side_flags(cond):
    """Names in a condition that sound like "this machine does the world part": doWorld, isLocal, e.remote.
    Such a call is fine as long as the flag is only set on the right side, which is not worked out here."""
    k = cond.kind
    if k == "Paren":
        return side_flags(cond.e)
    if k == "Un":
        return side_flags(cond.a) if cond.op == "not" else []
    if k == "Bin" and cond.op in ("and", "or"):
        return side_flags(cond.a) + side_flags(cond.b)
    if k == "Bin" and cond.op in ("==", "~=") and cond.b.kind in ("True", "False", "Nil"):
        return side_flags(cond.a)
    name = cond.id if k == "Name" else cond.key.value if k == "Index" and cond.key.kind == "String" else None
    return [name] if name and name not in ("server", "client") and SIDE_FLAG.search(str(name)) else []


def needed(cond, want):
    """Plain names that must be true (want) or make the condition false (not want) for the code to run."""
    k = cond.kind
    if k == "Paren":
        return needed(cond.e, want)
    if k == "Name":
        return [cond.id] if want else []
    if k == "Un" and cond.op == "not":
        return needed(cond.a, not want)
    if k == "Bin" and cond.op == ("and" if want else "or"):
        return needed(cond.a, want) + needed(cond.b, want)
    return []


def side_guard(cond):
    """'server' / 'client' if the condition is a test for that half's table."""
    if cond.kind == "Paren":
        return side_guard(cond.e)
    if cond.kind == "Name" and cond.id in ("server", "client"):
        return cond.id
    if cond.kind == "Name":         # if isServer then ... (a flag passed around, as in the game's laser.lua)
        m = re.match(r"(?:is|on)_?(server|client)(?:side)?$", cond.id, re.I)
        if m:
            return m[1].lower()
    if cond.kind == "Un" and cond.op == "not":
        g = side_guard(cond.a)
        return {"server": "client", "client": "server"}.get(g)
    if cond.kind == "Bin" and cond.op in ("~=", "==") and cond.b.kind == "Nil" and cond.a.kind == "Name":
        if cond.a.id in ("server", "client"):
            return cond.a.id if cond.op == "~=" else {"server": "client", "client": "server"}[cond.a.id]
    if cond.kind == "Bin" and cond.op == "and":
        return side_guard(cond.a) or side_guard(cond.b)
    return None


def tested_names(e):
    """Global names a condition looks at (so `if Foo then Foo() end` is no undefined call)."""
    out = []
    stack = [e]
    while stack:
        x = stack.pop()
        if x is None:
            continue
        if x.kind == "Name":
            out.append(x.id)
        for f in ("a", "b", "e", "obj", "key", "fn"):
            v = x.__dict__.get(f)
            if isinstance(v, luaparse.Node):
                stack.append(v)
        for v in x.__dict__.get("args", ()):
            stack.append(v)
    return out


def key_of(e):
    """A registry key: ('=', key) for a literal, ('^', prefix) for a string + something."""
    if e.kind == "String":
        return ("=", e.value.lower())
    if e.kind == "Paren":
        return key_of(e.e)
    if e.kind == "Bin" and e.op == "..":
        left = key_of(e.a)
        if left is None:
            return None
        if left[0] == "=" and e.b.kind == "String":
            return ("=", left[1] + e.b.value.lower())
        return ("^", left[1])
    return None


# ---------------------------------------------------------------- the mod

class Checker:
    def __init__(self, root, game, exclude=()):
        self.root, self.game, self.exclude = os.path.abspath(root), game, exclude
        self.cache = {}
        self.findings = {}      # (code, file, line, message) -> {"chain", "scripts"}
        self.missing = {}       # (reference, element) -> [(file, line)]
        self.reg_sites = {}     # (file, line, call, key) -> {"sides", "node"}
        self.info = read_info(self.root)
        self.linked = linked_folder(self.root)
        self.entries = []

    def bases(self, folder):
        """The folder, and the same folder as Teardown sees it (mods are often junctions in its mods folder)."""
        out = [folder]
        if self.linked:
            out.append(os.path.join(self.linked, os.path.relpath(folder, self.root)))
        return out

    def rel(self, path):
        return os.path.relpath(path, self.root).replace("\\", "/")

    def report(self, code, file, line, message, chain=None, script=None):
        facts = self.cache.get(file)
        if facts:
            ig = facts.ignore.get(line)
            if ig and ("*" in ig or code in ig):
                return
        f = self.findings.setdefault((code, file, line, message), {"chain": chain, "scripts": set()})
        if script:
            f["scripts"].add(script)
        if chain and (f["chain"] is None or len(chain) < len(f["chain"])):
            f["chain"] = chain

    def facts(self, path, rel):
        if rel in self.cache:
            return self.cache[rel]
        f = FileFacts(path, rel)
        self.cache[rel] = f
        try:
            src = open(path, encoding="utf-8", errors="replace").read().replace("\r\n", "\n")
        except OSError as e:
            f.error = (1, str(e))
            return f
        src = src.lstrip("\ufeff")
        src_lines = src.split("\n")
        for line, text in luaparse.directives(src):
            m = re.match(r'#include\s*(?:"([^"\n]+)"|(\S+\.lua)\s*$)', text)
            if m:
                f.includes.append((line, m[1] or m[2], not src_lines[line - 1].startswith("#")))
            if re.match(r"#\s*version\s+2", text):
                f.version2 = True
        try:
            tree = luaparse.parse(src, rel)
        except luaparse.LuaSyntaxError as e:
            f.error = (e.line, e.message)
            return f
        for line, text in tree.comments.items():
            m = re.search(r"check:\s*ignore\b([^\n]*)", text)
            if m:
                f.ignore[line] = set(re.findall(r"[a-z][a-z0-9-]+", m[1])) or {"*"}
        Walker(f, tree)
        return f

    # -- the files of one entry script
    def load_set(self, entry):
        order, seen, texts = [], set(), []
        base = os.path.dirname(os.path.join(self.root, entry))

        def visit(path, rel, own):
            if rel in seen:
                return
            seen.add(rel)
            f = self.facts(path, rel)
            for line, inc, indented in f.includes:
                # measured: the entry script's folder, the including file's folder, the game's data folder
                p = next((q for b in self.bases(base) + self.bases(os.path.dirname(path))
                          for q in [os.path.normpath(os.path.join(b, inc))] if os.path.isfile(q)), None)
                if p:
                    visit(p, self.rel(p), not self.rel(p).startswith(".."))
                    continue
                g = os.path.normpath(os.path.join(self.game, "data", inc))
                if os.path.isfile(g):
                    visit(g, "data:" + inc, False)
                    continue
                if not os.path.isdir(os.path.join(self.game, "data")) and inc.startswith("script/"):
                    continue
                if own and not indented:
                    # the game's scripts name their neighbours bare ("common.lua"); a copy in a mod cannot
                    near = next((d + "/" + inc for d in ("script", "script/include", "ui")
                                 if os.path.isfile(os.path.join(self.game, "data", d, inc))), None)
                    hint = f" (the game has it as \"{near}\": write that path)" if near else ""
                    self.report("missing-include", rel, line, f'#include "{inc}" not found{hint}', script=entry)
            order.append(f)

        visit(os.path.join(self.root, entry), entry, True)
        return order

    # -- one entry script
    def check_entry(self, entry):
        files = self.load_set(entry)
        mine = {f.rel for f in files if not f.rel.startswith(("data:", ".."))}
        for f in files:
            if f.error and f.rel in mine:
                self.report("syntax", f.rel, f.error[0], f.error[1], script=entry)
        defs, alias, assigned = {}, {}, set()
        by_key, methods = {}, {}
        dynamic = any(f.dynamic for f in files)
        truthy = set()
        for f in files:
            assigned |= f.assigned
            truthy |= f.truthy
            for p, fns in f.defs.items():
                defs.setdefault(p, []).extend(fns)
        # files are in load order: a plain definition replaces the ones before it (an include that overrides
        # another's function), unless something keeps the earlier one by reading it as a value
        kept = {r[0] for f in files for fn in f.functions for r in fn.refs}
        gone = set()
        for p, fns in defs.items():
            last = max((i for i, fn in enumerate(fns) if fn.plain), default=0)
            if last and not p.startswith("@") and p not in kept:
                gone.update(fn.key for fn in fns[:last])
                defs[p] = fns[last:]
        for f in files:
            for t, s in f.alias:
                alias.setdefault(t, set()).add(s)
            for fn in f.functions:
                by_key[fn.key] = fn
                if fn.name and "." in fn.name and fn.key not in gone:
                    methods.setdefault(fn.name.rsplit(".", 1)[1], []).append(fn)

        def resolve(p, depth=0):
            if p is None or depth > 6:
                return []
            if p in by_key:
                return [by_key[p]]
            out = list(defs.get(p, ()))
            for s in alias.get(p, ()):
                if s != p:
                    out = out + resolve(s, depth + 1)
            if not out and "." in p:        # M.f where M = other table
                head, _, tail = p.rpartition(".")
                for s in alias.get(head, ()):
                    out = out + resolve(s + "." + tail, depth + 1)
            return out

        def dead(needs):
            """Code behind a global that nothing in the script ever sets."""
            return not dynamic and any(n not in truthy and n not in defs and n not in API and n not in STD
                                       and n not in ("server", "client", "shared") for n in needs)

        # edges: fn -> [(callee, line, guard, cond, only passed as a value, flags)]
        edges = {}
        for f in files:
            for fn in f.functions:
                es = edges.setdefault(fn.key, [])
                for c in fn.calls:
                    if dead(c.needs):
                        continue
                    targets = resolve(c.path) if c.path else [
                        m for m in methods.get(c.method, ()) if len(methods[c.method]) <= 3]
                    for t in targets:
                        es.append((t, c.line, c.guard, c.cond, False, c.flags))
                for p, line, guard, cond, flags, needs in fn.refs:
                    if dead(needs):
                        continue
                    for t in resolve(p):
                        if t.name is None or t.name.split(".")[0] not in ("server", "client"):
                            es.append((t, line, guard, cond, True, flags))

        # roots
        called, targets_of, direct, unknown = set(), {"server": set(), "client": set()}, set(), []
        for f in files:
            for fn in f.functions:
                for c in fn.calls:
                    if c.path and re.match(r"(server|client)\.", c.path):
                        direct.add(c.path)
                    if c.path in ("ServerCall", "ClientCall"):
                        i = 0 if c.path == "ServerCall" else 1
                        want = "server" if c.path == "ServerCall" else "client"
                        a = c.args[i] if len(c.args) > i else None
                        if a is not None and a.kind == "String":
                            targets_of[want].add(a.value)
                            if f.rel in mine:
                                if not a.value.startswith(want + "."):
                                    self.report("call-name", f.rel, c.line,
                                                f'{c.path}: "{a.value}" should be "{want}.<name>"', script=entry)
                                elif not resolve(a.value) and not dynamic and a.value not in alias:
                                    unknown.append((f, fn, c, a.value))
                        elif f.rel in mine and c.path not in assigned:
                            what = "no name" if a is None else "the name is not a string literal"
                            self.report("call-variable", f.rel, c.line, f"{c.path}: {what}", script=entry)
        roots = {"server": [], "client": []}
        for p, fns in defs.items():
            m = re.match(r"(server|client)\.(\w+)$", p)
            if not m:
                continue
            cb = m[2] in (SERVER_CB if m[1] == "server" else CLIENT_CB)
            if cb or p in targets_of[m[1]] or p not in direct:
                roots[m[1]].extend((fn, p) for fn in fns)
        for t in list(alias):
            m = re.match(r"(server|client)\.(\w+)$", t)
            if m:
                roots[m[1]].extend((fn, t) for fn in resolve(t))

        def reach(starts, side, uncond=False, values=True, flagged=True):
            seen, queue = {}, []
            for fn, label in starts:
                if fn.key not in seen:
                    seen[fn.key] = (None, label, 0)
                    queue.append(fn)
            while queue:
                fn = queue.pop(0)
                for t, line, guard, cond, value, flags in edges.get(fn.key, ()):
                    if t.key in seen or (guard and guard != side) or (uncond and cond) or (value and not values):
                        continue
                    if flags and not flagged:
                        continue
                    if t.name and re.match(r"(server|client)\.\w+$", t.name) and t.name.split(".")[0] != side:
                        continue
                    seen[t.key] = (fn.key, label_of(t) + (f" (if {flags[-1]})" if flags else ""), line)
                    queue.append(t)
            return seen

        def label_of(fn):
            n = fn.name
            if n is None:
                return f"function@{fn.line}"
            return n.split(":", 2)[-1] if n.startswith("@") else n

        def chain(seen, key):
            out = []
            while key is not None:
                parent, label, _ = seen[key]
                out.append(label)
                key = parent
            return out[::-1]

        def wrong_side(R, c, fn, seen, sure):
            what = f"{c.path} is {API[c.path]['side']}-only"
            if fn.key in sure and not c.flags:
                R("wrong-side", c.line, what, sure, fn)
            else:
                R("wrong-side-flag", c.line, what + (f", behind 'if {c.flags[-1]}'" if c.flags else ""), seen, fn)

        srv, cli = reach(roots["server"], "server"), reach(roots["client"], "client")
        # the same without calls behind a flag such as doWorld: what is certain to run there
        srv_sure = reach(roots["server"], "server", flagged=False)
        cli_sure = reach(roots["client"], "client", flagged=False)
        for f, fn, c, name in unknown:          # library code this script never runs may call what it lacks
            if (fn.key in srv or fn.key in cli or fn.is_top) and not dead(c.needs):
                self.report("call-missing", f.rel, c.line, f"{c.path}: the script defines no {name}", script=entry)
        nodraw = reach([r for r in roots["client"] if r[1] != "client.draw"], "client", values=False)
        frame = [r for r in roots["server"] if r[1] in ("server.tick", "server.update", "server.postUpdate")]
        srv_frame = reach(frame, "server")
        srv_frame_u = reach(frame, "server", uncond=True)
        srv_tick = reach([r for r in roots["server"] if r[1] == "server.tick"], "server")
        srv_init = reach([r for r in roots["server"] if r[1] == "server.init"], "server")

        for f in files:
            if f.rel not in mine:
                continue
            R = lambda code, line, msg, seen=None, fn=None: self.report(
                code, f.rel, line, msg, chain(seen, fn.key) if seen else None, entry)
            for p, lines in f.def_lines.items():
                if len(lines) > 1 and not any(r[0] == p for fn in f.functions for r in fn.refs):
                    R("redefined", lines[-1], f"{p} is defined at lines {', '.join(map(str, lines))}")
            for fn in f.functions:
                in_s, in_c = fn.key in srv, fn.key in cli
                for c in fn.calls:
                    p = c.path
                    if dead(c.needs):
                        continue
                    s_ok = in_s and c.guard != "client"
                    c_ok = in_c and c.guard != "server"
                    if p in API and p not in assigned and not resolve(p):
                        side = API[p]["side"]
                        if fn.is_top and f.version2 | any(x.version2 for x in files[-1:]) and not API[p]["load"] and "." not in p \
                                and not c.tested:
                            R("toplevel-api", c.line, f"{p} called while the file loads")
                        if side == "server" and c_ok:
                            wrong_side(R, c, fn, cli, cli_sure)
                        if side == "client" and s_ok:
                            wrong_side(R, c, fn, srv, srv_sure)
                        if side == "draw":
                            if s_ok:
                                R("ui-outside-draw", c.line, f"{p} in server code", srv, fn)
                            elif fn.key in nodraw and c.guard != "server":
                                R("ui-outside-draw", c.line, f"{p} outside client.draw", nodraw, fn)
                        if side in ("internal", "missing") and (s_ok or c_ok) and p not in c.tested:
                            R("internal-function", c.line, f"{p} is {'internal' if side == 'internal' else 'not in the game'}",
                              srv if s_ok else cli, fn)
                        if s_ok and API[p]["player"]:
                            why = bare_player(c.args, API[p]["player"])
                            if why:
                                R("host-player", c.line, f"{p}: {why}", srv, fn)
                        if s_ok and p in ("GetLocalPlayer", "IsPlayerLocal"):
                            R("local-player-on-server", c.line, f"{p} in server code", srv, fn)
                        if p.startswith("Constrain") and fn.key in srv_tick and c.guard != "client":
                            R("constrain-in-tick", c.line, f"{p} from server.tick", srv_tick, fn)
                        if p == "ClientCall" and fn.key in srv_init and not c.cond:
                            R("clientcall-in-init", c.line, "ClientCall from server.init", srv_init, fn)
                        if p == "Delete" and c.args and c.args[0].kind == "Call" and c.args[0].fn.kind == "Name" \
                                and c.args[0].fn.id == "GetScriptId":
                            R("delete-self", c.line, "Delete(GetScriptId())")
                        if p == "FindEntities" and find_all_empty(c.args):
                            R("find-all-empty", c.line, "FindEntities with no tag, global true and no type returns nothing")
                        if p in EFFECTS and fn.key in srv_frame_u and not c.cond and c.guard != "client":
                            R("per-tick-effect", c.line, f"{p} every frame", srv_frame_u, fn)
                    elif p and not p.startswith("@"):
                        m = re.match(r"(server|client)\.\w+", p)
                        if m and s_ok and m[1] == "client" and not in_c:
                            R("cross-half", c.line, f"{p} called in server code", srv, fn)
                        elif m and c_ok and m[1] == "server" and not in_s:
                            R("cross-half", c.line, f"{p} called in client code", cli, fn)
                        head = p.split(".")[0]
                        if "." not in p and (in_s or in_c or fn.is_top) and not dynamic and head not in assigned \
                                and head not in defs and head not in STD \
                                and head not in API and head not in c.tested \
                                and not (head in PLAYER_LUA and any("player.lua" in i for _, i, _ in
                                                                  sum((x.includes for x in files), []))):
                            seen = srv if in_s else cli if in_c else None
                            R("undefined-call", c.line, f"{head} is not defined", seen, fn if seen else None)
                for line, p, v, guard, cond in fn.shared_writes:
                    if in_c and not in_s and guard != "server":
                        R("shared-write-client", line, f"{p} written in client code", cli, fn)
                    if fn.key in srv_frame and guard != "client" and p != "shared" and v is not None and \
                            v.kind in ("Table",) and p.count(".") >= 1:
                        R("shared-replace", line, f"{p} replaced with a new table", srv_frame, fn)
                for line, p, v, cond in fn.callback_sets:
                    if fn.is_top:
                        continue
                    if v is not None and v.kind == "Nil":
                        R("callback-nil", line, f"{p} = nil", srv if in_s else cli if in_c else None, fn)
                    elif not cond and p not in {x[1] for x in top_callbacks(files)}:
                        R("callback-late", line, f"{p} is first set inside a function")
                for call, key, node in fn.regs:
                    site = self.reg_sites.setdefault((f.rel, node.line, call, key), {"sides": set(), "node": node})
                    if in_s:
                        site["sides"].add("server")
                    if in_c:
                        site["sides"].add("client")
        # version 1 callbacks in the entry file
        ef = self.cache[entry]
        for n in ("init", "tick", "update", "draw"):
            if n in ef.def_lines and not any(c.path == n for f in files for fn in f.functions for c in fn.calls) and \
                    not any(r[0] == n for f in files for fn in f.functions for r in fn.refs):
                self.report("v1-callback", entry, ef.def_lines[n][0], f"{n}() is never called in a #version 2 script",
                            script=entry)

    # -- registry keys across all scripts
    def check_registry(self):
        writes, reads = {}, {}
        for (file, line, call, key), site in self.reg_sites.items():
            if REG_SKIP.match(key[1]):
                continue
            m = REG.match(call)
            if m and m[1] == "Set":
                args = site["node"].args
                synced = len(args) >= 3 and args[2].kind not in ("False", "Nil")
                writes.setdefault(key, []).append((file, line, site["sides"], synced))
            elif (m and m[1] == "Get") or call == "HasKey":
                reads.setdefault(key, []).append((file, line, site["sides"]))
        for key, rs in reads.items():
            ws = writes.get(key, [])
            if key[0] == "^" and len(key[1].strip(".").split(".")) < 2:
                continue        # "level." .. name says nothing
            if not ws:
                continue
            show = key[1] + ("..." if key[0] == "^" else "")
            sw = [w for w in ws if "server" in w[2]]
            cw = [w for w in ws if "client" in w[2]]
            if sw and not any(w[3] for w in ws) and not cw:
                for file, line, sides in rs:
                    if "client" in sides:
                        self.report("unsynced-key", file, line,
                                    f"{show} is written without sync at {sw[0][0]}:{sw[0][1]}")
            if cw and not sw:
                for file, line, sides in rs:
                    if "server" in sides and "client" not in sides:
                        self.report("client-key", file, line, f"{show} is written by client code at {cw[0][0]}:{cw[0][1]}")

    # -- files
    def walk(self, ext):
        for d, dirs, names in os.walk(self.root):
            dirs[:] = [x for x in dirs if not x.startswith(".") and x not in ("node_modules", "__pycache__", "target")]
            for n in names:
                if n.lower().endswith(ext):
                    rel = self.rel(os.path.join(d, n))
                    if not any(fnmatch.fnmatch(rel, g) for g in self.exclude):
                        yield rel

    def mod_file(self, ref, base_rel):
        """The path a MOD/ reference points at, or None if it is not ours to check."""
        ref = ref.strip().replace("\\", "/")
        if ref.startswith("MOD/"):
            return os.path.normpath(os.path.join(self.root, ref[4:]))
        return None

    def check_xml(self):
        screens, scripts = set(), {}
        for rel in self.walk(".xml"):
            path = os.path.join(self.root, rel)
            try:
                text = open(path, encoding="utf-8", errors="replace").read()
                root = ET.fromstring(text.lstrip("\ufeff"))
            except (ET.ParseError, OSError):
                continue
            lines = LineFinder(text)

            def visit(e, dynamic):
                if e.tag == "body":
                    dynamic = e.get("dynamic") == "true"
                for attr in ("file", "script"):
                    ref = e.get(attr)
                    if not ref:
                        continue
                    if re.match(r"(steam|local|builtin)-[\w-]+:", ref) and e.tag in ("vox", "instance", "voxbox"):
                        self.report("xml-other-mod", rel, lines.find(ref), f'<{e.tag} file="{ref}">')
                    p = self.mod_file(ref, rel)
                    if p and not os.path.exists(p):
                        self.missing.setdefault((ref, e.tag), []).append((rel, lines.find(ref)))
                    elif p and e.tag == "script" and attr == "file":
                        scripts.setdefault(self.rel(p), (rel, lines.find(ref)))
                    elif p and e.tag == "screen":
                        screens.add(self.rel(p))
                scale = e.get("scale")
                if e.tag == "vox" and scale and scale.replace(".", "", 1).isdigit() and float(scale) != 1.0:
                    if dynamic:
                        self.report("xml-scaled-dynamic", rel, lines.find(f'scale="{scale}"'),
                                    f'<vox scale="{scale}" file="{e.get("file")}"> in a dynamic body')
                    else:
                        self.report("xml-scaled", rel, lines.find(f'scale="{scale}"'),
                                    f'<vox scale="{scale}" file="{e.get("file")}">')
                if e.tag == "water" and e.get("type") == "polygon":
                    pts = []
                    for v in e.findall("vertex"):
                        try:
                            x, z = (float(t) for t in v.get("pos", "").split()[:2])
                            pts.append((x, z))
                        except ValueError:
                            pass
                    area = sum(a[0] * b[1] - b[0] * a[1] for a, b in zip(pts, pts[1:] + pts[:1]))
                    if len(pts) >= 3 and area < 0:
                        self.report("xml-water-order", rel, lines.find('type="polygon"'), "polygon <water>")
                for c in e:
                    visit(c, dynamic)

            visit(root, False)
        for (ref, tag), where in self.missing.items():
            more = f", {len(where)} places" if len(where) > 1 else ""
            self.report("missing-script" if tag == "script" else "missing-file", where[0][0], where[0][1],
                        f"{ref} ({tag}{more})")
        if self.info.get("version", "").strip() == "2":
            for s, (x, line) in scripts.items():
                f = os.path.join(self.root, s)
                if s not in screens and os.path.isfile(f) and not is_v2(f):
                    self.report("no-version", s, 1, f"used as <script> in {x}:{line}")
        self.script_xml = {s: os.path.join(self.root, x) for s, (x, _) in scripts.items()}

    def run(self, only_file=None):
        self.check_xml()
        self.entries = [only_file] if only_file else [
            r for r in self.walk(".lua") if is_v2(os.path.join(self.root, r))]
        for e in self.entries:
            if not os.path.isfile(os.path.join(self.root, e)):
                sys.exit(f"no such file in the mod: {e}")
            self.check_entry(e)
        self.check_registry()


def top_callbacks(files):
    for f in files:
        for line, p, v, _ in f.top.callback_sets if f.top else ():
            yield (line, p)
        for p in f.defs:
            if re.match(r"(server|client)\.\w+$", p) and any(x.parent and x.parent.is_top for x in f.defs[p]):
                yield (0, p)


def bare_player(args, pos):
    if any(a.kind == "Vararg" for a in args) or (args and args[-1].kind in ("Call", "Method") and len(args) < pos):
        return None
    if len(args) < pos:
        return "no player id"
    a = args[pos - 1]
    if a.kind == "Nil" or (a.kind == "Number" and a.value == 0):
        return "player id " + ("nil" if a.kind == "Nil" else "0")
    return None


def find_all_empty(args):
    """FindEntities(tag, global, type) that lists nothing: an empty or missing tag, global the
    literal true, and no type (missing, nil, "" or "unknown"). The engine's loop over entity
    types then stops at the count of type 0, which no entity has."""
    def lit(i):
        return args[i] if i < len(args) else None
    tag, glob, typ = lit(0), lit(1), lit(2)
    empty_tag = tag is None or tag.kind == "Nil" or (tag.kind == "String" and tag.value == "")
    no_type = typ is None or typ.kind == "Nil" or (typ.kind == "String" and typ.value in ("", "unknown"))
    return empty_tag and glob is not None and glob.kind == "True" and no_type


def is_v2(path):
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            return re.match(r"\ufeff?#\s*version\s+2", f.readline()) is not None
    except OSError:
        return False


def linked_folder(root):
    """The folder under Documents/Teardown/mods that links to root, if any ("../../<other mod>/" starts there)."""
    mods = os.path.join(os.path.expanduser("~"), "Documents", "Teardown", "mods")
    try:
        for n in os.listdir(mods):
            p = os.path.join(mods, n)
            if os.path.realpath(p) == os.path.realpath(root) and os.path.abspath(p) != root:
                return p
    except OSError:
        pass
    return None


def read_info(root):
    out = {}
    try:
        for line in open(os.path.join(root, "info.txt"), encoding="utf-8", errors="replace"):
            k, _, v = line.partition("=")
            out[k.strip().lower()] = v.strip()
    except OSError:
        pass
    return out


class LineFinder:
    def __init__(self, text):
        self.text, self.pos = text, {}

    def find(self, s):
        """Line of the next occurrence of s (elements are visited in file order)."""
        i = self.text.find(s, self.pos.get(s, 0))
        if i < 0:
            return 1
        self.pos[s] = i + 1
        return self.text.count("\n", 0, i) + 1


def find_lua():
    """A Lua 5.1 interpreter: TEARDOWN_LUA51, then PATH, then ~/tools/lua51."""
    home = os.path.expanduser("~")
    for c in (os.environ.get("TEARDOWN_LUA51"), "lua5.1", "lua51", "luajit",
              os.path.join(home, "tools", "lua51", "lua51.exe"), os.path.join(home, "tools", "lua51", "lua")):
        if not c:
            continue
        try:
            p = subprocess.run([c, "-e", "io.write(_VERSION)"], capture_output=True, text=True, timeout=10)
            if p.stdout == "Lua 5.1":
                return c
        except (OSError, subprocess.SubprocessError):
            pass
    return None


def run_mock(checker, args):
    lua = find_lua()
    if not lua:
        print("--run needs a Lua 5.1 interpreter (set TEARDOWN_LUA51; tools/mock/README.md says how to get one)")
        return []
    out, base = [], checker.linked or checker.root
    for e in checker.entries:
        try:
            p = subprocess.run([lua, os.path.join(HERE, "mock", "run.lua"), os.path.join(base, e), base,
                                str(args.joiners), str(args.seconds), checker.game,
                                checker.script_xml.get(e, "")],
                               capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=args.timeout)
            text = p.stdout + p.stderr
        except subprocess.TimeoutExpired:
            text = f"timeout: still running after {args.timeout} s"
        lines = [l for l in text.splitlines() if l.strip()]
        if lines:
            out.append({"script": e, "lines": lines})
    return out


def main():
    ap = argparse.ArgumentParser(description="Check a Teardown mod's scripts without the game.")
    ap.add_argument("mod", nargs="?")
    ap.add_argument("--file", help="only this entry script (path inside the mod)")
    ap.add_argument("--info", action="store_true", help="also show cost hints")
    ap.add_argument("--only", default="", help="only these checks (comma-separated)")
    ap.add_argument("--skip", default="", help="leave these checks out")
    ap.add_argument("--exclude", action="append", default=[], help="glob of files to leave out, e.g. 'dev/*'")
    ap.add_argument("--max", type=int, default=25, help="findings shown per check (0: all; default 25)")
    ap.add_argument("--json", help="write all findings to this file")
    ap.add_argument("--game", default=DEFAULT_GAME, help="Teardown's folder (for includes such as script/include/player.lua)")
    ap.add_argument("--run", action="store_true", help="also run every script in the mock engine")
    ap.add_argument("--joiners", type=int, default=2)
    ap.add_argument("--seconds", type=float, default=3)
    ap.add_argument("--timeout", type=float, default=60, help="seconds per script for --run")
    ap.add_argument("--list", action="store_true", help="explain the checks")
    a = ap.parse_args()
    if a.list:
        for c, (sev, text) in CHECKS.items():
            print(f"{c:24} {sev:8} {text}")
        return 0
    if not a.mod or not os.path.isdir(a.mod):
        ap.error("give the mod's folder")
    ch = Checker(a.mod, a.game, a.exclude)
    ch.run(a.file.replace("\\", "/") if a.file else None)
    only, skip = set(filter(None, a.only.split(","))), set(filter(None, a.skip.split(",")))
    unknown = (only | skip) - set(CHECKS)
    if unknown:
        ap.error("unknown check: " + ", ".join(sorted(unknown)))
    rows = []
    for (code, file, line, msg), f in ch.findings.items():
        sev = CHECKS[code][0]
        if (only and code not in only) or code in skip or (sev == "info" and not a.info and code not in only):
            continue
        rows.append({"code": code, "severity": sev, "file": file, "line": line, "message": msg,
                     "via": " > ".join(f["chain"]) if f["chain"] else "", "scripts": sorted(f["scripts"])})
    rows.sort(key=lambda r: (list(CHECKS).index(r["code"]), r["file"], r["line"]))
    print(f"{len(ch.entries)} scripts, {sum(1 for x in ch.cache if not x.startswith('data:'))} files")
    for code in CHECKS:
        rs = [r for r in rows if r["code"] == code]
        if not rs:
            continue
        print(f"\n{CHECKS[code][0].upper()} {code} ({len(rs)}): {CHECKS[code][1]}")
        for r in rs[:a.max or None]:
            via = f"  [{r['via']}]" if r["via"] else ""
            n = len(r["scripts"])
            multi = f"  ({n} scripts)" if n > 1 else ""
            print(f"  {r['file']}:{r['line']}  {r['message']}{via}{multi}")
        if a.max and len(rs) > a.max:
            print(f"  ... {len(rs) - a.max} more (--max 0 shows all)")
    mock = run_mock(ch, a) if a.run else []
    if mock:
        print(f"\nMOCK RUN: {len(mock)} of {len(ch.entries)} scripts reported something")
        for m in mock:
            print(f"  {m['script']}")
            for l in m["lines"]:
                print("    " + l)
    if a.json:
        json.dump({"findings": rows, "mock": mock}, open(a.json, "w", encoding="utf-8"), indent=1)
    errors = sum(1 for r in rows if r["severity"] == "error")
    warnings = sum(1 for r in rows if r["severity"] == "warning")
    print(f"\n{errors} errors, {warnings} warnings" + ("" if a.info else " (--info adds cost hints)"))
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
