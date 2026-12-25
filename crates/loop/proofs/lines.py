"""Proves `lines_meet` in src/warnings.rs for every pair of u32 ranges that `check` accepts.

    pip install z3-solver
    python crates/loop/proofs/lines.py

The formulas below repeat the Rust code. Change them together.
"""

import sys
import z3


def u32(name):
    return z3.BitVec(name, 32)


def accepted(first, last):
    """`valid` in `check`, src/state.rs."""
    return z3.And(z3.UGE(first, 1), z3.UGE(last, first - 1))


def lines_meet(a, b):
    a, b = (a[0] - 1, a[1]), (b[0] - 1, b[1])
    return z3.If(
        z3.Or(a[0] == a[1], b[0] == b[1]),
        z3.And(z3.ULE(a[0], b[1]), z3.ULE(b[0], a[1])),
        z3.And(z3.ULT(a[0], b[1]), z3.ULT(b[0], a[1])),
    )


a, b = (u32("a0"), u32("a1")), (u32("b0"), u32("b1"))
line = u32("line")
given = z3.And(accepted(*a), accepted(*b))
inserts = lambda r: r[1] == r[0] - 1
within = lambda n, r: z3.And(z3.ULE(r[0], n), z3.ULE(n, r[1]))
shared = z3.Exists([line], z3.And(within(line, a), within(line, b)))
# An insertion after line n touches lines n and n + 1, and so meets a change to either.
beside = lambda i, r: z3.And(z3.ULE(r[0] - 1, i[1]), z3.ULE(i[1], r[1]))

claims = {
    "accepted ranges never underflow": z3.And(z3.UGE(a[0], 1), z3.UGE(b[0], 1)),
    "the order of the threads does not matter": lines_meet(a, b) == lines_meet(b, a),
    "a change meets itself": lines_meet(a, a),
    "two changes meet exactly when they share a line": z3.Implies(
        z3.And(z3.Not(inserts(a)), z3.Not(inserts(b))), lines_meet(a, b) == shared
    ),
    "an insertion meets exactly the changes beside it": z3.Implies(
        z3.And(inserts(a), z3.Not(inserts(b))), lines_meet(a, b) == beside(a, b)
    ),
    "two insertions meet exactly at the same place": z3.Implies(
        z3.And(inserts(a), inserts(b)), lines_meet(a, b) == (a[0] == b[0])
    ),
}

failed = False
for name, claim in claims.items():
    solver = z3.Solver()
    solver.set("timeout", 50_000)
    solver.add(given, z3.Not(claim))
    answer = solver.check()
    failed |= answer != z3.unsat
    print("proved " if answer == z3.unsat else answer, name, solver.model() if answer == z3.sat else "")
sys.exit(failed)
