import os, subprocess, sys, time, statistics, json
orig, rust, root, out = sys.argv[1:5]
sizes = [1000, 3000, 10000, 30000, 100000, 200000]
env = dict(os.environ, GIT_CONFIG_GLOBAL='/dev/null', GIT_CONFIG_SYSTEM='/dev/null',
           GIT_AUTHOR_NAME='t', GIT_AUTHOR_EMAIL='t@t', GIT_COMMITTER_NAME='t', GIT_COMMITTER_EMAIL='t@t')
def git(*a): subprocess.run(['git', '-C', root, *a], check=True, env=env, stdout=subprocess.DEVNULL)
os.makedirs(root, exist_ok=True)
subprocess.run(['git', 'init', '-q', '--object-format=sha1', '-b', 'main', root], check=True, env=env)
FLAGS = '-s -1 -u -1 -d -1 -c -1 -m -1 -t 22'.split()
def daemon(exe, n):
    p = subprocess.Popen([exe, '-v', 'FATAL'] + FLAGS, stdin=subprocess.PIPE, stdout=subprocess.PIPE, cwd='/', env=env)
    def q():
        t = time.perf_counter()
        p.stdin.write(b'id\x1f' + root.encode() + b'\x1e'); p.stdin.flush()
        buf = b''
        while not buf.endswith(b'\x1e'): buf += os.read(p.stdout.fileno(), 65536)
        return (time.perf_counter() - t) * 1000, buf
    first, resp = q()
    hot = [q()[0] for _ in range(n)]
    p.kill(); p.wait()
    return first, statistics.median(hot), resp
def git_status(n):
    ts = []
    for _ in range(n):
        t = time.perf_counter(); git('status', '--porcelain'); ts.append((time.perf_counter() - t) * 1000)
    return statistics.median(ts)
have, results = 0, []
for size in sizes:
    for i in range(have, size):
        d = f'{root}/d{i // 10000}/m{(i // 500) % 20}/l{(i // 25) % 20}'
        if i % 25 == 0: os.makedirs(d, exist_ok=True)
        with open(f'{d}/f{i % 25}.txt', 'w') as f: f.write(f'{i % 97}\n')
    have = size
    git('add', '-A'); git('commit', '-q', '-m', f'{size} files')
    time.sleep(1.2); git('status')           # refresh the index so nothing is "racy"
    time.sleep(2.5)                          # let directory mtimes age past the untracked cache's distrust window
    n = 21 if size <= 30000 else 9
    row = {'files': size}
    for name, exe in (('orig', orig), ('rust', rust)):
        daemon(exe, 2)                       # warm the filesystem cache
        first, hot, resp = daemon(exe, n)
        row[name + '_first'], row[name + '_hot'] = first, hot
        row[name + '_resp'] = resp.decode(errors='replace').split('\x1f')[9:14]
    row['git_status'] = git_status(7 if size <= 30000 else 5)
    # One modified and one untracked file: the scan can't be skipped but nothing stops it early either with -1 limits.
    results.append(row); print(row, flush=True)
    json.dump(results, open(out, 'w'), indent=1)
