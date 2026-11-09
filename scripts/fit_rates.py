#!/usr/bin/env python3
"""Fit Cursor's per-model token rates to a team usage export.

    python3 scripts/fit_rates.py ~/Downloads/team-usage-events-*.csv

Prints the `RATES` table for `src/spend.rs`, then how far the rounded rates
are from each billed row. Uses only on-demand rows with a numeric cost.

A model that saw under a million uncached input tokens can't pin its input
rate, so input is tied to the cache-write rate for that model. On the Oct 19
to Nov 8 2026 export that fits every row within a cent.
"""
import collections
import csv
import itertools
import sys

COLS = ["Input (w/o Cache Write)", "Input (w/ Cache Write)", "Cache Read", "Output Tokens"]
MIN_ROWS = 5
MIN_INPUT_MTOK = 1.0


def solve(a, b):
    """Gaussian elimination. None if singular."""
    n = len(b)
    m = [a[i][:] + [b[i]] for i in range(n)]
    for c in range(n):
        p = max(range(c, n), key=lambda i: abs(m[i][c]))
        if abs(m[p][c]) < 1e-12:
            return None
        m[c], m[p] = m[p], m[c]
        for i in range(n):
            if i != c:
                f = m[i][c] / m[c][c]
                m[i] = [x - f * y for x, y in zip(m[i], m[c])]
    return [m[i][n] / m[i][i] for i in range(n)]


def least_squares(data, cols):
    a = [[sum(x[i] * x[j] for x, _ in data) for j in cols] for i in cols]
    b = [sum(x[i] * y for x, y in data) for i in cols]
    return solve(a, b)


def fit(data):
    """Rates for input, cache write, cache read, output in $ per M tokens."""
    if sum(x[0] for x, _ in data) < MIN_INPUT_MTOK:
        tied = [([x[0] + x[1], x[2], x[3]], y) for x, y in data]
        w = least_squares(tied, [0, 1, 2])
        return None if w is None else [w[0], w[0], w[1], w[2]]
    # Enough input to fit freely. Drop columns the model never used.
    used = [i for i in range(4) if any(x[i] for x, _ in data)]
    for k in range(len(used), 0, -1):
        for cols in itertools.combinations(used, k):
            w = least_squares(data, list(cols))
            if w is not None and min(w) >= 0:
                rates = [0.0] * 4
                for i, v in zip(cols, w):
                    rates[i] = v
                return rates
    return None


def main(path):
    by_model = collections.defaultdict(list)
    for r in csv.DictReader(open(path)):
        if r["Kind"] != "On-Demand" or not r["Cost"].replace(".", "").isdigit():
            continue
        by_model[r["Model"]].append(([int(r[c]) / 1e6 for c in COLS], float(r["Cost"])))

    print("// model, input, cache write, cache read, output")
    for model, data in sorted(by_model.items(), key=lambda kv: -sum(y for _, y in kv[1])):
        if len(data) < MIN_ROWS:
            print(f"// {model}: only {len(data)} rows, skipped")
            continue
        rates = fit(data)
        if rates is None:
            print(f"// {model}: no fit")
            continue
        rates = [round(v, 2) for v in rates]
        errs = [abs(sum(a * b for a, b in zip(rates, x)) - y) for x, y in data]
        billed = sum(y for _, y in data)
        print(
            f'    Rate {{ model: "{model}", input: {rates[0]}, cache_write: {rates[1]}, '
            f"cache_read: {rates[2]}, output: {rates[3]} }},"
        )
        print(
            f"//   {len(data)} rows, ${billed:.2f} billed, worst row off by ${max(errs):.3f}, "
            f"{sum(e > 0.01 for e in errs)} rows off by more than a cent"
        )


if __name__ == "__main__":
    main(sys.argv[1])
