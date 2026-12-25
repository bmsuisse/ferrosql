"""Hostile nesting ends in a result or a catchable error, never in a segfault.

Needs `ferrosql` importable. Every case runs in its own process, so a crash fails only that case.
"""

import subprocess
import sys
import unittest

CHILD = """
import sys, threading
import ferrosql as f
exp = f.expressions
N, T, STRICT = map(int, sys.argv[1:])

def nest(value, wrap):
    for _ in range(N):
        value = wrap(value)
    return value

# Built here: CPython itself may crash when a small thread drops nested lists.
DEEP_LIST = nest([1], lambda value: [value])

def body():
    CASE

def run():
    try:
        body()
    except (f.SqlglotError, ValueError, RecursionError):
        if STRICT:
            raise
    print("survived")

if T:
    threading.stack_size(T * 1024)
    thread = threading.Thread(target=run)
    thread.start()
    thread.join()
else:
    run()
"""

SQL = {
    "parens": "'SELECT ' + '(' * N + '1' + ')' * N",
    "case": "'SELECT ' + 'CASE WHEN 1 THEN ' * N + '1' + ' END' * N",
    "subquery": "'SELECT * FROM ' + '(SELECT * FROM ' * N + 't' + ')' * N",
    "not": "'SELECT ' + 'NOT ' * N + 'x'",
    "negate": "'SELECT ' + '- ' * N + 'x'",
    "function": "'SELECT ' + 'f(' * N + '1' + ')' * N",
    "bracket": "'SELECT x' + '[0' * N + ']' * N",
    "array": "'SELECT ' + '[' * N + '1' + ']' * N",
    "struct": "'SELECT ' + '{a:' * N + '1' + '}' * N",
    "map": "'SELECT ' + 'MAP {1:' * N + '1' + '}' * N",
    "interval": "'SELECT ' + 'INTERVAL ' * N + \"'1' DAY\"",
    "type": "'SELECT CAST(x AS ' + 'ARRAY<' * N + 'INT' + '>' * N + ')'",
    "and": "'SELECT ' + ' AND '.join(['x'] * N)",
    "dot": "'SELECT ' + '.'.join(['a'] * N)",
    "cast": "'SELECT x' + '::INT' * N",
    "comment": "'SELECT ' + '/* ' * N + '1' + ' */' * N + ' 1'",
}

API = {
    "tree": "e = nest(exp.Literal.number(1), lambda v: exp.Neg(this=v)); e.copy() == e; hash(e); e.dump(); e.sql()",
    "optimize": "f.optimizer.optimize(f.parse_one('SELECT ' + 'EXISTS(SELECT ' * min(N, 40) + '1' + ')' * min(N, 40)))",
    "cycle": "e = f.parse_one('NOT x'); e.set('this', e)",
    "lists": "exp.convert(DEEP_LIST)",
}


class TestDeepNesting(unittest.TestCase):
    def check(self, case, levels, thread, strict=False):
        run = subprocess.run(
            [sys.executable, "-c", CHILD.replace("CASE\n", case + "\n"), str(levels), str(thread), str(int(strict))],
            capture_output=True,
            text=True,
            timeout=300,
        )
        self.assertEqual((run.returncode, run.stdout.strip()), (0, "survived"), run.stderr[-500:])

    def test_hostile_sql(self):
        for name, sql in SQL.items():
            for levels, thread in [(1000, 0), (20_000, 512)]:
                with self.subTest(name, levels=levels, thread=thread):
                    self.check(f"f.transpile({sql})", levels, thread)

    def test_depths_sqlglot_handles(self):
        # Beyond sqlglot's limit for each of these, and nothing may be raised.
        for name, sql in SQL.items():
            with self.subTest(name):
                self.check(f"f.transpile({sql})", 100, 512, strict=True)

    def test_api(self):
        for name, case in API.items():
            for levels, thread in [(100, 512), (5000, 512)]:
                with self.subTest(name, levels=levels):
                    self.check(case, levels, thread)


if __name__ == "__main__":
    unittest.main()
