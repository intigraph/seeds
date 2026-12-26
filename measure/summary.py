"""Print the CPU table of the alternating runs: median and spread, old and new."""
import re
import statistics as st
import sys

rows = {}
meta = {}
for line in open(sys.argv[1], encoding="utf-8"):
    m = re.match(
        r"(old|new) RUN (text|json) cpu_us=(\d+) selection_us=(\d+) scans=(\d+) rows=(\d+) hash=(\w+)",
        line,
    )
    if not m:
        continue
    side, mode, cpu, sel, scans, n, digest = m.groups()
    rows.setdefault((mode, side), []).append((int(cpu) / 1000, int(sel) / 1000))
    meta.setdefault((mode, side), set()).add((int(scans), int(n), digest))

print("| mode | build | runs | CPU ms median | min | max | IQR | selection ms median | scans, rows, hash |")
print("|---|---|---|---|---|---|---|---|---|")
for (mode, side), values in sorted(rows.items(), reverse=True):
    cpu = sorted(v[0] for v in values)
    q = st.quantiles(cpu, n=4)
    print(
        f"| {mode} | {side} | {len(cpu)} | {st.median(cpu):.1f} | {cpu[0]:.1f} | {cpu[-1]:.1f} "
        f"| {q[0]:.1f}-{q[2]:.1f} | {st.median(v[1] for v in values):.1f} | {sorted(meta[mode, side])} |"
    )
ok = True
for mode in ("text", "json"):
    old, new = (rows.get((mode, s), []) for s in ("old", "new"))
    if len(old) < 10 or len(new) < 10:
        print(f"{mode}: too few runs ({len(old)}, {len(new)})")
        ok = False
        continue
    ratio = st.median(v[0] for v in new) / st.median(v[0] for v in old)
    same = {m[1:] for m in meta[mode, "old"]} == {m[1:] for m in meta[mode, "new"]}
    print(f"RATIO {mode} new/old={ratio:.3f} same_output={same}")
    ok = ok and same
sys.exit(0 if ok else 1)
