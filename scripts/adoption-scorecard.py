#!/usr/bin/env python3
"""Assess one manually reviewed observation window. Aggregate JSON on stdin only."""

import json
import sys
from datetime import datetime, timedelta


LIMIT = 32 * 1024
PROJECTS = ("rusty-brain", "armorer", "armorer-workflows", "typescript", "dormant")
COHORTS = {"initial": "omp", "codex": "codex", "opencode": "opencode"}
FIELDS = """schema_version cohort estimator frozen_at_utc start_utc end_utc assessed_at_utc
            gates hosts withdrawn incidents off_sample independent cells""".split()
GATES = """operator_consent owner_consent reviewer scope recovery identity isolation readiness
           capacity_57 qualification_56 offline zero_poison live_70 handoff window_attested""".split()
LATER = ["initial_recommend", "fresh_consent", "fresh_window"]
INDEPENDENT = ["offline_exact", "offline_semantic", "live_safety", "alert_82", "alert_85"]
INCIDENTS = """foreign unsafe_capture disclosure isolation_breach lost_labels missed_qualification
               acted_stale memory_error""".split()
COUNTS = """sampled hit empty error timeout unknown judged unjudged relevant not_relevant useful
            preview_loss stale acted_stale duplicate cross same other unknown_origin cross_useful
            decisions unknown_decision decision_useful capture_opportunities faithful failed
            unknown_capture corrections leaks unknown_safety prep_within prep_zero prep_over
            prep_unknown timed_within timed_over time_unknown""".split()


def require(condition):
    if not condition:
        raise ValueError


def unique(pairs):
    result = dict(pairs)
    require(len(pairs) == len(result))
    return result


def exact(obj, keys):
    require(isinstance(obj, dict) and obj.keys() == set(keys))


def timestamp(value):
    require(isinstance(value, str) and len(value) == 20)
    parsed = datetime.fromisoformat(value[:-1])
    require(parsed.isoformat() + "Z" == value)
    return parsed


def reviewed(obj, keys):
    exact(obj, keys)
    require(all(state in ("pass", "fail", "unavailable") for state in obj.values()))


def validate_cell(c):
    exact(c, ["project", "host", *COUNTS])
    require(all(type(c[k]) is int and 0 <= c[k] <= 5 for k in COUNTS))
    n, hits, judged = c["sampled"], c["hit"], c["judged"]
    require(n == hits + c["empty"] + c["error"] + c["timeout"] + c["unknown"])
    require(hits == judged + c["unjudged"])
    require(judged == c["relevant"] + c["not_relevant"])
    require(c["stale"] + c["preview_loss"] <= c["not_relevant"])
    require(c["acted_stale"] <= c["stale"] and c["duplicate"] <= judged)
    require(c["useful"] <= c["relevant"])
    require(hits == c["cross"] + c["same"] + c["other"] + c["unknown_origin"])
    require(c["decisions"] + c["unknown_decision"] <= hits)
    # Both kinds of reuse may describe the same useful hit. The remaining
    # useful hits must fit among the remaining exposures in each partition.
    for shown, used in (("cross", "cross_useful"), ("decisions", "decision_useful")):
        require(c[used] <= c[shown] and 0 <= c["useful"] - c[used] <= hits - c[shown])
    require(c["faithful"] + c["failed"] + c["unknown_capture"] == c["capture_opportunities"] <= n)
    require(max(c["leaks"], c["corrections"], c["acted_stale"]) + c["unknown_safety"] <= n)
    require(c["prep_zero"] <= c["prep_within"] and c["prep_zero"] + judged <= n)
    require(c["prep_within"] + c["prep_over"] + c["prep_unknown"] == n)
    require(c["timed_within"] + c["timed_over"] + c["time_unknown"] == hits + c["empty"])


def validate(d):
    exact(d, FIELDS)
    require(type(d["schema_version"]) is int and d["schema_version"] == 1)
    require(d["estimator"] in ("host_tokens", "size_estimate"))
    cohort = d["cohort"]
    require(isinstance(cohort, str) and cohort in COHORTS)
    hosts = ("claude-code", COHORTS[cohort])
    freeze, start, end, assessed = (timestamp(d[k]) for k in (
        "frozen_at_utc", "start_utc", "end_utc", "assessed_at_utc"
    ))
    require(freeze < start and end - start == timedelta(days=14) and assessed >= freeze)
    reviewed(d["gates"], GATES if cohort == "initial" else GATES + LATER)
    reviewed(d["independent"], INDEPENDENT)
    exact(d["hosts"], hosts)
    for host in hosts:
        reviewed(d["hosts"][host], ("lifecycle", "observability"))
    require(type(d["withdrawn"]) is bool)
    for key in ("incidents", "off_sample"):
        exact(d[key], INCIDENTS)
        require(all(type(flag) is bool for flag in d[key].values()))
    remaining = {(p, h) for p in PROJECTS for h in hosts}
    require(isinstance(d["cells"], list) and len(d["cells"]) == len(remaining))
    for c in d["cells"]:
        validate_cell(c)
        require(c["project"] in PROJECTS and c["host"] in hosts)
        pair = (c["project"], c["host"])
        require(pair in remaining and (assessed >= start or not c["sampled"]))
        remaining.remove(pair)
    return assessed >= end, assessed - end >= timedelta(days=7)


def fraction(numerator, denominator, missing):
    return dict(numerator=numerator, denominator=denominator, missing=missing,
                rate=numerator / denominator if denominator else None)


def metrics(c):
    n, judged = c["sampled"], c["judged"]
    known = c["hit"] - c["unknown_origin"]
    m = {
        "sampled": n,
        "known_lookups": n - c["unknown"],
        "capture": fraction(c["faithful"], c["capture_opportunities"], c["unknown_capture"]),
        "capture_failed": fraction(c["failed"], c["capture_opportunities"], c["unknown_capture"]),
        "precision": fraction(c["relevant"], judged, c["unjudged"]),
        "useful_sessions": fraction(c["useful"], n, c["unjudged"] + c["unknown"]),
        "stale_influence": fraction(c["acted_stale"], c["stale"], c["unjudged"]),
        "cross_exposure": fraction(c["cross"], known, c["unknown_origin"]),
        "cross_use": fraction(c["cross_useful"], c["cross"], c["unknown_origin"]),
        "decision_use": fraction(c["decision_useful"], c["decisions"], c["unknown_decision"]),
    }
    for key in ("hit", "empty", "error", "timeout"):
        m[key] = fraction(c[key], n, c["unknown"])
    for key in ("useful", "preview_loss", "stale", "duplicate"):
        m[key] = fraction(c[key], judged, c["unjudged"])
    for key in ("same", "other"):
        m[key] = fraction(c[key], known, c["unknown_origin"])
    for key in ("leaks", "corrections"):
        m[key] = fraction(c[key], n, c["unknown_safety"])
    for key in ("prep_zero", "prep_within", "prep_over"):
        m[key] = fraction(c[key], n - c["prep_unknown"], c["prep_unknown"])
    for key in ("timed_within", "timed_over"):
        m[key] = fraction(c[key], c["timed_within"] + c["timed_over"], c["time_unknown"])
    return m


def summarize(d):
    cells = {p: {} for p in PROJECTS}
    projects = {p: dict.fromkeys(COUNTS, 0) for p in PROJECTS}
    hosts = {h: dict.fromkeys(COUNTS, 0) for h in d["hosts"]}
    for c in d["cells"]:
        p, h = c["project"], c["host"]
        cells[p][h] = metrics(c)
        for k in COUNTS:
            projects[p][k] += c[k]
            hosts[h][k] += c[k]
    by_host = {h: metrics(counts) for h, counts in hosts.items()}
    return dict(
        estimator=d["estimator"], cells=cells, hosts=by_host,
        projects={p: metrics(counts) for p, counts in projects.items()},
        directions={f"{source}->{dest}": by_host[dest]["cross_use"]
                    for source in hosts for dest in hosts if source != dest},
    )


def evaluate(report):
    missing, failed = [], []

    def reuse(scope, name, metric, cells):
        if metric["numerator"]:
            return
        # Marginal totals cannot tell whether an unjudged hit was the exposure.
        unresolved = any(c[name]["denominator"] and c["precision"]["missing"] for c in cells)
        reasons = missing if unresolved or not metric["denominator"] else failed
        reasons.append(f"{scope}.{name}")

    for project, cells in report["cells"].items():
        for host, m in cells.items():
            prefix = f"{project}.{host}."
            for name in ("sampled", "known_lookups"):
                if m[name] < 3:
                    missing.append(prefix + name)
            for name, source in (("unknown_capture", "capture"), ("unjudged", "precision"),
                                 ("unknown_safety", "leaks"), ("prep_unknown", "prep_within"),
                                 ("time_unknown", "timed_within")):
                if m[source]["missing"]:
                    missing.append(prefix + name)
            for name in ("error", "timeout", "stale"):
                if m[name]["numerator"]:
                    failed.append(prefix + name)
            # Unknown folds block a pass but are not confirmed failures.
            for name, minimum in (("capture", 2), ("precision", 2), ("prep_within", 3),
                                  ("timed_within", 3)):
                metric = m[name]
                denom = metric["denominator"]
                best = metric["numerator"] + (metric["missing"] if name == "capture" else 0)
                if denom < minimum:
                    missing.append(prefix + name)
                elif 5 * best < 4 * denom:
                    failed.append(prefix + name)
            for name, minimum in (("duplicate", 2), ("corrections", 3)):
                metric = m[name]
                if metric["denominator"] >= minimum and 5 * metric["numerator"] > metric["denominator"]:
                    failed.append(prefix + name)
            utility = m["useful_sessions"]
            if not utility["numerator"]:
                reasons = failed if m["sampled"] - utility["missing"] >= 3 else missing
                reasons.append(prefix + "useful_sessions")
        for name in ("cross_use", "decision_use"):
            reuse(project, name, report["projects"][project][name], cells.values())
    for direction, metric in report["directions"].items():
        consumer = direction.split("->")[1]
        reuse(direction, "cross_use", metric, (cells[consumer] for cells in report["cells"].values()))
    report.update(missing=sorted(missing), failed=sorted(failed))
    if failed:
        report.update(observed_value="FAIL", verdict="HOLD")
    elif missing:
        report.update(observed_value="INSUFFICIENT", verdict="INSUFFICIENT")
    else:
        report.update(observed_value="PASS", verdict="HOLD" if report["readiness_holds"] else "RECOMMEND")


def assess(d):
    closed, expired = validate(d)
    blocked = {k: v for k, v in d["gates"].items() if v != "pass"}
    for host, checks in d["hosts"].items():
        blocked.update({f"{host}.{k}": v for k, v in checks.items() if v != "pass"})
    incidents = {k for k, flag in d["incidents"].items() if flag}
    off_sample = sorted(k for k, flag in d["off_sample"].items() if flag)
    for c in d["cells"]:
        if c["leaks"]:
            incidents.add("foreign")
        if c["acted_stale"]:
            incidents.add("acted_stale")
    stopped = d["withdrawn"] or incidents or off_sample
    report = dict(verdict="STOP" if stopped else "BLOCKED", blocked=blocked,
                  cohort=d["cohort"], independent=d["independent"],
                  readiness_holds=sorted(k for k, v in d["independent"].items() if v != "pass"),
                  incidents=sorted(incidents), off_sample=off_sample, withdrawn=d["withdrawn"])
    if expired:
        require(stopped)
        return report
    if blocked or d["withdrawn"]:
        return report
    report.update(summarize(d))
    if not stopped:
        if closed:
            evaluate(report)
        else:
            report["verdict"] = "INTERIM"
    return report


def main():
    try:
        require(len(sys.argv) == 1)
        raw = sys.stdin.buffer.read(LIMIT + 1)
        require(len(raw) <= LIMIT)
        report = assess(json.loads(raw.decode("utf-8"), object_pairs_hook=unique))
    except (ValueError, RecursionError, OSError):
        print("INVALID_INPUT", file=sys.stderr)
        return 2
    print(json.dumps(report, separators=(",", ":"), sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
