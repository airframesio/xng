#!/usr/bin/env python3
"""Decode a set of FT8 or FT4 recordings with xng and with the reference
decoders, and print decode counts, overlap, CPU time and peak memory.

usage: ft8_compare.py [--ft4] [--list] XNG_EXAMPLE WAV_OR_DIR...

Each WAV is one period (12 kHz, 16-bit mono), named so that sorting gives
time order. Every decoder gets the files in that order in as few runs as it
allows, so a decoder that remembers earlier periods can use them. xng and
jt9 both do, so each is also run with that memory off ("no memory": xng
with `--no-history`, jt9 as one process per file), to compare the decoding
of a period on its own.

References, used when found: `jt9` (WSJT-X) on PATH, and ft8_lib's
`decode_ft8` named by $FT8_LIB_DECODE. They are run, never linked.
"""
import os, re, shutil, subprocess, sys, tempfile

LINE = re.compile(r'^\s*(\S+)\s+([+-]?[\d.]+)\s+([+-]?[\d.]+)\s+(\d+)\s+[~+]\s+(.*)$')


def run(cmd, cwd=None):
    """Run cmd; return (stdout, cpu seconds, peak resident MiB)."""
    p = subprocess.Popen(cmd, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    out = p.stdout.read().decode(errors='replace')
    _, status, ru = os.wait4(p.pid, 0)
    if status != 0:
        sys.exit(f'{cmd[0]} failed with status {status}')
    return out, ru.ru_utime + ru.ru_stime, ru.ru_maxrss / 1024.0


def texts(block):
    """Message texts of one period's output, hashed calls made comparable."""
    seen = set()
    for l in block:
        m = LINE.match(l.rstrip('\n'))
        if not m:
            continue
        t = m.group(5)
        t = t.split('  [')[0]                      # xng -v diagnostics
        t = re.sub(r'\s{2,}[a?]\d?\s*$', '', t.rstrip())  # jt9 a-priori marks
        t = re.sub(r'\s+', ' ', t).strip()
        seen.add(re.sub(r'<[^>]*>', '<>', t))
    return seen


def split(out, marker):
    blocks, cur = [], []
    for l in out.splitlines():
        if l.startswith(marker):
            blocks.append(cur)
            cur = []
        else:
            cur.append(l)
    return blocks


def main():
    args = sys.argv[1:]
    ft4 = '--ft4' in args
    show = '--list' in args
    args = [a for a in args if not a.startswith('--')]
    if len(args) < 2:
        sys.exit(__doc__)
    xng, files = args[0], []
    for a in args[1:]:
        if os.path.isdir(a):
            files += sorted(os.path.join(a, f) for f in os.listdir(a) if f.lower().endswith('.wav'))
        else:
            files.append(a)
    files = [os.path.abspath(f) for f in files]
    seconds = len(files) * (7.5 if ft4 else 15.0)
    mode = ['--ft4'] if ft4 else []
    rows = {}

    out, cpu, rss = run([xng] + mode + files)
    rows['xng'] = (split(out, '<DecodeFinished>'), cpu, rss)
    out, cpu, rss = run([xng, '--live'] + mode + files)
    rows['xng live'] = (split(out, '<DecodeFinished>'), cpu, rss)
    out, cpu, rss = run([xng, '--no-history'] + mode + files)
    rows['xng no memory'] = (split(out, '<DecodeFinished>'), cpu, rss)

    if shutil.which('jt9'):
        # jt9 writes scratch files where it runs. Depth 3 is its deepest. It
        # is run twice: at its default audio range (200..4007 Hz) and with the
        # range opened to xng's.
        for name, extra in (('jt9 -d 3', []), ('jt9 wide', ['-L', '100', '-H', '5000'])):
            with tempfile.TemporaryDirectory() as d:
                out, cpu, rss = run(['jt9', '-5' if ft4 else '-8', '-d', '3'] + extra + files, cwd=d)
            rows[name] = (split(out, '<DecodeFinished>'), cpu, rss)
        blocks, cpu, rss = [], 0.0, 0.0
        for f in files:
            with tempfile.TemporaryDirectory() as d:
                out, c, r = run(['jt9', '-5' if ft4 else '-8', '-d', '3', f], cwd=d)
            blocks += split(out, '<DecodeFinished>') or [[]]
            cpu += c
            rss = max(rss, r)
        rows['jt9 no memory'] = (blocks, cpu, rss)
    lib = os.environ.get('FT8_LIB_DECODE')
    if lib:
        blocks, cpu, rss = [], 0.0, 0.0
        for f in files:
            out, c, r = run([lib] + (['-ft4'] if ft4 else []) + [f])
            blocks.append(out.splitlines())
            cpu += c
            rss = max(rss, r)
        rows['ft8_lib'] = (blocks, cpu, rss)

    base = [texts(b) for b in rows['xng'][0]]
    print(f'{len(files)} periods, {seconds:.0f} s of audio')
    print(f'{"decoder":14} {"decodes":>8} {"with xng":>9} {"only here":>10} {"only xng":>9} {"CPU s":>8} {"x real time":>12} {"peak MiB":>9}')
    for name, (blocks, cpu, rss) in rows.items():
        sets = [texts(b) for b in blocks]
        if len(sets) != len(base):
            sys.exit(f'{name}: {len(sets)} periods of output for {len(files)} files')
        n = sum(len(s) for s in sets)
        both = sum(len(a & b) for a, b in zip(sets, base))
        mine = sum(len(b - a) for a, b in zip(sets, base))
        print(f'{name:14} {n:8} {both:9} {n - both:10} {mine:9} {cpu:8.1f} {seconds / cpu:12.1f} {rss:9.0f}')
        if show and name != 'xng':
            for f, a, b in zip(files, sets, base):
                for t in sorted(a - b):
                    print(f'  {name} only  {os.path.basename(f)}  {t}')
                for t in sorted(b - a):
                    print(f'  xng only  {os.path.basename(f)}  {t}')


if __name__ == '__main__':
    main()
