"""Renders the benchmark charts.

* Fills the static chart and table in scaling.html from scaling.json (macOS).
* Writes standalone images for the README: scaling.svg from scaling.json (macOS) and
  scaling-linux.svg from scaling-linux.json.

Usage: python3 bench/render_chart.py   (from the repository root)
"""
import json, re

W, H = 780, 394
ML, MR, MT, MB = 44, 178, 28, 44
X_MAX = 200000
SERIES = [('git_status', 'git status', 'git'), ('rust_hot', 'Rust port', 'rust'), ('orig_hot', 'Original gitstatusd', 'orig')]
ms = lambda v: f'{v:.1f}' if v < 10 else f'{round(v)}'


def chart(rows, y_max, y_step):
    """The plot itself: grid, axes, one line per series and a label at the end of each."""
    x = lambda v: round(ML + v / X_MAX * (W - ML - MR), 1)
    y = lambda v: round(H - MB - v / y_max * (H - MT - MB), 1)
    ticks = range(0, y_max + 1, y_step)
    s = ['<g class="grid">']
    for t in ticks:
        s.append(f'<line x1="{ML}" x2="{W - MR}" y1="{y(t)}" y2="{y(t)}"/>')
    s.append('</g>')
    for t in ticks:
        s.append(f'<text x="{ML - 8}" y="{y(t) + 4}" text-anchor="end">{t}</text>')
    s.append(f'<text x="{ML - 36}" y="{MT - 16}" class="note">ms per request</text>')
    for t in (0, 50000, 100000, 150000, 200000):
        s.append(f'<text x="{x(t)}" y="{H - MB + 18}" text-anchor="middle">{"0" if t == 0 else f"{t // 1000}K"}</text>')
    s.append(f'<text x="{x(X_MAX / 2)}" y="{H - 6}" text-anchor="middle">tracked files in the repository</text>')
    s.append(f'<line class="cross" id="cross" y1="{MT}" y2="{H - MB}"/>')
    for key, name, slot in SERIES:
        d = ' '.join(f'{"L" if i else "M"}{x(r["files"])} {y(r[key])}' for i, r in enumerate(rows))
        s.append(f'<g class="series"><path d="{d}" stroke="var(--series-{slot})"/>')
        for r in rows:
            s.append(f'<circle cx="{x(r["files"])}" cy="{y(r[key])}" r="4" fill="var(--series-{slot})"/>')
        last = rows[-1]
        s.append(f'</g><text x="{x(last["files"]) + 12}" y="{y(last[key]) + 4}" class="end-label">'
                 f'<tspan class="v">{ms(last[key])} ms</tspan><tspan dx="6">{name}</tspan></text>')
    return '\n      '.join(s)


def standalone(plot, machine):
    """An image that carries its own legend, colours and dark mode."""
    legend_h = 30
    legend, lx = [], ML - 36
    for name, slot, width in (('git status', 'git', 96), ('Rust port (gitoxide)', 'rust', 168),
                              ('Original gitstatusd (C++, libgit2 fork)', 'orig', 0)):
        legend.append(f'<rect x="{lx}" y="9" width="14" height="3" rx="1.5" fill="var(--series-{slot})"/>'
                      f'<text x="{lx + 22}" y="15" class="end-label">{name}</text>')
        lx += width
    return f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="-12 -10 {W + 44} {H + legend_h + 20}" width="{W + 44}" height="{H + legend_h + 20}"
     font-family="system-ui, -apple-system, 'Segoe UI', Roboto, sans-serif" role="img"
     aria-label="Milliseconds per status request against number of tracked files on {machine}, for git status, the original gitstatusd and the Rust port.">
  <style>
    svg {{ --surface-1: #ffffff; --text-primary: #191919; --text-secondary: #666666; --grid: #e8e8e8;
          --series-rust: #257de0; --series-orig: #f47230; --series-git: #00b894; }}
    @media (prefers-color-scheme: dark) {{
      svg {{ --surface-1: #191919; --text-primary: #efefef; --text-secondary: #9c9c9c; --grid: #303030;
            --series-rust: #338ced; --series-orig: #e76624; --series-git: #00a888; }}
    }}
    text {{ fill: var(--text-secondary); font-size: 12px; }}
    .end-label {{ fill: var(--text-primary); font-size: 12.5px; }}
    .end-label .v {{ font-weight: 600; }}
    .note {{ font-size: 11.5px; }}
    .grid line {{ stroke: var(--grid); stroke-width: 1; }}
    .series path {{ fill: none; stroke-width: 2; stroke-linejoin: round; stroke-linecap: round; }}
    .series circle {{ stroke: var(--surface-1); stroke-width: 2; }}
    .cross {{ display: none; }}
  </style>
  <rect x="-12" y="-10" width="100%" height="100%" fill="var(--surface-1)"/>
  {"".join(legend)}
  <text x="{ML - 36}" y="{H + legend_h - 6}" class="note">{machine}</text>
  <g transform="translate(0 {legend_h})">
      {plot}
  </g>
</svg>
'''


mac = json.load(open('bench/scaling.json'))
linux = json.load(open('bench/scaling-linux.json'))
mac_plot = chart(mac, 400, 100)

open('bench/scaling.svg', 'w').write(standalone(mac_plot, 'Apple M3 Pro, macOS'))
open('bench/scaling-linux.svg', 'w').write(standalone(chart(linux, 250, 50), 'Threadripper 2950X, Linux'))

# The interactive page shows the macOS numbers.
body = '\n        '.join(
    '<tr><td>{:,}</td>'.format(r['files'])
    + ''.join(f'<td>{r[k]:.1f}</td>' for k in ('git_status', 'rust_hot', 'orig_hot', 'rust_first', 'orig_first'))
    + '</tr>' for r in mac)
data = json.dumps([{'files': r['files'], 'git': r['git_status'], 'rust': r['rust_hot'], 'orig': r['orig_hot']} for r in mac])

p = 'bench/scaling.html'
html = open(p).read()
def fill(html, name, content):
    pat = re.compile(rf'(<!-- {name} -->).*?(<!-- /{name} -->)', re.S)
    assert pat.search(html), name
    return pat.sub(lambda m: f'{m.group(1)}\n      {content}\n      {m.group(2)}', html)
html = fill(html, 'chart', mac_plot)
html = fill(html, 'rows', body)
html = re.sub(r'const DATA = .*?;\n', lambda m: f'const DATA = {data};\n', html, count=1, flags=re.S)
open(p, 'w').write(html)
