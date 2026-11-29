#!/usr/bin/env python3
"""Writes golden.jsonl (v1) and golden-v2.jsonl beside this file from tools/use-bench/rq_score.py itself: the cases below,
each scored by its `score()`, and the aggregate main() would print for them (k=10). src/recall_quality.rs is held to v2
(`the_port_agrees_with_rq_score`), so a change to either side's arithmetic fails until both agree again.

v2 (8 Nov 2026, Gauge and Lens through Rocky): a page is de-duplicated by id before scoring, a repeated id counting once
at its first place (v1 counted it at every place: cov 2.0 for ["g0","g0","x"]). Until rq_score.py's score() does that
itself, this generator de-duplicates before calling it; once it does, both paths give the same file.

  python3 -I crates/oracle-server/tests/data/recall-quality/make_golden.py     # from the repo root
"""
import importlib.util, json, os, statistics, sys

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("rq_score", os.path.join(here, "../../../../../tools/use-bench/rq_score.py"))
rq = importlib.util.module_from_spec(spec); spec.loader.exec_module(rq)

page = lambda n, at=(): [("g%d" % at.index(i)) if i in at else "x%d" % i for i in range(n)]
cases = [
    (page(10, (0,)), ["g0"], 10),              # first: cov 1, ndcg 1
    (page(10, (1,)), ["g0"], 10),              # second
    (page(10, (2,)), ["g0"], 10),
    (page(10, (5,)), ["g0"], 10),
    (page(10, (9,)), ["g0"], 10),              # last on the page
    (page(10), ["g0"], 10),                    # off the page
    ([], ["g0"], 10),                          # empty page
    (page(3, (2,)), ["g0"], 10),               # a short page
    (page(10, (0, 4)), ["g0", "g1"], 10),      # two needs, both found
    (page(10, (3,)), ["g0", "g1", "g2"], 10),  # three needs, one found
    (page(5, (0, 1)), ["g0", "g1", "g9"], 2),  # more needs than the page (k < |N|)
    (["g0", "g0", "x"], ["g0"], 10),           # a repeated id counts at every place, as score() counts it
]
def dedup(ids):
    seen = set()
    return [x for x in ids if not (x in seen or seen.add(x))]

def write(name, score):
    rows = [{"ids": ids, "need": need, "k": k, "score": score(ids, need, k)} for ids, need, k in cases]
    res = [r["score"] for r in rows if r["k"] == 10]
    n = len(res)
    m = lambda key: round(statistics.mean(x[key] for x in res), 4)
    agg = {"set": "golden", "cases": n, "k": 10, "cov": m("cov"), "ndcg": m("ndcg"), "density": m("density"), "rq": m("rq"),
           "hit_at_1": round(sum(1 for x in res if x["first_rank"] == 1) / n, 4),
           "any_found": round(sum(1 for x in res if x["found"] > 0) / n, 4)}
    with open(os.path.join(here, name), "w") as f:
        for r in rows: f.write(json.dumps(r) + "\n")
        f.write(json.dumps({"_agg": agg}) + "\n")
    print("wrote", name, len(rows), "cases and the aggregate", json.dumps(agg))

dedups = rq.score(["g", "g"], ["g"], 10)["cov"] == 1.0
if not dedups:
    write("golden.jsonl", rq.score)   # v1 is the scorer as it was; regenerated only while it still counts repeats
write("golden-v2.jsonl", rq.score if dedups else (lambda ids, need, k: rq.score(dedup(ids), need, k)))
