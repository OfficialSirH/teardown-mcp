"""Where a set of documents points into the game's code, and what a game update did to those places.

usage:
  python -I tools/code_map.py --docs <folder of .md files> [--write]
  python -I tools/code_map.py --docs <folder> --new <save_game_code copy of the new build> [--write]

The documents cite the game's code as "<label> 0x<rva>" (and ", 0x<rva>" after it), with one label per
build: by default "mt2" = teardown_modtest.exe build 0x6b17ca5e (the current one) and "mt" = build
0x6afda615 (the one before). They also cite functions by the names of the current build's table in
server/names. This tool finds every such citation with the heading it stands under, resolves each
address to the start of its function (exception table, chunks followed to their function; an address in
no function is taken as a leaf function's start), carries the older build's functions to the current
build with tools/port_names.py, and writes <docs>/code-map.md:

  - by document and section: the functions that section was read from;
  - by function: every section that cites it.

With --new it instead carries every cited function of the current build to the new build and writes
<docs>/code-map-update-<stamp>.md: the sections whose functions changed or were not found (read those
again), and the new address of every function that did not change.

It needs the builds' save_game_code copies (%LOCALAPPDATA%/Teardown/mcp_code, or --code): the game's
files on disk are encrypted. Nothing of the game's code is written anywhere: only addresses, names from
the name tables and the documents' own headings.
"""
import argparse, bisect, datetime, os, re, struct, sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import port_names  # noqa: E402

LABELS = {'mt2': ('teardown_modtest', 0x6b17ca5e), 'mt': ('teardown_modtest', 0x6afda615)}
CURRENT = 'mt2'
SKIP = {'code-map.md', 'implemented.md', 'reading-status.md'}


class Exe:
    """Function chunks of a save_game_code copy, each with the start of the function it belongs to."""

    def __init__(self, path):
        self.path = path
        d = self.d = open(path, 'rb').read()
        pe = struct.unpack_from('<I', d, 0x3c)[0]
        self.stamp = struct.unpack_from('<I', d, pe + 8)[0]
        nsec = struct.unpack_from('<H', d, pe + 6)[0]
        opt = pe + 24
        opt_size = struct.unpack_from('<H', d, pe + 20)[0]
        exc_rva, exc_size = struct.unpack_from('<II', d, opt + 112 + 3 * 8)
        secs = []
        for i in range(nsec):
            vsize, va, rsize, rptr = struct.unpack_from('<IIII', d, opt + opt_size + i * 40 + 8)
            secs.append((va, max(vsize, rsize), rptr))
        if not all(rptr == va for va, size, rptr in secs if size):
            raise SystemExit(f'{path}: not a save_game_code copy (its code is encrypted)')
        chunks = []
        for i in range(exc_size // 12):
            b, e, u = struct.unpack_from('<III', d, exc_rva + 12 * i)
            if b or e:
                chunks.append((b, e, u))
        chunks.sort()
        self.chunks = chunks
        self.starts = [c[0] for c in chunks]

    def chunk(self, rva):
        i = bisect.bisect_right(self.starts, rva) - 1
        if i >= 0 and self.chunks[i][0] <= rva < self.chunks[i][1]:
            return i
        return None

    def root(self, rva):
        """Start of the function that holds rva, or None when rva is in no function."""
        i = self.chunk(rva)
        if i is None:
            return None
        d = self.d
        for _ in range(8):
            start, _, u = self.chunks[i]
            if u & 1:
                parent = struct.unpack_from('<I', d, u & ~1)[0]
            else:
                if not (d[u] >> 3) & 4:  # UNW_FLAG_CHAININFO
                    return start
                parent = struct.unpack_from('<I', d, u + 4 + 2 * ((d[u + 2] + 1) & ~1))[0]
            j = self.chunk(parent)
            if j is None or j == i:
                return start
            i = j
        return self.chunks[i][0]


def copy_path(code_dir, label):
    exe, stamp = LABELS[label]
    p = os.path.join(code_dir, f'{exe}-{stamp:08x}.exe')
    if not os.path.exists(p):
        raise SystemExit(f'no save_game_code copy for "{label}": {p}')
    return p


def table_of(label):
    exe, stamp = LABELS[label]
    p = port_names.table_path(exe + '.exe', stamp)
    rows = {}
    if os.path.exists(p):
        for line in open(p, encoding='utf-8'):
            parts = line.rstrip('\n').split('\t')
            if len(parts) >= 2 and parts[0].startswith('0x'):
                rows[int(parts[0], 16)] = (parts[1], parts[2] if len(parts) > 2 else '')
    return rows


CITE = re.compile(r'\b(' + '|'.join(sorted(LABELS, key=len, reverse=True)) + r')\s+0x([0-9a-f]{4,7})((?:\s*(?:,|and)\s+0x[0-9a-f]{4,7})*)')
MORE = re.compile(r'0x([0-9a-f]{4,7})')
NAME = re.compile(r'(?<![A-Za-z0-9_:])([A-Z][A-Za-z0-9_]*(?:::[A-Za-z0-9_~]+)*)(?![A-Za-z0-9_])')
HEAD = re.compile(r'^(#{1,4})\s+(.*?)\s*$', re.M)


def worth_matching(name):
    """A table name that is safe to look for in prose: long or qualified, and not a plain word."""
    if '::' in name:
        return True
    return len(name) >= 8 and sum(c.isupper() for c in name) >= 2


def read_docs(folder, names_by_name):
    """[(doc, section, line, label or None, rva or None, name or None)]"""
    out = []
    for fn in sorted(os.listdir(folder)):
        if not fn.endswith('.md') or fn in SKIP or fn.startswith('code-map'):
            continue
        text = open(os.path.join(folder, fn), encoding='utf-8').read()
        heads = [(m.start(), len(m.group(1)), m.group(2)) for m in HEAD.finditer(text)]
        offs = [h[0] for h in heads]
        line_starts = [0] + [m.end() for m in re.finditer('\n', text)]

        def where(pos):
            i = bisect.bisect_right(offs, pos) - 1
            path = {}
            while i >= 0:
                _, level, title = heads[i]
                if level >= 2 and level not in path and all(k > level for k in path):
                    path[level] = title
                if level <= 2:
                    break
                i -= 1
            sec = ' > '.join(path[k] for k in sorted(path)) or '(top)'
            return sec, bisect.bisect_right(line_starts, pos)

        for m in CITE.finditer(text):
            sec, line = where(m.start())
            for a in [m.group(2)] + MORE.findall(m.group(3)):
                out.append((fn, sec, line, m.group(1), int(a, 16), None))
        for m in NAME.finditer(text):
            n = m.group(1)
            if n in names_by_name and worth_matching(n):
                sec, line = where(m.start())
                out.append((fn, sec, line, None, None, n))
    return out


def resolve(cites, code_dir):
    """Each citation as a function of the current build.
    Returns (rows [(doc, section, line, rva, how cited)], loose [(doc, section, line, text)], table)."""
    table = table_of(CURRENT)
    by_name = {}
    for rva, (name, _) in table.items():
        by_name.setdefault(name, []).append(rva)
    exes = {}

    def exe(label):
        if label not in exes:
            exes[label] = Exe(copy_path(code_dir, label))
        return exes[label]

    old_roots = {}
    for doc, sec, line, label, rva, name in cites:
        if label and label != CURRENT:
            r = exe(label).root(rva)
            old_roots.setdefault(label, set()).add(rva if r is None else r)
    carried = {}
    for label, roots in old_roots.items():
        rows, missing, *_ = port_names.port(copy_path(code_dir, label), copy_path(code_dir, CURRENT),
                                            {r: (f'{r:x}', '') for r in roots}, quiet=True)
        for new, tag, how, _ in rows:
            carried[(label, int(tag, 16))] = new

    out, loose, old_tables = [], [], {}
    for doc, sec, line, label, rva, name in cites:
        if name:
            for r in by_name[name]:
                out.append((doc, sec, line, r, 'by name'))
        elif label == CURRENT:
            r = exe(label).root(rva)
            out.append((doc, sec, line, rva if r is None else r, f'{label} {rva:#x}'))
        else:
            r = exe(label).root(rva)
            r = rva if r is None else r
            new = carried.get((label, r))
            if new is None:
                # not carried by its code: the same name in both builds' tables (a function found again by hand)
                old_name = old_tables.setdefault(label, table_of(label)).get(r, ('',))[0]
                if len(by_name.get(old_name, [])) == 1:
                    new = by_name[old_name][0]
            if new is None:
                loose.append((doc, sec, line, f'{label} {rva:#x} (function {r:#x}): not found in the current build'))
            else:
                out.append((doc, sec, line, new, f'{label} {rva:#x}'))
    return out, loose, table


def read_all(folder, code_dir):
    table = table_of(CURRENT)
    cites = read_docs(folder, {n for n, _ in table.values()})
    return resolve(cites, code_dir)


def label_of(table, rva):
    return table[rva][0] if rva in table else '(no name)'


def write_map(folder, rows, loose, table, write):
    exe, stamp = LABELS[CURRENT]
    funcs = {}
    for doc, sec, line, rva, how in rows:
        funcs.setdefault(rva, {}).setdefault((doc, sec), []).append((line, how))
    secs = {}
    for doc, sec, line, rva, how in rows:
        secs.setdefault((doc, sec), {}).setdefault(rva, set()).add(how)
    unnamed = sorted(r for r in funcs if r not in table)
    L = [f'# Where the documents point into the game\'s code ({exe}.exe build {stamp:#010x})', '',
         f'Generated {datetime.date.today()} by `tools/code_map.py` of the Teardown-MCP repository from the citations in this',
         'folder\'s documents ("mt2 0x…", "mt 0x…" and function names of the name table). Do not edit: run it again',
         '(`python -I tools/code_map.py --docs <this folder> --write`). Addresses are function starts in the current',
         'build; a citation into the middle of a function, or of the older build ("mt"), is listed under its function.',
         'Names are those of `server/names` in that repository.', '',
         f'{len(funcs)} functions are cited from {len(secs)} sections; {len(unnamed)} of them have no name yet.', '',
         '## After a game update', '',
         '1. Save the new build\'s code with the MCP tool `save_game_code` (both exes) and port the name tables',
         '   (`tools/port_names.py`, Teardown-MCP README "After a game update").',
         '2. `python -I tools/code_map.py --docs <this folder> --new <the new teardown_modtest copy> --write`. It carries',
         '   every function below to the new build and writes `code-map-update-<stamp>.md`: the sections whose',
         '   functions changed or were not found, and the new address of every unchanged one.',
         '3. Read those sections\' functions again in the new build, correct the documents, and note each changed rule',
         '   for `implemented.md`. A section none of whose functions changed stands as it is.',
         '4. Give the new build a label (a `LABELS` entry in the tool, e.g. "mt3"), make it `CURRENT`, cite new',
         '   readings with it, and run step 0 (this file) again.', '',
         'What this does not cover: data the code reads (constants, global addresses), which move without any',
         'function changing its shape; and rules that were only measured, which have no citation. After an update',
         'run the recorded measurements again where a rule matters.', '']
    L += ['## By document and section', '']
    doc0 = None
    for (doc, sec) in sorted(secs):
        if doc != doc0:
            L += [f'### {doc}', '']
            doc0 = doc
        L.append(f'**{sec}**')
        L.append('')
        for rva in sorted(secs[(doc, sec)]):
            hows = sorted(h for h in secs[(doc, sec)][rva] if h != 'by name' and h != f'{CURRENT} {rva:#x}')
            L.append(f'- `{rva:#08x}` {label_of(table, rva)}' + (f' (cited as {", ".join(hows)})' if hows else ''))
        L.append('')
    L += ['## By function', '', '| Start | Name | Cited in |', '|---|---|---|']
    for rva in sorted(funcs):
        where = '; '.join(f'{doc} "{sec}"' for doc, sec in sorted(funcs[rva]))
        L.append(f'| `{rva:#08x}` | {label_of(table, rva)} | {where} |')
    if loose:
        L += ['', '## Citations that could not be placed', '']
        L += [f'- {doc} "{sec}", line {line}: {text}' for doc, sec, line, text in loose]
    text = '\n'.join(L) + '\n'
    print(f'{len(rows)} citations, {len(funcs)} functions, {len(secs)} sections, {len(unnamed)} unnamed, {len(loose)} not placed')
    if write:
        p = os.path.join(folder, 'code-map.md')
        open(p, 'w', encoding='utf-8', newline='\n').write(text)
        print('wrote', p)


def write_update(folder, rows, table, code_dir, new_path, write):
    new = Exe(new_path)
    funcs = {}
    for doc, sec, line, rva, how in rows:
        funcs.setdefault(rva, set()).add((doc, sec))
    ported, missing, *_ = port_names.port(copy_path(code_dir, CURRENT), new_path, {r: (f'{r:x}', '') for r in funcs}, quiet=True)
    got = {int(tag, 16): (n, how) for n, tag, how, _ in ported}
    exe, stamp = LABELS[CURRENT]
    again = {}
    same = []
    for rva in sorted(funcs):
        if rva in got and got[rva][1] == 'same':
            same.append((rva, got[rva][0]))
            continue
        what = f'changed, now `{got[rva][0]:#08x}`' if rva in got else 'not found: look for it by hand'
        for key in funcs[rva]:
            again.setdefault(key, []).append((rva, what))
    L = [f'# Game update: {exe}.exe {stamp:#010x} to {new.stamp:#010x}, what the documents stand on', '',
         f'Generated {datetime.date.today()} by `tools/code_map.py --new`. {len(funcs)} cited functions: {len(same)} unchanged',
         f'(same code apart from the addresses inside it), {len(funcs) - len(same)} changed or not found, in {len(again)} sections.', '',
         '## Sections to read again', '']
    doc0 = None
    for (doc, sec) in sorted(again):
        if doc != doc0:
            L += [f'### {doc}', '']
            doc0 = doc
        L += [f'**{sec}**', '']
        L += [f'- `{rva:#08x}` {label_of(table, rva)}: {what}' for rva, what in sorted(again[(doc, sec)])]
        L.append('')
    L += ['## Unchanged functions: old and new start', '', '| Old | New | Name |', '|---|---|---|']
    L += [f'| `{o:#08x}` | `{n:#08x}` | {label_of(table, o)} |' for o, n in same]
    text = '\n'.join(L) + '\n'
    print(f'{len(funcs)} functions: {len(same)} unchanged, {len(funcs) - len(same)} changed or not found, {len(again)} sections to read again')
    if write:
        p = os.path.join(folder, f'code-map-update-{new.stamp:08x}.md')
        open(p, 'w', encoding='utf-8', newline='\n').write(text)
        print('wrote', p)


def main():
    global CURRENT
    ap = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    ap.add_argument('--docs', required=True, help='folder with the .md documents')
    ap.add_argument('--code', default=os.path.join(os.environ.get('LOCALAPPDATA', ''), 'Teardown', 'mcp_code'),
                    help='folder with the save_game_code copies')
    ap.add_argument('--new', help='save_game_code copy of a newer build: write the update report instead of the map')
    ap.add_argument('--current', default=CURRENT, help=f'label of the build the map is for (default {CURRENT})')
    ap.add_argument('--write', action='store_true', help='write the file (default: only print the counts)')
    a = ap.parse_args()
    CURRENT = a.current
    rows, loose, table = read_all(a.docs, a.code)
    if a.new:
        write_update(a.docs, rows, table, a.code, a.new, a.write)
    else:
        write_map(a.docs, rows, loose, table, a.write)


if __name__ == '__main__':
    main()
