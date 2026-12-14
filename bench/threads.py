"""Measures how a warm request scales with the number of scan threads.

Creates a clean repository of 200,000 files (if it doesn't exist yet) and times warm requests to
both daemons at several thread counts. The original takes its thread count from -t; the port is
pinned with GITSTATUS_RS_SCAN_THREADS, because it treats -t as an upper bound.

Usage: threads.py <original gitstatusd> <this gitstatusd> <repo dir> <out.json> [threads...]
"""
import json, os, statistics, subprocess, sys, time

orig, rust, root, out = sys.argv[1:5]
threads = [int(t) for t in sys.argv[5:]] or [1, 2, 4, 8, 16]
FILES = 200000
env = dict(os.environ, GIT_CONFIG_GLOBAL='/dev/null', GIT_CONFIG_SYSTEM='/dev/null',
           GIT_AUTHOR_NAME='t', GIT_AUTHOR_EMAIL='t@t', GIT_COMMITTER_NAME='t', GIT_COMMITTER_EMAIL='t@t')

if not os.path.isdir(os.path.join(root, '.git')):
    git = lambda *a: subprocess.run(['git', '-C', root, *a], check=True, env=env, stdout=subprocess.DEVNULL)
    os.makedirs(root, exist_ok=True)
    git('init', '-q', '--object-format=sha1', '-b', 'main', '.')
    for i in range(FILES):
        d = f'{root}/d{i // 10000}/m{(i // 500) % 20}/l{(i // 25) % 20}'
        if i % 25 == 0: os.makedirs(d, exist_ok=True)
        with open(f'{d}/f{i % 25}.txt', 'w') as f: f.write(f'{i % 97}\n')
    git('add', '-A'); git('commit', '-q', '-m', 'files')
    time.sleep(1.2); git('status')    # refresh the index so nothing is "racy"
    time.sleep(2.5)                   # let directory mtimes age past the untracked cache's distrust window

def warm(exe, t, extra_env):
    p = subprocess.Popen([exe, '-v', 'FATAL', '-s', '-1', '-u', '-1', '-d', '-1', '-c', '-1', '-m', '-1', '-t', str(t)],
                         stdin=subprocess.PIPE, stdout=subprocess.PIPE, cwd='/', env=dict(env, **extra_env))
    def q():
        start = time.perf_counter()
        p.stdin.write(b'id\x1f' + root.encode() + b'\x1e'); p.stdin.flush()
        buf = b''
        while not buf.endswith(b'\x1e'): buf += os.read(p.stdout.fileno(), 65536)
        return (time.perf_counter() - start) * 1000
    for _ in range(3): q()
    times = [q() for _ in range(11)]
    p.kill(); p.wait()
    return round(statistics.median(times), 1)

results = []
for t in threads:
    row = {'threads': t,
           'orig': warm(orig, t, {}),
           'rust': warm(rust, max(t, 1), {'GITSTATUS_RS_SCAN_THREADS': str(t)})}
    results.append(row); print(row, flush=True)
    json.dump(results, open(out, 'w'), indent=1)
