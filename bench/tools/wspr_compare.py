#!/usr/bin/env python3
"""Decode a set of WSPR recordings with xng and with WSJT-X's wsprd, and
print decode counts, overlap, CPU time and peak memory.

usage: wspr_compare.py [--list] [--dial MHZ] XNG_EXAMPLE WAV_OR_DIR...

Each WAV is one two-minute period (12 kHz, 16-bit mono) named
YYMMDD_HHMM.wav, so that sorting gives time order. Every decoder gets the
files in that order and keeps what it learnt from earlier periods (wsprd its
callsign hash table, xng that and the messages it has heard).

wsprd is run, never linked, at three settings: default, `-d` (deeper
search) and `-d -o 4` (deeper search plus ordered-statistics decoding).

Both decoders are also run with that memory off, to compare the decoding of
a period on its own: xng with `--no-history`, wsprd with `-H` (no hash
table) in a fresh directory for every file. `<...>` and a resolved
`<CALL>` count as the same message.
"""
import os, re, shutil, subprocess, sys, tempfile

LINE = re.compile(r'^(\d{4})\s+(-?\d+)\s+(-?[\d.]+)\s+([\d.]+)\s+(-?\d+)\s+(.*?)\s*(\[.*\])?\s*$')


def run(cmd, cwd=None):
    """Run cmd; return (stdout, cpu seconds, peak resident MiB)."""
    p = subprocess.Popen(cmd, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    out = p.stdout.read().decode(errors='replace')
    _, status, ru = os.wait4(p.pid, 0)
    if status != 0:
        sys.exit(f'{cmd[0]} failed with status {status}')
    return out, ru.ru_utime + ru.ru_stime, ru.ru_maxrss / 1024.0


def split(out):
    """Per-period dicts of message text -> (snr, trailing note)."""
    blocks, cur = [], {}
    for l in out.splitlines():
        if l.startswith('<DecodeFinished>'):
            blocks.append(cur)
            cur = {}
            continue
        m = LINE.match(l)
        if m:
            text = re.sub(r'<[^>]*>', '<>', re.sub(r'\s+', ' ', m.group(6)).strip())
            cur[text] = (int(m.group(2)), m.group(7) or '')
    return blocks


def main():
    args = sys.argv[1:]
    show = '--list' in args
    dial = '14.0956'
    if '--dial' in args:
        i = args.index('--dial')
        dial = args[i + 1]
        del args[i:i + 2]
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
    seconds = len(files) * 120.0
    rows = {}
    for name, extra in (('xng', []), ('xng live', ['--live']), ('xng no memory', ['--no-history'])):
        out, cpu, rss = run([xng, '-v', '-f', dial] + extra + files)
        rows[name] = (split(out), cpu, rss)
    if shutil.which('wsprd'):
        for name, extra in (('wsprd', []), ('wsprd -d', ['-d']), ('wsprd -d -o 4', ['-d', '-o', '4'])):
            blocks, cpu, rss = [], 0.0, 0.0
            # wsprd keeps its hash table and scratch files where it runs.
            with tempfile.TemporaryDirectory() as d:
                for f in files:
                    out, c, r = run(['wsprd', '-f', dial] + extra + [f], cwd=d)
                    blocks += split(out) or [{}]
                    cpu += c
                    rss = max(rss, r)
            rows[name] = (blocks, cpu, rss)
        for name, extra in (('wsprd', []), ('wsprd -d', ['-d']), ('wsprd -d -o 4', ['-d', '-o', '4'])):
            blocks, cpu, rss = [], 0.0, 0.0
            for f in files:
                with tempfile.TemporaryDirectory() as d:
                    out, c, r = run(['wsprd', '-H', '-f', dial] + extra + [f], cwd=d)
                blocks += split(out) or [{}]
                cpu += c
                rss = max(rss, r)
            rows[name + ', no memory'] = (blocks, cpu, rss)

    base = rows['xng'][0]
    aided = sum(1 for b in base for v in b.values() if 'hist' in v[1])
    print(f'{len(files)} periods, {seconds:.0f} s of audio; {aided} of xng\'s decodes are repeats found from memory')
    print(f'{"decoder":24} {"decodes":>8} {"with xng":>9} {"only here":>10} {"only xng":>9} {"CPU s":>8} {"x real time":>12} {"peak MiB":>9}')
    for name, (blocks, cpu, rss) in rows.items():
        if len(blocks) != len(base):
            sys.exit(f'{name}: {len(blocks)} periods of output for {len(files)} files')
        n = sum(len(b) for b in blocks)
        both = sum(len(set(a) & set(b)) for a, b in zip(blocks, base))
        mine = sum(len(set(b) - set(a)) for a, b in zip(blocks, base))
        print(f'{name:24} {n:8} {both:9} {n - both:10} {mine:9} {cpu:8.1f} {seconds / cpu:12.1f} {rss:9.0f}')
        if show and not name.startswith('xng'):
            for f, a, b in zip(files, blocks, base):
                for t in sorted(set(a) - set(b)):
                    print(f'  {name} only  {os.path.basename(f)}  {t}')
                for t in sorted(set(b) - set(a)):
                    print(f'  xng only  {os.path.basename(f)}  {t}  {b[t][1]}')


if __name__ == '__main__':
    main()
