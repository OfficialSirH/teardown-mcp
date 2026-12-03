"""Checks tools/check_mod.py against tools/mock/testmod: each `want: <check>` comment must be found on
its line, and nothing else in bad.lua / helpers.lua; good.lua must be clean.

    python tools/mock/test_check.py
"""
import os, re, sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import check_mod

mod = os.path.join(HERE, "testmod")
ch = check_mod.Checker(mod, check_mod.DEFAULT_GAME)
ch.run()
found = {(f, l, c) for (c, f, l, m) in ch.findings}
want = set()
for rel in ("bad.lua", "lib/helpers.lua"):
    for i, line in enumerate(open(os.path.join(mod, rel), encoding="utf-8"), 1):
        m = re.search(r"-- want: ([\w, -]+)$", line.rstrip())
        for c in m[1].split(",") if m else ():
            want.add((rel, i, c.strip()))
want.add(("bad.lua", 4, "missing-include"))
lua = {x for x in found if x[0].endswith(".lua") and x[0] not in ("v1.lua",)}
other = {(f, c) for f, l, c in found - lua}
want_other = {("v1.lua", "no-version"), ("main.xml", "missing-script"), ("main.xml", "missing-file"), ("main.xml", "xml-scaled-dynamic"),
              ("main.xml", "xml-other-mod"), ("main.xml", "xml-water-order")}
bad = 0
for label, items in (("missed", want - lua), ("false alarm", lua - want), ("missed", want_other - other),
                     ("false alarm", other - want_other)):
    for x in sorted(items):
        print(label, *x)
        bad += 1
print("ok" if not bad else f"{bad} problems", f"({len(want) + len(want_other)} expected findings)")
sys.exit(1 if bad else 0)
