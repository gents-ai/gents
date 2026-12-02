"""Checks of the real WebAssembly build that the case files and the native tests cannot see,
run through `gents config pack plugin run` against the installed pack (scripts/test-pack.sh runs it).

    GENTS=<gents binary> PACK_HOME=<home with the pack installed> python3 tools/wasm_check.py [rounds]

1. Damaged inputs: every small committed fixture is damaged (fixed seed) and queried; each outcome
   is a result or one plain sentence, never a trap, a panic or a memory-budget kill.
2. The output limit: 3 MB of rows beside a 1000-row Markdown table come back inside 4 MiB.
3. A table at the column cap answers `SELECT *` in well under the wall clock.
4. A folder of large workbooks beside a CSV answers a query on the CSV without reading them.
5. Saving with output never replaces an existing file without overwrite, and concurrent saves to
   one name publish exactly one file and leave no temporary file behind.
"""
import glob
import json
import os
import random
import shutil
import subprocess
import sys
import tempfile
import time
import zipfile
from concurrent.futures import ThreadPoolExecutor

GENTS = os.environ.get("GENTS", "gents")
HOME = os.environ["PACK_HOME"]
FIXTURES = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "tests", "fixtures")
OUTPUT_LIMIT = 4 * 1024 * 1024
failures = []


def run(folder, request, timeout=900):
    """One plugin call; (exit code, stdout, stderr, seconds).

    Backtraces are off: with RUST_BACKTRACE set, gents appends its own stack to a plain failure,
    and those frames (std::panicking::catch_unwind under main) read as a crash to plain_failure.
    A real panic still prints `panicked at`."""
    start = time.time()
    p = subprocess.run(
        [GENTS, "config", "pack", "plugin", "run", "data_tables", "--home", HOME, "--bind-dir", folder,
         "--input", json.dumps(request)],
        capture_output=True, text=True, timeout=timeout,
        env=dict(os.environ, RUST_BACKTRACE="0", RUST_LIB_BACKTRACE="0"))
    return p.returncode, p.stdout, p.stderr, time.time() - start


def fail(what):
    failures.append(what)
    print("FAIL", what, flush=True)


def damage(rng, data):
    b = bytearray(data)
    if not b:
        return bytes([rng.randrange(256)])
    kind = rng.randrange(5)
    if kind == 0:
        for _ in range(1 + rng.randrange(8)):
            b[rng.randrange(len(b))] ^= 1 << rng.randrange(8)
    elif kind == 1:
        del b[rng.randrange(len(b)):]
    elif kind == 2:
        i = rng.randrange(len(b))
        b[i:i] = bytes(rng.randrange(256) for _ in range(1 + rng.randrange(16)))
    elif kind == 3:
        i = rng.randrange(len(b))
        n = 1 + rng.randrange(32)
        b[i:i + n] = bytes([rng.choice([0, 255])]) * len(b[i:i + n])
    else:
        i = rng.randrange(len(b))
        chunk = b[i:i + 1 + rng.randrange(64)]
        at = rng.randrange(len(b))
        b[at:at] = chunk
    return bytes(b)


def plain_failure(code, err):
    """A failed call is acceptable when the plugin ended it with its own sentence (gents reports
    it as `<plugin> failed: data_tables: <sentence>`) and the host reports no crash."""
    bad = ("trap", "panick", "unreachable", "memory budget", "wall clock", "Traceback")
    return code != 0 and "failed: data_tables: " in err and not any(w in err for w in bad)


def check_damaged_fixture(case):
    name, round_number, data = case
    stem = name.rsplit(".", 1)[0]
    requests = ({"mode": "tables"}, {"sql": f"SELECT * FROM {stem} LIMIT 20"},
                {"mode": "describe", "sample_rows": 100})
    errors = []
    with tempfile.TemporaryDirectory() as folder:
        with open(os.path.join(folder, name), "wb") as fixture:
            fixture.write(data)
        for request in requests:
            code, _, err, _ = run(folder, request, timeout=300)
            if code != 0 and not plain_failure(code, err):
                errors.append(f"damaged {name} round {round_number} {request}: exit {code}: {err.strip()[-300:]}")
    return len(requests), errors


def fuzz(rounds):
    files = [f for pat in ("formats/*", "hostile/*") for f in sorted(glob.glob(os.path.join(FIXTURES, pat)))
             if os.path.isfile(f) and os.path.getsize(f) < 400_000]
    rng = random.Random(20261005)

    def cases():
        for path in files:
            name = os.path.basename(path)
            with open(path, "rb") as fixture:
                data = fixture.read()
            for round_number in range(rounds):
                yield name, round_number, damage(rng, data)

    runs = 0
    with ThreadPoolExecutor(4) as pool:
        for count, errors in pool.map(check_damaged_fixture, cases()):
            runs += count
            for error in errors:
                fail(error)
    print(f"damaged inputs: {runs} runs", flush=True)


def output_limit():
    d = tempfile.mkdtemp()
    with open(os.path.join(d, "t.csv"), "w") as f:
        f.write(",".join(f"c{c}" for c in range(10)) + "\n")
        for r in range(7000):
            f.write(",".join(f"c{c}-{r:0>44}" for c in range(10)) + "\n")
    code, out, err, secs = run(d, {"sql": "SELECT * FROM t", "max_rows": 100000, "max_bytes": 3000000,
                                   "markdown_rows": 1000})
    # gents prints the result indented; the host's limit is on the plugin's own compact output.
    compact = 0
    if code != 0:
        fail(f"output limit: exit {code}: {err.strip()[-300:]}")
    else:
        raw = json.loads(out)
        r = raw["response"]
        compact = len(json.dumps(raw, separators=(",", ":"), ensure_ascii=False).encode())
        if list(raw.keys()) != ["response"]:
            fail(f"output limit: unexpected top-level keys {list(raw.keys())}")
        elif compact > OUTPUT_LIMIT:
            fail(f"output limit: {compact} bytes")
        elif not r["rows"] or "next" not in r:
            fail("output limit: expected a full first page with a cursor")
    print(f"output limit: {compact} bytes in {secs:.1f}s", flush=True)
    shutil.rmtree(d)


def wide_table():
    code, out, err, secs = run(os.path.join(FIXTURES, "wide"), {"sql": "SELECT * FROM ok"})
    if code != 0:
        fail(f"wide table: exit {code}: {err.strip()[:200]}")
    elif len(json.loads(out)["response"]["columns"]) != 2000:
        fail("wide table: expected 2000 columns")
    elif secs > 120:
        fail(f"wide table: SELECT * took {secs:.0f}s")
    print(f"wide table: SELECT * over 2000 columns in {secs:.1f}s", flush=True)


def workbooks():
    """Eight hard links of one workbook with 240 MiB of shared strings, beside a small CSV."""
    d = tempfile.mkdtemp()
    open(os.path.join(d, "small.csv"), "w").write("x\n1\n2\n")
    book = os.path.join(d, "book00.xlsx")
    ns = 'xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"'
    with zipfile.ZipFile(book, "w", zipfile.ZIP_DEFLATED, compresslevel=1) as z:
        z.writestr("[Content_Types].xml", "<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"/>")
        z.writestr("xl/workbook.xml", f'<workbook {ns} xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="S" sheetId="1" r:id="rId1"/></sheets></workbook>')
        z.writestr("xl/_rels/workbook.xml.rels", '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="worksheet" Target="worksheets/sheet1.xml"/></Relationships>')
        z.writestr("xl/worksheets/sheet1.xml", f'<worksheet {ns}><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c></row></sheetData></worksheet>')
        with z.open("xl/sharedStrings.xml", "w", force_zip64=True) as s:
            s.write(f'<sst {ns}>'.encode())
            for start in range(0, 3_200_000, 20_000):
                s.write("".join(f"<si><t>string number {i:010d} with some padding text</t></si>"
                                for i in range(start, start + 20_000)).encode())
            s.write(b"</sst>")
    for i in range(1, 8):
        os.link(book, os.path.join(d, f"book{i:02d}.xlsx"))
    code, out, err, secs = run(d, {"sql": "SELECT * FROM small"})
    if code != 0:
        fail(f"workbooks: exit {code}: {err.strip()[:200]}")
    elif json.loads(out)["response"]["rows"] != [[1], [2]]:
        fail("workbooks: wrong rows")
    elif secs > 60:
        fail(f"workbooks: a query on the CSV took {secs:.0f}s")
    print(f"workbooks: query beside 8 large workbooks in {secs:.1f}s", flush=True)
    shutil.rmtree(d)


def saves():
    d = tempfile.mkdtemp()
    open(os.path.join(d, "t.csv"), "w").write("x\n1\n2\n")
    open(os.path.join(d, "kept.csv"), "w").write("theirs\n")
    code, _, err, _ = run(d, {"sql": "SELECT * FROM t", "output": "kept.csv"})
    if code == 0 or "already exists" not in err or open(os.path.join(d, "kept.csv")).read() != "theirs\n":
        fail(f"saves: an existing file was not kept: exit {code}: {err.strip()[-200:]}")
    with ThreadPoolExecutor(4) as pool:
        codes = [c for c, _, _, _ in pool.map(
            lambda _: run(d, {"sql": "SELECT * FROM t", "output": "same.parquet"}), range(4))]
    left = sorted(n for n in os.listdir(d) if n.startswith("."))
    if codes.count(0) != 1 or left:
        fail(f"saves: concurrent saves exited {codes} and left {left}")
    print(f"saves: kept an existing file; 4 concurrent saves exited {sorted(codes)}", flush=True)
    shutil.rmtree(d)


def shared_shape_with_charts():
    """Live cross-pack check: data_tables and charts share the response envelope, and a live
    data_tables result passed unchanged as charts data draws."""
    charts_dir = os.path.normpath(
        os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "..", "charts")
    )
    if not os.path.isfile(os.path.join(charts_dir, "manifest.json")):
        fail(f"shared shape: sibling charts pack not found at {charts_dir}")
        return
    d = tempfile.mkdtemp()
    charts_home = tempfile.mkdtemp()
    try:
        open(os.path.join(d, "sales.csv"), "w").write("region,units\nnorth,15\nsouth,10\n")
        code, out, err, _ = run(d, {"sql": "SELECT region, units FROM sales ORDER BY region"})
        if code != 0:
            fail(f"shared shape: data_tables exit {code}: {err.strip()[-200:]}")
            return
        dt_out = json.loads(out)
        if sorted(dt_out.keys()) != ["response"] or not isinstance(dt_out["response"], dict):
            fail(f"shared shape: data_tables top-level keys {sorted(dt_out.keys())}")
            return
        if not os.path.isfile(os.path.join(charts_dir, "plugins", "charts.afb")):
            b = subprocess.run(
                [GENTS, "config", "pack", "build", charts_dir, "--out", os.path.join(charts_home, "charts.pack")],
                capture_output=True, text=True, timeout=600)
            if b.returncode != 0:
                fail(f"shared shape: building charts failed: {b.stderr.strip()[-200:]}")
                return
        init = subprocess.run([GENTS, "init", "--home", charts_home], capture_output=True, text=True, timeout=120)
        if init.returncode != 0:
            fail(f"shared shape: init failed: {init.stderr.strip()[-200:]}")
            return
        inst = subprocess.run(
            [GENTS, "config", "pack", "install", charts_dir, "--home", charts_home,
             "--grant-authority"],
            capture_output=True, text=True, timeout=120)
        if inst.returncode != 0:
            fail(f"shared shape: installing charts failed: {inst.stderr.strip()[-200:]}")
            return
        chart_req = {"chart": "bar", "x": "region", "y": ["units"], "data": dt_out}
        cp = subprocess.run(
            [GENTS, "config", "pack", "plugin", "run", "charts", "--home", charts_home,
             "--input", json.dumps(chart_req)],
            capture_output=True, text=True, timeout=120,
            env=dict(os.environ, RUST_BACKTRACE="0", RUST_LIB_BACKTRACE="0"))
        if cp.returncode != 0:
            fail(f"shared shape: charts exit {cp.returncode}: {cp.stderr.strip()[-200:]}")
            return
        ch_out = json.loads(cp.stdout)
        if sorted(ch_out.keys()) != ["parts", "response"] or not isinstance(ch_out["response"], dict):
            fail(f"shared shape: charts top-level keys {sorted(ch_out.keys())}")
            return
        s = ch_out["response"]["series"][0]
        if (ch_out["response"]["chart"], s["points"], s["min"], s["max"]) != ("bar", 2, 10.0, 15.0):
            fail(f"shared shape: unexpected chart series {s}")
            return
        print("shared shape: data_tables and charts share response envelope and chain unchanged", flush=True)
    finally:
        shutil.rmtree(d, ignore_errors=True)
        shutil.rmtree(charts_home, ignore_errors=True)


fuzz(int(sys.argv[1]) if len(sys.argv) > 1 else 2)
output_limit()
wide_table()
workbooks()
saves()
shared_shape_with_charts()
print(f"{len(failures)} failures")
sys.exit(1 if failures else 0)
