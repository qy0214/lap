import json, re, pathlib, collections

ROOT = pathlib.Path('C:/Users/Admin/Desktop/lap-dev')
VUE = ROOT / 'src-vite/src'
RS = ROOT / 'src-tauri/src'

def read(p):
    return p.read_text(encoding='utf-8', errors='replace')

# 1. Rust commands declared
cmd_decl = {}
for p in sorted(RS.rglob('*.rs')):
    s = read(p)
    for m in re.finditer(r'#\[tauri::command(?:\(([^)]*)\))?\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+(\w+)\s*\(([^)]*)\)', s, re.S):
        opt, name, args = m.group(1), m.group(2), m.group(3)
        params = []
        for line in args.split(','):
            line = line.strip()
            pm = re.match(r'(\w+)\s*:', line)
            if pm: params.append(pm.group(1))
        cmd_decl[name] = {'file': str(p.relative_to(ROOT)), 'params': params, 'async': 'async' in (opt or '') or 'async fn' in m.group(0), 'line': s.count('\n', 0, m.start()) + 1}

# 2. Registered in lib.rs
lib = read(RS / 'lib.rs')
gm = lib.find('generate_handler!')
handler_block = lib[gm:] if gm >= 0 else ''
reg = set(re.findall(r'\b(?:t_cmds::)?([a-z_][a-z0-9_]*)\s*[,)]', handler_block))
# narrow to generate_handler![ ... ] only
start = lib.find('generate_handler![')
end = lib.find(']', start) if start >= 0 else -1
reg = set(re.findall(r'(?:t_cmds::)?(\w+)\s*,', lib[start:end])) if start >= 0 else set()

# 3. Frontend invocations
invokes = collections.defaultdict(list)
for p in sorted(VUE.rglob('*')):
    if p.suffix not in ('.vue', '.js', '.ts'): continue
    s = read(p)
    for m in re.finditer(r"\binvoke\s*(?:<[^>]+>)?\s*\(\s*['\"]([a-z0-9_]+)['\"]\s*(?:,\s*(\{[^}]*\}))?", s, re.S):
        name, argobj = m.group(1), m.group(2) or ''
        keys = set(re.findall(r'\b([a-z][a-z0-9_]*)\s*[,:]', argobj))
        invokes[name].append((str(p.relative_to(ROOT)), s.count('\n', 0, m.start()) + 1, keys))

# 4. Plugin imports & calls
plugin_imports = collections.defaultdict(set)
for p in sorted(VUE.rglob('*')):
    if p.suffix not in ('.vue', '.js', '.ts'): continue
    s = read(p)
    for m in re.finditer(r"import\s*\{([^}]+)\}\s*from\s*['\"](@tauri-apps/plugin-[^'\"]+)['\"]", s):
        pkg, names = m.group(2), m.group(1)
        for n in names.split(','):
            n = n.strip()
            if not n: continue
            plugin_imports[pkg].add(n.split(' as ')[0].strip())

caps = json.loads(read(ROOT / 'src-tauri/capabilities/default.json'))

# 5. events & windows
listens = collections.defaultdict(list)
emits = collections.defaultdict(list)
for p in sorted(VUE.rglob('*')):
    if p.suffix not in ('.vue', '.js', '.ts'): continue
    s = read(p)
    for m in re.finditer(r"\blisten\s*\(\s*['\"]([^'\"]+)['\"]", s):
        listens[m.group(1)].append(str(p.relative_to(ROOT)))
    for m in re.finditer(r"\bemit\s*\(\s*['\"]([^'\"]+)['\"]", s):
        emits[m.group(1)].append(str(p.relative_to(ROOT)))
for p in sorted(RS.rglob('*.rs')):
    s = read(p)
    for m in re.finditer(r'\.emit(?:_to(?:_all)?)?\s*\(\s*"([^"]+)"', s):
        emits[m.group(1)].append(str(p.relative_to(ROOT)))
    # Coalesced progress events go through the t_progress_coalescer helper.
    for m in re.finditer(r't_progress_coalescer::emit\s*\([^;]*?,\s*"([^"]+)"\s*,', s):
        emits[m.group(1)].append(str(p.relative_to(ROOT)))
    for m in re.finditer(r'Event::(\w+)', s):
        pass

windows = set()
for p in sorted(VUE.rglob('*')):
    if p.suffix not in ('.vue', '.js', '.ts'): continue
    s = read(p)
    for m in re.finditer(r"new\s+WebviewWindow\s*\(\s*['\"]([^'\"]+)['\"]", s):
        windows.add(m.group(1))

print('=== SUMMARY ===')
print('rust commands:', len(cmd_decl), 'registered:', len(reg), 'frontend invoke names:', len(invokes))
print('capabilities windows:', caps['windows'], 'frontend window labels:', sorted(windows))
print('capabilities permissions:', len(caps['permissions']))

print('\n=== INVOKE -> UNREGISTERED OR UNDECLARED ===')
for name, sites in sorted(invokes.items()):
    if name not in reg: print('NOT REGISTERED:', name, sites[:3])
    elif name not in cmd_decl: print('NOT DECLARED:', name, sites[:3])

print('\n=== INVOKE PARAM MISMATCH (camelCase -> snake_case) ===')
def to_snake(s):
    return re.sub(r'(?<!^)(?=[A-Z])', '_', s).lower()
for name, sites in sorted(invokes.items()):
    if name not in cmd_decl: continue
    params = set(cmd_decl[name]['params'])
    if 'app' in params or 'app_handle' in params or 'state' in params or 'window' in params:
        params -= {'app', 'app_handle', 'state', 'window'}
    for f, line, keys in sites:
        for k in keys:
            if k not in params and to_snake(k) not in params:
                print(f'{name}: arg {k} (rust params {sorted(params)}) at {f}:{line}')
        break  # one site per command to reduce noise, then list extra mismatches below

print('\n=== REGISTERED BUT NEVER INVOKED ===')
for name in sorted(reg):
    if name not in invokes and name not in ('default',):
        print(' ', name)

print('\n=== LISTEN EVENTS WITHOUT RUST/FRONTEND EMIT ===')
for ev, sites in sorted(listens.items()):
    if ev not in emits: print(' ', ev, sites[:3])

print('\n=== PLUGIN IMPORTS ===')
for pkg, names in sorted(plugin_imports.items()):
    print(' ', pkg, sorted(names))

print('\n=== FULL INVOKE LIST ===')
for name in sorted(invokes):
    print(' ', name, '->', cmd_decl.get(name, {}).get('file', '?'))
