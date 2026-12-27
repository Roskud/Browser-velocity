#!/usr/bin/env python3
"""Checks that the UI and the host agree on command arguments.

The UI talks to the Rust host through named commands with a JSON object of
arguments (`send("tabs.close", { id })`). Each handler deserializes that
object into a struct. A misspelled key is not a compile error on either side,
and a fire-and-forget `send` hides the failure at run time, so this script
compares the two statically:

  * every command the UI uses must have a handler (a match arm), and
  * every literal key the UI passes must be a field the handler reads.

It is a heuristic reader of both languages (object literals passed directly
to `send` / `call`, structs declared inside the handler's match arm), so it
can miss a mismatch; it should not report a false one. Run it from anywhere:

    python3 scripts/check-ipc-args.py

Exits with status 1 when something does not line up.
"""
import pathlib, re, sys

root = pathlib.Path(sys.argv[1]) if len(sys.argv) > 1 else pathlib.Path(__file__).resolve().parent.parent

# ---------------------------------------------------------------- UI side --
ui = {}
call_re = re.compile(r'\b(?:send|call)\(\s*"([a-z0-9_.]+)"\s*(?:,\s*)?')
for path in sorted((root / 'ui/js').rglob('*.js')):
    text = path.read_text(encoding="utf-8")
    for m in call_re.finditer(text):
        cmd = m.group(1)
        rest = text[m.end():]
        entry = ui.setdefault(cmd, {'keys': set(), 'opaque': False, 'none': False, 'where': set()})
        entry['where'].add(path.name)
        if rest.startswith(')'):
            entry['none'] = True
            continue
        if not rest.startswith('{'):
            entry['opaque'] = True      # a variable / expression
            continue
        # scan the object literal at depth 1
        depth = 0; i = 0; key_region = True; buf = ''
        keys = set(); spread = False
        while i < len(rest):
            c = rest[i]
            if c in '{[(':
                depth += 1
                if depth == 1: buf = ''
            elif c in '}])':
                depth -= 1
                if depth == 0:
                    token = buf.strip()
                    if key_region and token and re.fullmatch(r'[A-Za-z_][A-Za-z0-9_]*', token): keys.add(token)  # shorthand
                    break
            elif depth == 1:
                if c == ':' and key_region:
                    token = buf.strip().strip('"\'')
                    if re.fullmatch(r'[A-Za-z_][A-Za-z0-9_]*', token): keys.add(token)
                    key_region = False; buf = ''
                elif c == ',':
                    token = buf.strip()
                    if key_region and token.startswith('...'): spread = True
                    elif key_region and re.fullmatch(r'[A-Za-z_][A-Za-z0-9_]*', token): keys.add(token)
                    key_region = True; buf = ''
                elif c in '"\'`' and not key_region:
                    # skip string
                    q = c; i += 1
                    while i < len(rest) and rest[i] != q:
                        if rest[i] == '\\': i += 1
                        i += 1
                else:
                    buf += c
            elif c in '"\'`':
                q = c; i += 1
                while i < len(rest) and rest[i] != q:
                    if rest[i] == '\\': i += 1
                    i += 1
            i += 1
        token = buf.strip()
        if key_region and token.startswith('...'): spread = True
        entry['keys'] |= keys
        if spread: entry['opaque'] = True

# -------------------------------------------------------------- Rust side --
rust = {}
struct_re = re.compile(r'struct\s+(\w+)\s*\{(.*?)\n\s*\}', re.S)
field_re = re.compile(r'^\s*(?:pub\s+)?(?:r#)?([a-z_][a-z0-9_]*)\s*:', re.M)
for path in sorted((root / 'src').rglob('*.rs')):
    text = path.read_text(encoding="utf-8")
    def read_structs(source):
        found = {}
        for m in struct_re.finditer(source):
            body = m.group(2)
            fields = set(field_re.findall(body))
            flat = bool(re.search(r'serde\(flatten\)', body))
            rename = dict(re.findall(r'rename\s*=\s*"(\w+)"\)\]\s*(?:pub\s+)?(\w+)\s*:', body))
            for new, old in rename.items():
                fields.discard(old); fields.add(new)
            found.setdefault(m.group(1), (fields, flat))
        return found
    structs = read_structs(text)
    # match arms: "cmd" | "cmd2" => ... up to the next arm
    arm_re = re.compile(r'\n\s*((?:"[a-z0-9_.]+"\s*\|?\s*)+)=>')
    arms = list(arm_re.finditer(text))
    for idx, m in enumerate(arms):
        cmds = re.findall(r'"([a-z0-9_.]+)"', m.group(1))
        body = text[m.end(): arms[idx + 1].start() if idx + 1 < len(arms) else len(text)]
        types = re.findall(r'parse!\((\w+)\)|args::<(\w+)>|parse_args::<(\w+)>|from_value::<(\w+)>|let\s+\w+\s*:\s*(\w+)\s*=\s*(?:match\s+)?args\(', body)
        names = [n for group in types for n in group if n]
        fields, opaque = set(), False
        # A struct declared in the arm itself is the one it parses: several
        # arms of a file may each declare a `Save` of their own.
        local = read_structs(body)
        for name in names:
            if name in local or name in structs:
                f, flat = local.get(name) or structs[name]
                fields |= f; opaque |= flat
            else:
                opaque = True
        direct = set(re.findall(r'(?:raw|args|value|params)\s*(?:\.get\(|\[)\s*"(\w+)"', body))
        fields |= direct
        for cmd in cmds:
            if '.' not in cmd: continue
            slot = rust.setdefault(cmd, {'fields': set(), 'opaque': False, 'typed': False, 'where': path.name})
            slot['fields'] |= fields
            slot['opaque'] |= opaque
            slot['typed'] |= bool(names) or bool(direct)

# ---------------------------------------------------------------- report --
cmd_name_re = re.compile(r'^[a-z0-9_]+(?:\.[a-z0-9_]+)+$')
problems = 0
for cmd in sorted(ui):
    u = ui[cmd]
    if len(cmd) > 64 or not cmd_name_re.fullmatch(cmd):
        print(f"!! {cmd}: invalid command name ({', '.join(sorted(u['where']))})")
        problems += 1
        continue
    r = rust.get(cmd)
    if r is None:
        print(f"!! {cmd}: used by the UI ({', '.join(sorted(u['where']))}) but no handler was found")
        problems += 1
        continue
    if u['keys'] and not r['typed']:
        print(f"!! {cmd}: UI passes {sorted(u['keys'])} but the handler reads no arguments [{r['where']}]")
        problems += 1
        continue
    unknown = u['keys'] - r['fields']
    if unknown and not r['opaque']:
        print(f"!! {cmd}: UI passes {sorted(unknown)}; handler knows {sorted(r['fields'])} [{r['where']}] ({', '.join(sorted(u['where']))})")
        problems += 1
print(f"{len(ui)} commands used by the UI, {problems} suspicious")
sys.exit(1 if problems else 0)
