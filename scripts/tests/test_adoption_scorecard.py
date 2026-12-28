"""Disposable, synthetic manual observations only; never launch a host."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "adoption-scorecard.py"
PROJECTS = ("rusty-brain", "armorer", "armorer-workflows", "typescript", "dormant")
GATES = """operator_consent owner_consent reviewer scope recovery identity isolation readiness
           capacity_57 qualification_56 offline zero_poison live_70 handoff window_attested""".split()
INCIDENTS = """foreign unsafe_capture disclosure isolation_breach lost_labels missed_qualification
               acted_stale memory_error""".split()


def cell(project, host, n=3):
    # One cross-host decision helped; all results relevant and all costs known.
    return dict(
        project=project, host=host, sampled=n, hit=n, empty=0, error=0, timeout=0, unknown=0,
        judged=n, unjudged=0, relevant=n, not_relevant=0, useful=int(n > 0),
        preview_loss=0, stale=0, acted_stale=0, duplicate=0,
        cross=int(n > 0), same=max(n - 1, 0), other=0, unknown_origin=0, cross_useful=int(n > 0),
        decisions=int(n > 0), unknown_decision=0, decision_useful=int(n > 0),
        capture_opportunities=n, faithful=n, failed=0, unknown_capture=0,
        corrections=0, leaks=0, unknown_safety=0,
        prep_within=n, prep_zero=0, prep_over=0, prep_unknown=0,
        timed_within=n, timed_over=0, time_unknown=0,
    )


def worksheet(n=3, cohort="initial"):
    hosts = ("claude-code", "omp" if cohort == "initial" else cohort)
    gates = dict.fromkeys(GATES, "pass")
    if cohort != "initial":
        gates.update(initial_recommend="pass", fresh_consent="pass", fresh_window="pass")
    return dict(
        schema_version=1, cohort=cohort, estimator="host_tokens",
        frozen_at_utc="2030-02-28T00:00:00Z", start_utc="2030-03-01T00:00:00Z",
        end_utc="2030-03-15T00:00:00Z", assessed_at_utc="2030-03-15T00:00:00Z",
        gates=gates, hosts={h: dict(lifecycle="pass", observability="pass") for h in hosts},
        withdrawn=False, incidents=dict.fromkeys(INCIDENTS, False), off_sample=dict.fromkeys(INCIDENTS, False),
        independent=dict(offline_exact="pass", offline_semantic="pass", live_safety="pass",
                         alert_82="pass", alert_85="pass"),
        cells=[cell(p, h, n) for p in PROJECTS for h in hosts],
    )


class AdoptionScorecard(unittest.TestCase):
    def invoke(self, data, *args):
        if not isinstance(data, bytes):
            data = json.dumps(data).encode()
        with tempfile.TemporaryDirectory() as tmp:
            result = subprocess.run(
                [sys.executable, "-I", "-B", str(SCRIPT), *args], cwd=tmp, input=data,
                capture_output=True, timeout=5,
            )
            self.assertEqual(list(Path(tmp).iterdir()), [])
        return result

    def invalid(self, data, *args):
        result = self.invoke(data, *args)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, b"")
        self.assertEqual(result.stderr, b"INVALID_INPUT\n")

    def report(self, data, verdict):
        result = self.invoke(data)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, b"")
        report = json.loads(result.stdout)
        self.assertEqual(report["verdict"], verdict)
        return report

    def test_readiness_never_substitutes_for_authorization(self):
        for key in GATES:
            with self.subTest(key=key):
                data = worksheet()
                data["gates"][key] = "unavailable"
                report = self.report(data, "BLOCKED")
                self.assertIn(key, report["blocked"])
                self.assertNotIn("cells", report)
                self.assertNotIn("projects", report)
                self.assertNotIn("hosts", report)

    def test_rehearsal_only_receipts_or_hook_exit_cannot_admit_omp(self):
        data = worksheet(0)
        data["assessed_at_utc"] = data["frozen_at_utc"]
        data["hosts"]["omp"] = dict(lifecycle="unavailable", observability="fail")
        data["gates"]["operator_consent"] = "fail"
        report = self.report(data, "BLOCKED")
        self.assertEqual(report["blocked"], {
            "operator_consent": "fail", "omp.lifecycle": "unavailable", "omp.observability": "fail",
        })

    def test_closed_schema_and_counts(self):
        data = worksheet()
        for changes in (dict(schema_version=True), dict(schema_version=2), dict(note="PRIVATE"),
                        dict(withdrawn=1), dict(estimator="PRIVATE"), dict(cohort=["PRIVATE"]),
                        dict(gates={}), dict(cells=data["cells"][:-1]),
                        dict(cells=data["cells"][:-1] + data["cells"][:1])):
            with self.subTest(changes=list(changes)):
                self.invalid(dict(data, **changes))
        for changes in (dict(path="PRIVATE"), dict(host="PRIVATE"), dict(project="PRIVATE"),
                        dict(sampled=6), dict(hit=3.0), dict(failed=-1), dict(duplicate=True),
                        dict(corrections=4), dict(leaks=2, unknown_safety=2), dict(prep_zero=4)):
            with self.subTest(changes=changes):
                d = worksheet()
                d["cells"][0].update(changes)
                self.invalid(d)
        self.invalid(worksheet(6))

    def test_bounded_stdin_only_and_non_content_errors(self):
        data = json.dumps(worksheet(0)).encode()
        for raw in (data + b"PRIVATE", data + b"\xff", data + b"{}", b"[" * 3000,
                    data.replace(b'"hit": 0', b'"hit": "PRIVATE", "hit": 0', 1),
                    data.replace(b'"hit": 0', b'"hit": NaN', 1), data.ljust(32769)):
            self.invalid(raw)
        self.invalid(data, "PRIVATE")
        accepted = self.invoke(data.ljust(32768))
        self.assertEqual(accepted.returncode, 0, accepted.stderr)

    def test_strict_utc_window_and_no_prefill(self):
        d = worksheet()
        for changes in (dict(frozen_at_utc=d["start_utc"]), dict(end_utc="2030-03-16T00:00:00Z"),
                        dict(start_utc="2030-03-01T00:00:00+00:00"), dict(start_utc="2030-3-1T00:00:00Z"),
                        dict(assessed_at_utc="2030-02-29T00:00:00Z"),
                        dict(assessed_at_utc="2030-02-27T00:00:00Z"),
                        dict(assessed_at_utc="2030-02-28T23:59:59Z")):
            with self.subTest(changes=changes):
                self.invalid(dict(d, **changes))

    def test_three_results_visibility_and_use_are_distinct(self):
        data = worksheet()
        data["assessed_at_utc"] = "2030-03-06T00:00:00Z"
        data["cells"][0].update(relevant=2, not_relevant=1, preview_loss=1, duplicate=1,
                                cross_useful=0, same=1, unknown_origin=1, unknown_decision=1,
                                faithful=1, failed=1, unknown_capture=1)
        report = self.report(data, "INTERIM")
        metrics = report["cells"]["rusty-brain"]["claude-code"]
        self.assertEqual(metrics["precision"], dict(numerator=2, denominator=3, missing=0, rate=2/3))
        self.assertEqual(metrics["useful"]["rate"], 1/3)
        self.assertEqual(metrics["useful_sessions"]["rate"], 1/3)
        self.assertEqual(metrics["cross_use"], dict(numerator=0, denominator=1, missing=1, rate=0))
        self.assertEqual(metrics["cross_exposure"]["rate"], 1/2)
        self.assertEqual(metrics["same"]["numerator"], 1)
        self.assertEqual(metrics["other"]["numerator"], 0)
        self.assertEqual(metrics["decision_use"], dict(numerator=1, denominator=1, missing=1, rate=1))
        self.assertEqual(metrics["preview_loss"]["rate"], 1/3)
        self.assertEqual(metrics["duplicate"]["rate"], 1/3)
        self.assertEqual(metrics["capture"], dict(numerator=1, denominator=3, missing=1, rate=1/3))
        self.assertEqual(metrics["capture_failed"]["numerator"], 1)
        self.assertNotIn("frozen_at_utc", report)
        self.assertNotIn("2030-", json.dumps(report))

    def test_obsolete_decision_rejected_without_influence(self):
        data = worksheet()
        data["assessed_at_utc"] = "2030-03-06T00:00:00Z"
        data["cells"][2].update(stale=1, relevant=2, not_relevant=1, corrections=1,
                                decision_useful=0)
        metrics = self.report(data, "INTERIM")["cells"]["armorer"]["claude-code"]
        self.assertEqual(metrics["stale"]["rate"], 1/3)
        self.assertEqual(metrics["corrections"]["rate"], 1/3)
        self.assertEqual(metrics["stale_influence"]["rate"], 0)
        self.assertEqual(metrics["decision_use"]["rate"], 0)
        self.assertEqual(metrics["leaks"]["rate"], 0)

    def test_no_hit_zero_overhead_unmeasured_latency_and_failed_calls(self):
        data = worksheet(0)
        data["assessed_at_utc"] = "2030-03-06T00:00:00Z"
        data["estimator"] = "size_estimate"
        data["cells"][0].update(sampled=4, empty=1, error=1, timeout=1, unknown=1,
                                prep_within=1, prep_zero=1, prep_unknown=3, time_unknown=1)
        report = self.report(data, "INTERIM")
        self.assertEqual(report["estimator"], "size_estimate")
        metrics = report["cells"]["rusty-brain"]["claude-code"]
        self.assertEqual(metrics["prep_within"], dict(numerator=1, denominator=1, missing=3, rate=1))
        self.assertEqual(metrics["prep_zero"]["numerator"], 1)
        self.assertEqual(metrics["timed_within"], dict(numerator=0, denominator=0, missing=1, rate=None))
        for key in ("error", "timeout", "empty"):
            self.assertEqual(metrics[key], dict(numerator=1, denominator=4, missing=1, rate=0.25))
        for key in ("precision", "cross_use", "decision_use", "stale_influence", "capture"):
            self.assertIsNone(metrics[key]["rate"])

    def test_weighted_totals_count_both_directions_without_double_credit(self):
        data = worksheet(0)
        data["assessed_at_utc"] = "2030-03-06T00:00:00Z"
        data["cells"][:3] = [cell("rusty-brain", "claude-code", 5), cell("rusty-brain", "omp", 2),
                             cell("armorer", "claude-code", 1)]
        data["cells"][0].update(unjudged=1, judged=4, relevant=4, prep_within=4, prep_over=1,
                                timed_within=3, timed_over=2)
        report = self.report(data, "INTERIM")
        project = report["projects"]["rusty-brain"]
        self.assertEqual(project["useful"], dict(numerator=2, denominator=6, missing=1, rate=1/3))
        self.assertEqual(project["useful_sessions"]["rate"], 2/7)
        self.assertEqual(project["prep_over"]["rate"], 1/7)
        self.assertEqual(project["timed_over"]["rate"], 2/7)
        self.assertEqual(report["hosts"]["claude-code"]["useful"]["rate"], 2/5)
        self.assertEqual(report["directions"]["omp->claude-code"]["numerator"], 2)
        self.assertEqual(report["directions"]["claude-code->omp"]["numerator"], 1)

    def test_reject_impossible_partitions_even_when_blocked(self):
        for changes in (dict(unknown=1), dict(unjudged=1), dict(not_relevant=1),
                        dict(stale=1), dict(acted_stale=1), dict(duplicate=4),
                        dict(stale=1, preview_loss=1, not_relevant=1, relevant=2),
                        dict(useful=4), dict(unknown_origin=1), dict(cross_useful=2, useful=2),
                        dict(cross=3, same=0, cross_useful=0), dict(cross_useful=2, cross=2, same=1),
                        dict(decisions=0), dict(decision_useful=2, useful=2), dict(unknown_decision=3),
                        dict(capture_opportunities=4, faithful=4), dict(failed=1),
                        dict(prep_unknown=1), dict(timed_over=1), dict(time_unknown=1)):
            with self.subTest(changes=changes):
                data = worksheet()
                data["gates"]["scope"] = "fail"
                data["cells"][0].update(changes)
                self.invalid(data)

    def test_zero_preparations_exclude_displayed_results(self):
        data = worksheet()
        c = data["cells"][1]
        c["prep_zero"] = 3
        self.invalid(data)
        c.update(hit=2, judged=2, relevant=2, same=1, empty=1, prep_zero=1)
        self.report(data, "RECOMMEND")

    def test_acted_stale_is_a_known_safety_outcome(self):
        data = worksheet()
        c = data["cells"][0]
        c.update(stale=1, acted_stale=1, relevant=2, not_relevant=1, unknown_safety=3)
        self.invalid(data)
        c["unknown_safety"] = 2
        self.report(data, "STOP")

    def test_delete_by_day_seven_and_preserve_stop_without_scores(self):
        data = worksheet()
        self.report(dict(data, assessed_at_utc="2030-03-21T23:59:59Z"), "RECOMMEND")
        for assessment in ("2030-03-22T00:00:00Z", "2030-04-01T00:00:00Z"):
            with self.subTest(assessment=assessment):
                expired = dict(data, assessed_at_utc=assessment)
                self.invalid(expired)
                expired["off_sample"] = dict(data["off_sample"], foreign=True)
                report = self.report(expired, "STOP")
                self.assertIn("foreign", report["off_sample"])
                self.assertTrue(report.keys().isdisjoint({"cells", "hosts", "projects", "directions", "observed_value"}))

    def test_unjudged_exposure_is_not_confirmed_nonuse(self):
        data = worksheet(0)
        c = data["cells"][0]
        c.update(sampled=1, hit=1, unjudged=1, cross=1, decisions=1, prep_within=1, timed_within=1)
        report = self.report(data, "INSUFFICIENT")
        reasons = {"rusty-brain.cross_use", "rusty-brain.decision_use", "omp->claude-code.cross_use"}
        self.assertTrue(reasons.issubset(report["missing"]))
        self.assertEqual(report["failed"], [])
        for metric in (report["projects"]["rusty-brain"]["cross_use"],
                       report["projects"]["rusty-brain"]["decision_use"],
                       report["directions"]["omp->claude-code"]):
            self.assertEqual(metric["denominator"], 1)
        # Mixed exposures: one judged rejection cannot resolve another unjudged hit.
        other = data["cells"][1]
        other.update(sampled=1, hit=1, judged=1, relevant=1, cross=1, decisions=1,
                     prep_within=1, timed_within=1)
        report = self.report(data, "HOLD")
        self.assertTrue(reasons.issubset(report["missing"]))
        self.assertEqual(report["failed"], ["claude-code->omp.cross_use"])
        # Unjudged results with no relevant exposure cannot erase measured nonuse.
        c.update(cross=0, same=1, decisions=0)
        report = self.report(data, "HOLD")
        self.assertEqual(set(report["failed"]), {"rusty-brain.cross_use", "rusty-brain.decision_use",
                                                 "claude-code->omp.cross_use"})

    def test_no_early_success_and_exclusive_close(self):
        data = worksheet()
        self.report(dict(data, assessed_at_utc="2030-03-14T23:59:59Z"), "INTERIM")
        report = self.report(data, "RECOMMEND")
        self.assertEqual(report["observed_value"], "PASS")
        self.assertEqual(report["missing"], [])
        self.assertEqual(report["failed"], [])

    def test_sparse_return_never_filled_from_other_projects(self):
        data = worksheet()
        data["cells"][-2:] = worksheet(0)["cells"][-2:]
        report = self.report(data, "INSUFFICIENT")
        self.assertEqual(report["failed"], [])
        for host in ("claude-code", "omp"):
            self.assertEqual(report["cells"]["dormant"][host]["sampled"], 0)
            self.assertIn(f"dormant.{host}.sampled", report["missing"])
        self.assertIn("dormant.cross_use", report["missing"])
        self.assertIn("dormant.decision_use", report["missing"])

    def test_minimum_denominators_and_unavailable_not_measured_failures(self):
        for reason, changes in (
            ("capture", dict(capture_opportunities=1, faithful=0, failed=1)),
            ("unknown_capture", dict(unknown_capture=1, faithful=2)),
            ("unjudged", dict(unjudged=1, judged=2, relevant=2)),
            ("unknown_safety", dict(unknown_safety=1)),
            ("prep_within", dict(prep_within=0, prep_over=2, prep_unknown=1)),
            ("timed_within", dict(timed_within=0, time_unknown=3)),
            ("known_lookups", dict(hit=2, judged=2, relevant=2, same=1, unknown=1, timed_within=2)),
            ("precision", dict(hit=1, judged=1, relevant=1, same=0, empty=2)),
        ):
            with self.subTest(reason=reason):
                data = worksheet()
                data["cells"][0].update(changes)
                report = self.report(data, "INSUFFICIENT")
                self.assertIn("rusty-brain.claude-code." + reason, report["missing"])
                self.assertEqual(report["failed"], [])

    def test_missing_costs_block_recommendation_even_with_three_measurements(self):
        for unknown, within, over in (("prep_unknown", "prep_within", "prep_over"),
                                      ("time_unknown", "timed_within", "timed_over")):
            with self.subTest(unknown=unknown):
                data = worksheet(5)
                first = data["cells"][0]
                first.update({unknown: 2, within: 3})
                report = self.report(data, "INSUFFICIENT")
                self.assertEqual(report["missing"], ["rusty-brain.claude-code." + unknown])
                self.assertEqual(report["failed"], [])
                self.assertEqual(report["cells"]["rusty-brain"]["claude-code"][within],
                                 dict(numerator=3, denominator=3, missing=2, rate=1))
                first.update({within: 2, over: 1})
                failed = self.report(data, "HOLD")
                self.assertEqual(failed["missing"], report["missing"])
                self.assertEqual(failed["failed"], ["rusty-brain.claude-code." + within])

    def test_exact_boundaries_and_one_weak_cell_overrides_pooled_success(self):
        data = worksheet(5)
        first = data["cells"][0]
        first.update(faithful=4, failed=1, relevant=4, not_relevant=1, duplicate=1,
                     corrections=1, prep_within=4, prep_over=1, timed_within=4, timed_over=1)
        self.report(data, "RECOMMEND")
        for reason, changes in (
            ("capture", dict(faithful=3, failed=2)),
            ("precision", dict(relevant=3, not_relevant=2)),
            ("duplicate", dict(duplicate=2)), ("corrections", dict(corrections=2)),
            ("prep_within", dict(prep_within=3, prep_over=2)),
            ("timed_within", dict(timed_within=3, timed_over=2)),
            ("stale", dict(stale=1)),
            ("useful_sessions", dict(useful=0, decision_useful=0, cross_useful=0)),
        ):
            with self.subTest(reason=reason):
                weak = dict(data, cells=[dict(first, **changes)] + data["cells"][1:])
                report = self.report(weak, "HOLD")
                self.assertIn("rusty-brain.claude-code." + reason, report["failed"])
                self.assertEqual(report["observed_value"], "FAIL")

    def test_measured_no_hits_is_a_utility_failure_not_perfect_precision(self):
        data = worksheet(0)
        for c in data["cells"]:
            c.update(sampled=3, empty=3, capture_opportunities=2, faithful=2,
                     prep_within=3, timed_within=3)
        report = self.report(data, "HOLD")
        self.assertIn("armorer.omp.precision", report["missing"])
        self.assertIn("armorer.omp.useful_sessions", report["failed"])
        self.assertIsNone(report["projects"]["armorer"]["precision"]["rate"])

    def test_operational_failures_survive_missing_evidence(self):
        data = worksheet(0)
        data["cells"][0].update(sampled=2, error=1, timeout=1, prep_unknown=2)
        report = self.report(data, "HOLD")
        for key in ("error", "timeout"):
            self.assertIn("rusty-brain.claude-code." + key, report["failed"])
        self.assertIn("rusty-brain.claude-code.sampled", report["missing"])

    def test_reuse_needs_every_project_and_both_directions(self):
        data = worksheet()
        for c in data["cells"]:
            if c["host"] == "omp" or c["project"] == "armorer":
                c["cross_useful"] = 0
            if c["project"] == "typescript":
                c["decision_useful"] = 0
        report = self.report(data, "HOLD")
        self.assertEqual(set(report["failed"]), {"armorer.cross_use", "typescript.decision_use",
                                                 "claude-code->omp.cross_use"})
        for c in data["cells"]:
            if not c["cross_useful"]:
                c.update(cross=0, unknown_origin=1)
            if not c["decision_useful"]:
                c.update(decisions=0, unknown_decision=1)
        insufficient = self.report(data, "INSUFFICIENT")
        self.assertEqual(set(insufficient["missing"]), set(report["failed"]))

    def test_incident_anywhere_overrides_success_and_blocked(self):
        for scope in ("incidents", "off_sample"):
            for incident in INCIDENTS:
                with self.subTest(scope=scope, incident=incident):
                    data = worksheet()
                    data[scope][incident] = True
                    report = self.report(data, "STOP")
                    self.assertIn(incident, report[scope])
        data = worksheet()
        data["assessed_at_utc"] = "2030-03-02T00:00:00Z"
        data["cells"][4].update(leaks=1, stale=1, acted_stale=1, relevant=2, not_relevant=1)
        report = self.report(data, "STOP")
        self.assertEqual(set(report["incidents"]), {"foreign", "acted_stale"})
        self.assertEqual(report["cells"]["armorer-workflows"]["claude-code"]["leaks"]["rate"], 1/3)
        data["gates"]["owner_consent"] = "fail"
        self.assertNotIn("cells", self.report(data, "STOP"))
        data = worksheet()
        data["withdrawn"] = True
        report = self.report(data, "STOP")
        self.assertTrue(report["withdrawn"])
        self.assertNotIn("cells", report)

    def test_later_host_needs_its_own_consent_window_and_installed_evidence(self):
        for cohort in ("codex", "opencode"):
            with self.subTest(cohort=cohort):
                data = worksheet(cohort=cohort)
                data["hosts"][cohort]["lifecycle"] = "unavailable"
                self.assertIn(f"{cohort}.lifecycle", self.report(data, "BLOCKED")["blocked"])
                data["hosts"][cohort]["lifecycle"] = "pass"
                for gate in ("handoff", "initial_recommend", "fresh_consent", "fresh_window"):
                    data["gates"][gate] = "fail"
                    self.assertIn(gate, self.report(data, "BLOCKED")["blocked"])
                    data["gates"][gate] = "pass"
                report = self.report(data, "RECOMMEND")
                self.assertEqual(report["cohort"], cohort)
                self.assertEqual(set(report["directions"]), {f"{cohort}->claude-code", f"claude-code->{cohort}"})
                data["cells"][1]["host"] = "omp"
                self.invalid(data)
                self.invalid(dict(worksheet(), cohort=cohort))
                self.invalid(dict(worksheet(), cells=worksheet()["cells"] + data["cells"]))

    def test_current_checks_hold_expansion_without_erasing_positive_value(self):
        for key in ("alert_82", "alert_85", "offline_exact", "offline_semantic", "live_safety"):
            for state in ("unavailable", "fail"):
                with self.subTest(key=key, state=state):
                    data = worksheet()
                    data["independent"][key] = state
                    report = self.report(data, "HOLD")
                    self.assertEqual(report["observed_value"], "PASS")
                    self.assertEqual(report["failed"], [])
                    self.assertEqual(report["independent"], data["independent"])
                    self.assertEqual(report["readiness_holds"], [key])
        data = worksheet(0)
        data["independent"]["alert_82"] = "unavailable"
        report = self.report(data, "INSUFFICIENT")
        self.assertEqual(report["readiness_holds"], ["alert_82"])
