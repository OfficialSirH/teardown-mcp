"""A small Lua 5.1 parser for tools/check_mod.py (stdlib only).

    tree = luaparse.parse(source, filename)      # raises LuaSyntaxError(line, message)

Lines starting with '#' (Teardown's #version / #include) are treated as blank; luaparse.directives
returns them. The tree is made of Node objects: `kind`, `line`, and the fields listed beside each
kind below.

  statements: Block(body) Local(names, values) Assign(targets, values) CallStat(call) Do(block)
              While(cond, block) Repeat(block, cond) If(clauses=[(cond, block)...], orelse)
              ForNum(var, values, block) ForIn(names, values, block)
              Function(target, func) LocalFunction(name, func) Return(values) Break
  expressions: Nil True False Number(value) String(value) Vararg Func(params, vararg, body, name)
               Name(id) Index(obj, key) Call(fn, args) Method(obj, name, args) Bin(op, a, b)
               Un(op, a) Table(items=[(key or None, value)...]) Paren(e)
"""
import re


class LuaSyntaxError(Exception):
    def __init__(self, line, message):
        super().__init__(f"line {line}: {message}")
        self.line, self.message = line, message


class Node:
    __slots__ = ("kind", "line", "__dict__")

    def __init__(self, kind, line, **kw):
        self.kind, self.line = kind, line
        self.__dict__.update(kw)

    def __repr__(self):
        return f"{self.kind}@{self.line}"


KEYWORDS = set("and break do else elseif end false for function if in local nil not or repeat return then "
               "true until while".split())

TOKEN = re.compile(r"""
    (?P<ws>[ \t\r\f\v]+)
  | (?P<nl>\n)
  | (?P<longcomment>--\[(?P<lc>=*)\[.*?\](?P=lc)\])
  | (?P<comment>--[^\n]*)
  | (?P<longstr>\[(?P<ls>=*)\[.*?\](?P=ls)\])
  | (?P<num>0[xX][0-9a-fA-F]+|(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?)
  | (?P<name>[A-Za-z_]\w*)
  | (?P<str>"(?:\\.|\\\n|[^"\\\n])*"|'(?:\\.|\\\n|[^'\\\n])*')
  | (?P<op>\.\.\.|\.\.|==|~=|<=|>=|[-+*/%^\#<>=(){}\[\];:,.])
""", re.X | re.S)

ESC = {"n": "\n", "t": "\t", "r": "\r", "a": "\a", "b": "\b", "f": "\f", "v": "\v", "\\": "\\", '"': '"',
       "'": "'", "\n": "\n"}


def _unescape(s):
    return re.sub(r"\\(\d{1,3}|.|\n)", lambda m: chr(int(m[1]) % 256) if m[1].isdigit() else ESC.get(m[1], m[1]),
                  s, flags=re.S)


def directives(source):
    """[(line, text)] of the lines starting with '#' (outside nothing: the engine reads them before Lua)."""
    return [(i, l.strip()) for i, l in enumerate(source.split("\n"), 1) if re.match(r"\s*#", l)]


def tokenize(source):
    src = source.replace("\r\n", "\n").replace("\r", "\n")
    src = re.sub(r"^[ \t]*#(version|include)[^\n]*", "", src, flags=re.M)
    pos, line, out, n = 0, 1, [], len(src)
    comments = {}
    while pos < n:
        m = TOKEN.match(src, pos)
        if not m:
            raise LuaSyntaxError(line, f"unexpected character {src[pos]!r}")
        kind, text = m.lastgroup, m.group()
        if kind in ("lc", "ls"):
            kind = "longcomment" if text.startswith("--") else "longstr"
        if kind == "nl":
            line += 1
        elif kind == "ws":
            pass
        elif kind in ("comment", "longcomment"):
            comments[line] = comments.get(line, "") + text
            line += text.count("\n")
        elif kind == "longstr":
            body = re.match(r"\[(=*)\[(.*)\]\1\]$", text, re.S)[2]
            out.append(("str", body[1:] if body.startswith("\n") else body, line))
            line += text.count("\n")
        elif kind == "str":
            out.append(("str", _unescape(text[1:-1]), line))
            line += text.count("\n")
        elif kind == "name":
            out.append(("kw" if text in KEYWORDS else "name", text, line))
        else:
            out.append((kind, text, line))
        pos = m.end()
    out.append(("eof", "<end of file>", line))
    return out, comments


BINPRI = {"or": (1, 1), "and": (2, 2), "<": (3, 3), ">": (3, 3), "<=": (3, 3), ">=": (3, 3), "~=": (3, 3),
          "==": (3, 3), "..": (5, 4), "+": (6, 6), "-": (6, 6), "*": (7, 7), "/": (7, 7), "%": (7, 7),
          "^": (10, 9)}
UNARY = 8


class Parser:
    def __init__(self, source):
        self.toks, self.comments = tokenize(source)
        self.i = 0

    # token helpers
    def peek(self):
        return self.toks[self.i]

    def next(self):
        t = self.toks[self.i]
        self.i += 1
        return t

    def check(self, text):
        t = self.toks[self.i]
        return t[1] == text and t[0] in ("kw", "op")

    def accept(self, text):
        if self.check(text):
            self.i += 1
            return True
        return False

    def expect(self, text, opened=None):
        t = self.toks[self.i]
        if not self.check(text):
            extra = f" (to close '{opened[0]}' at line {opened[1]})" if opened else ""
            raise LuaSyntaxError(t[2], f"'{text}' expected{extra} near '{t[1]}'")
        self.i += 1
        return t

    def name(self):
        t = self.next()
        if t[0] != "name":
            raise LuaSyntaxError(t[2], f"name expected near '{t[1]}'")
        return t[1]

    # statements
    def block(self):
        body, line = [], self.peek()[2]
        while True:
            t = self.peek()
            if t[0] == "eof" or (t[0] == "kw" and t[1] in ("end", "else", "elseif", "until")):
                break
            s = self.statement()
            if s is not None:
                body.append(s)
            self.accept(";")
            if s is not None and s.kind in ("Return", "Break"):
                break
        return Node("Block", line, body=body)

    def statement(self):
        t = self.peek()
        line = t[2]
        if t[0] == "op" and t[1] == ";":
            self.next()
            return None
        if t[0] == "kw":
            k = t[1]
            if k == "if":
                self.next()
                clauses, orelse = [], None
                cond = self.expr()
                self.expect("then")
                clauses.append((cond, self.block()))
                while True:
                    if self.accept("elseif"):
                        cond = self.expr()
                        self.expect("then")
                        clauses.append((cond, self.block()))
                    elif self.accept("else"):
                        orelse = self.block()
                        self.expect("end", ("if", line))
                        break
                    else:
                        self.expect("end", ("if", line))
                        break
                return Node("If", line, clauses=clauses, orelse=orelse)
            if k == "while":
                self.next()
                cond = self.expr()
                self.expect("do")
                b = self.block()
                self.expect("end", ("while", line))
                return Node("While", line, cond=cond, block=b)
            if k == "do":
                self.next()
                b = self.block()
                self.expect("end", ("do", line))
                return Node("Do", line, block=b)
            if k == "for":
                self.next()
                names = [self.name()]
                if self.accept("="):
                    vals = [self.expr()]
                    self.expect(",")
                    vals.append(self.expr())
                    if self.accept(","):
                        vals.append(self.expr())
                    self.expect("do")
                    b = self.block()
                    self.expect("end", ("for", line))
                    return Node("ForNum", line, var=names[0], values=vals, block=b)
                while self.accept(","):
                    names.append(self.name())
                self.expect("in")
                vals = self.exprlist()
                self.expect("do")
                b = self.block()
                self.expect("end", ("for", line))
                return Node("ForIn", line, names=names, values=vals, block=b)
            if k == "repeat":
                self.next()
                b = self.block()
                self.expect("until", ("repeat", line))
                return Node("Repeat", line, block=b, cond=self.expr())
            if k == "function":
                self.next()
                target = Node("Name", line, id=self.name())
                method = False
                while True:
                    if self.accept("."):
                        target = Node("Index", line, obj=target, key=Node("String", line, value=self.name()))
                    elif self.accept(":"):
                        target = Node("Index", line, obj=target, key=Node("String", line, value=self.name()))
                        method = True
                        break
                    else:
                        break
                return Node("Function", line, target=target, func=self.funcbody(line, method))
            if k == "local":
                self.next()
                if self.accept("function"):
                    n = self.name()
                    return Node("LocalFunction", line, name=n, func=self.funcbody(line))
                names = [self.name()]
                while self.accept(","):
                    names.append(self.name())
                vals = self.exprlist() if self.accept("=") else []
                return Node("Local", line, names=names, values=vals)
            if k == "return":
                self.next()
                t2 = self.peek()
                vals = []
                if not (t2[0] == "eof" or t2[1] == ";" or (t2[0] == "kw" and t2[1] in
                                                         ("end", "else", "elseif", "until"))):
                    vals = self.exprlist()
                return Node("Return", line, values=vals)
            if k == "break":
                self.next()
                return Node("Break", line)
        e = self.suffixed()
        if self.check("=") or self.check(","):
            targets = [e]
            while self.accept(","):
                targets.append(self.suffixed())
            self.expect("=")
            for x in targets:
                if x.kind not in ("Name", "Index"):
                    raise LuaSyntaxError(line, "cannot assign to this expression")
            return Node("Assign", line, targets=targets, values=self.exprlist())
        if e.kind not in ("Call", "Method"):
            raise LuaSyntaxError(line, f"syntax error near '{self.peek()[1]}'")
        return Node("CallStat", line, call=e)

    def funcbody(self, line, method=False):
        self.expect("(")
        params, vararg = (["self"] if method else []), False
        if not self.check(")"):
            while True:
                if self.accept("..."):
                    vararg = True
                    break
                params.append(self.name())
                if not self.accept(","):
                    break
        self.expect(")")
        b = self.block()
        self.expect("end", ("function", line))
        return Node("Func", line, params=params, vararg=vararg, body=b, name=None)

    # expressions
    def exprlist(self):
        out = [self.expr()]
        while self.accept(","):
            out.append(self.expr())
        return out

    def primary(self):
        t = self.next()
        if t[0] == "name":
            return Node("Name", t[2], id=t[1])
        if t[0] == "op" and t[1] == "(":
            e = self.expr()
            self.expect(")", ("(", t[2]))
            return Node("Paren", t[2], e=e)
        raise LuaSyntaxError(t[2], f"unexpected symbol near '{t[1]}'")

    def suffixed(self):
        e = self.primary()
        while True:
            t = self.peek()
            if t[0] == "op":
                if t[1] == ".":
                    self.next()
                    e = Node("Index", t[2], obj=e, key=Node("String", t[2], value=self.name()))
                    continue
                if t[1] == "[":
                    self.next()
                    k = self.expr()
                    self.expect("]", ("[", t[2]))
                    e = Node("Index", t[2], obj=e, key=k)
                    continue
                if t[1] == ":":
                    self.next()
                    n = self.name()
                    e = Node("Method", t[2], obj=e, name=n, args=self.callargs())
                    continue
                if t[1] in ("(", "{"):
                    e = Node("Call", t[2], fn=e, args=self.callargs())
                    continue
            if t[0] == "str":
                e = Node("Call", t[2], fn=e, args=self.callargs())
                continue
            return e

    def callargs(self):
        t = self.peek()
        if t[0] == "str":
            self.next()
            return [Node("String", t[2], value=t[1])]
        if t[0] == "op" and t[1] == "{":
            return [self.table()]
        self.expect("(")
        if self.accept(")"):
            return []
        a = self.exprlist()
        self.expect(")", ("(", t[2]))
        return a

    def table(self):
        line = self.expect("{")[2]
        items = []
        while not self.check("}"):
            t = self.peek()
            if t[0] == "op" and t[1] == "[":
                self.next()
                k = self.expr()
                self.expect("]", ("[", t[2]))
                self.expect("=")
                items.append((k, self.expr()))
            elif t[0] == "name" and self.toks[self.i + 1][1] == "=" and self.toks[self.i + 1][0] == "op":
                self.next()
                self.next()
                items.append((Node("String", t[2], value=t[1]), self.expr()))
            else:
                items.append((None, self.expr()))
            if not (self.accept(",") or self.accept(";")):
                break
        self.expect("}", ("{", line))
        return Node("Table", line, items=items)

    def simple(self):
        t = self.peek()
        if t[0] == "num":
            self.next()
            v = t[1]
            return Node("Number", t[2], value=int(v, 16) if v.lower().startswith("0x") else float(v))
        if t[0] == "str":
            self.next()
            return Node("String", t[2], value=t[1])
        if t[0] == "kw":
            if t[1] in ("nil", "true", "false"):
                self.next()
                return Node(t[1].capitalize(), t[2])
            if t[1] == "function":
                self.next()
                return self.funcbody(t[2])
        if t[0] == "op":
            if t[1] == "...":
                self.next()
                return Node("Vararg", t[2])
            if t[1] == "{":
                return self.table()
        return self.suffixed()

    def expr(self, limit=0):
        t = self.peek()
        if (t[0] == "kw" and t[1] == "not") or (t[0] == "op" and t[1] in ("-", "#")):
            self.next()
            e = Node("Un", t[2], op=t[1], a=self.expr(UNARY))
        else:
            e = self.simple()
        while True:
            t = self.peek()
            if t[0] not in ("op", "kw") or t[1] not in BINPRI or BINPRI[t[1]][0] <= limit:
                return e
            self.next()
            e = Node("Bin", t[2], op=t[1], a=e, b=self.expr(BINPRI[t[1]][1]))


def parse(source, filename="?"):
    p = Parser(source)
    b = p.block()
    t = p.peek()
    if t[0] != "eof":
        raise LuaSyntaxError(t[2], f"'<eof>' expected near '{t[1]}'")
    b.comments = p.comments
    b.filename = filename
    return b
