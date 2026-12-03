#!/usr/bin/env python3
"""Converts ghostty's theme archive (key = value files) into tapust's
TOML theme files, in a reproducible tgz, and checks every value read back:

    to-toml.py ghostty-themes-release-....tgz themes.tgz
"""
import io, sys, tarfile, gzip, tomllib

src, dst = sys.argv[1], sys.argv[2]
KEYS = {'background': 'background', 'foreground': 'foreground', 'cursor-color': 'cursor',
        'cursor-text': 'cursor-text', 'selection-background': 'selection-background',
        'selection-foreground': 'selection-foreground'}

def ghostty(text):
    top, palette = {}, {}
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith('#'):
            continue
        key, value = (p.strip() for p in line.split('=', 1))
        if key == 'palette':
            index, color = (p.strip() for p in value.split('=', 1))
            palette[int(index)] = color
        else:
            top[KEYS[key]] = value
    return top, palette

def q(s):
    return '"' + s.replace('\\', '\\\\').replace('"', '\\"') + '"'

out = []
with tarfile.open(src) as tar:
    for m in sorted(tar.getmembers(), key=lambda m: m.name):
        if not m.isfile():
            continue
        name = m.name.split('/', 1)[1]
        top, palette = ghostty(tar.extractfile(m).read().decode())
        lines = [f'{k} = {q(v)}' for k, v in top.items()]
        if palette:
            lines += ['', '[palette]'] + [f'{i} = {q(c)}' for i, c in sorted(palette.items())]
        toml = '\n'.join(lines) + '\n'
        back = tomllib.loads(toml)
        assert {k: v for k, v in back.items() if k != 'palette'} == top, name
        assert {int(i): c for i, c in back.get('palette', {}).items()} == palette, name
        out.append((f'themes/{name}.toml', toml.encode()))

buf = io.BytesIO()
with tarfile.open(fileobj=buf, mode='w', format=tarfile.USTAR_FORMAT) as tar:
    for name, data in out:
        info = tarfile.TarInfo(name)
        info.size, info.mtime, info.mode = len(data), 0, 0o644
        tar.addfile(info, io.BytesIO(data))
with open(dst, 'wb') as f:
    f.write(gzip.compress(buf.getvalue(), compresslevel=9, mtime=0))
print(len(out), 'themes converted and checked')
