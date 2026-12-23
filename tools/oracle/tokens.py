"""Integrator-owned: do not edit. usage: python3 -I tools/oracle/tokens.py <sqlglot checkout>"""

import os
import random
import subprocess
import sys

sys.dont_write_bytecode = True
ref = sys.argv[1]
sys.path.insert(0, ref)
from sqlglot.tokens import Tokenizer  # noqa: E402

fixtures = os.path.join(ref, "tests", "fixtures")
cases = []
for name in ("identity.sql", "pretty.sql", "optimizer/optimizer.sql", "optimizer/tpc-ds/tpc-ds.sql"):
    with open(os.path.join(fixtures, name), encoding="utf-8") as f:
        text = f.read()
    cases += [c.strip() for c in (text.split(";") if name != "identity.sql" else text.split("\n")) if c.strip()]
random.seed(7)
atoms = ["a", "1", " ", "\n", "\r", "\t", "'", '"', "`", "\\", "--", "/*", "*/", "/*+", "#", "{{", "}}", "{%", "%}",
         ".", "e", "+", "-", "x'", "0x", "0b", "n'", "r'", "$", "$$", ":", "::", "?", "@", "SELECT", "GROUP", "BY",
         "é", "中", "_", "(", ")", ";", "=", "<", ">", "!", "|", "&", "SHOW", "BEGIN"]
cases += ["".join(random.choice(atoms) for _ in range(random.randint(1, 12))) for _ in range(30000)]


def hx(s):
    return s.encode().hex()


def expected(sql):
    try:
        tokens = Tokenizer().tokenize(sql)
    except Exception:
        return "ERROR"
    return " ".join(
        f"{t.token_type.name},{hx(t.text)},{t.line},{t.col},{t.start},{t.end},{':'.join(hx(c) for c in t.comments)}"
        for t in tokens
    )


run = subprocess.run(
    ["cargo", "run", "-q", "--release", "-p", "ferrosql-core", "--example", "dump_tokens"],
    input="".join(hx(c) + "\n" for c in cases),
    capture_output=True,
    text=True,
    env={**os.environ, "RUSTC_WRAPPER": ""},
)
if run.returncode:
    sys.exit(f"dump_tokens failed:\n{run.stderr[-4000:]}")
got = run.stdout.split("\n")[: len(cases)]
bad = [(c, e, g) for c, g in zip(cases, got) if (e := expected(c)) != g]
print(f"{len(cases) - len(bad)}/{len(cases)} match, {len(bad)} mismatches")
for c, e, g in sorted(bad, key=lambda x: len(x[0]))[:8]:
    e_t, g_t = e.split(" "), g.split(" ")
    i = next((i for i, (x, y) in enumerate(zip(e_t, g_t)) if x != y), min(len(e_t), len(g_t)))
    print(f"- input {c[:200]!r}\n    token {i}: python {e_t[i:i + 2]}\n             rust   {g_t[i:i + 2]}")
sys.exit(1 if bad else 0)
