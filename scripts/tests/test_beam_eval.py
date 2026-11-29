"""Authored BEAM artifact contracts. No network, credentials, or model calls."""
import argparse
import contextlib
import copy
import io
import json
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest import mock

M = runpy.run_path(str(Path(__file__).resolve().parents[1] / "beam-eval.py"))


class BeamPipelineTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.export = self.root / "export"
        self.export.mkdir()
        self.questions, cases = [], []
        for ability in M["ABILITIES"]:
            for qi in range(2):
                qid = f"1/{ability}/{qi}"
                question = f"What is the release month? {qi}"
                self.questions.append(dict(question_id=qid, conversation_id="1", ability=ability,
                                           question_index=qi, question=question,
                                           rubric=["GOLD_ONLY"] * (1 if qi == 0 else 3)))
                for arm in M["ARMS"]:
                    context = "" if arm == "no_memory" else "[user] Release is September."
                    cases.append(dict(case_id=f"{qid}/{arm}", conversation_id="1", ability=ability,
                                      question_index=qi, question=question, arm=arm, context=context,
                                      context_sha256=M["digest"](context.encode())))
        M["write_lines"](self.export / "contexts.jsonl", cases)
        M["write_json"](self.export / "grading.json", self.questions)
        M["write_json"](self.export / "conversations.json", [])
        (self.export / "judge_prompt.txt").write_text("Criterion: <rubric_item>\nResponse: <llm_response>")
        M["seal"](self.export, "run.json", dict(schema_version=1, complete=True, semantic_embeddings=False,
                  arms=list(M["ARMS"]), cases=len(cases), questions=len(self.questions),
                  dataset={"conversations": [{"id": "1"}]}),
                  ["contexts.jsonl", "grading.json", "conversations.json", "judge_prompt.txt"])

    def plan(self, diagnostic=True):
        out = self.root / "plan"
        args = argparse.Namespace(export=self.export, out=out, allow_diagnostic=diagnostic,
                                  reader_model="offline-reader", judge_model="offline-judge",
                                  reader_max_tokens=100, judge_max_tokens=100, max_cost_usd=0)
        with contextlib.redirect_stdout(io.StringIO()):
            M["plan"](args)
        return out

    def response_rows(self, jobs, text="September"):
        return [dict(job_id=j["job_id"], request_sha256=j["request_sha256"],
                     model=j["settings"]["model"], status="ok", text=text) for j in jobs]

    def judges(self, plan):
        readers = M["read_lines"](plan / "reader-jobs.jsonl")
        responses = self.root / "readers.jsonl"
        M["write_lines"](responses, self.response_rows(readers))
        out = self.root / "judges"
        with contextlib.redirect_stdout(io.StringIO()):
            M["judges"](argparse.Namespace(plan=plan, responses=responses, out=out))
        return out

    def judge_responses(self, judges):
        jobs = M["read_lines"](judges / "judge-jobs.jsonl")
        rows = self.response_rows(jobs)
        for j, row in zip(jobs, rows):
            qi, arm = j["case_id"].rsplit("/", 2)[1:]
            score = (1 if qi == "0" else 0) if arm == "rusty_brain" else 0.5
            row["text"] = json.dumps({"score": score, "reason": "Authored fixture only."})
        return rows

    def report(self, judges, rows):
        responses = self.root / "scores.jsonl"
        M["write_lines"](responses, rows)
        out = self.root / "report.json"
        with contextlib.redirect_stdout(io.StringIO()):
            M["report"](argparse.Namespace(judges=judges, responses=responses, out=out,
                                          bootstrap_iterations=100))
        return M["read_json"](out)

    def test_all_four_arms_exclude_gold_from_reader_and_include_question_in_judge(self):
        plan = self.plan()
        jobs = M["read_lines"](plan / "reader-jobs.jsonl")
        self.assertEqual(len(jobs), 80)
        self.assertNotIn("GOLD_ONLY", json.dumps(jobs))
        judges = self.judges(plan)
        judge_jobs = M["read_lines"](judges / "judge-jobs.jsonl")
        self.assertEqual(len(judge_jobs), 160)
        for j in judge_jobs:
            self.assertIn("GOLD_ONLY", j["prompt"]["user"])
            self.assertIn("QUESTION TO EVALUATE", j["prompt"]["user"])
            self.assertNotIn("rusty_brain", json.dumps(j["prompt"]), "judge prompt has no arm identity")

    def test_question_macro_mean_and_paired_bootstrap_not_criterion_pooling(self):
        judges = self.judges(self.plan())
        result = self.report(judges, self.judge_responses(judges))
        self.assertEqual(result["artifact_role"], "nonsemantic_plumbing_only")
        self.assertEqual(result["arms"]["rusty_brain"]["mean"], 0.5)  # pooled criteria would be 0.25
        self.assertEqual(result["arms"]["rusty_brain"]["per_ability"]["event_ordering"], 0.5)
        self.assertEqual(result["native_paired_deltas"]["bm25"]["mean"], 0)
        self.assertEqual(result["native_paired_deltas"]["bm25"]["conversation_clusters"], 1)

    def test_diagnostic_export_cannot_silently_become_a_quality_plan(self):
        with self.assertRaisesRegex(ValueError, "non-semantic"):
            self.plan(False)

    def test_tampered_export_is_rejected(self):
        with (self.export / "contexts.jsonl").open("a") as f:
            f.write("{}\n")
        with self.assertRaisesRegex(ValueError, "hash mismatch"):
            self.plan()

    def test_missing_duplicate_wrong_model_and_stale_responses_are_rejected(self):
        jobs = M["read_lines"](self.plan() / "reader-jobs.jsonl")
        rows = self.response_rows(jobs)
        bad_variants = [rows[:-1], rows + [rows[0]]]
        for key, value in (("model", "wrong"), ("request_sha256", "stale"),
                           ("status", "error"), ("text", "")):
            variant = copy.deepcopy(rows)
            variant[0][key] = value
            bad_variants.append(variant)
        for i, bad in enumerate(bad_variants):
            p = self.root / f"bad-{i}.jsonl"
            M["write_lines"](p, bad)
            with self.subTest(i=i), self.assertRaises(ValueError):
                M["responses"](p, jobs)

    def test_missing_judgment_does_not_produce_a_partial_headline(self):
        judges = self.judges(self.plan())
        with self.assertRaisesRegex(ValueError, "missing"):
            self.report(judges, self.judge_responses(judges)[:-1])
        self.assertFalse((self.root / "report.json").exists())

    def test_boolean_score_and_unparseable_json_fail_closed(self):
        judges = self.judges(self.plan())
        rows = self.judge_responses(judges)
        rows[0]["text"] = json.dumps({"score": True, "reason": "invalid type"})
        with self.assertRaisesRegex(ValueError, "invalid criterion"):
            self.report(judges, rows)

    def test_existing_plan_and_report_are_never_overwritten(self):
        self.plan()
        with self.assertRaises(FileExistsError):
            self.plan()

    def test_unsafe_download_paths_rejected_without_network(self):
        manifest = self.root / "manifest.json"
        M["write_json"](manifest, dict(repository="https://github.com/mohammadtavakoli78/BEAM",
                          revision="a" * 40, conversations=[dict(id="../escape")]))
        with self.assertRaisesRegex(ValueError, "unsafe conversation"):
            M["fetch"](argparse.Namespace(manifest=manifest, data=self.root, embedding_cache=None))

    def test_embedding_cache_prepares_the_hf_hub_commit_reference(self):
        data = self.root / "data"
        data.mkdir()
        (data / "judge_prompt.txt").write_text("fixture prompt")
        manifest = self.root / "inputs.json"
        M["write_json"](manifest, dict(repository="https://github.com/mohammadtavakoli78/BEAM",
                          revision="a" * 40, conversations=[],
                          judge_prompt_sha256=M["digest"](b"fixture prompt")))
        cache = self.root / "models"
        with mock.patch.dict(M["fetch"].__globals__, {"put_download": mock.Mock()}) as _:
            with contextlib.redirect_stdout(io.StringIO()):
                M["fetch"](argparse.Namespace(manifest=manifest, data=data, embedding_cache=cache))
        refs = list(cache.glob("models--*/refs/*"))
        self.assertEqual(len(refs), 1)
        self.assertEqual(refs[0].read_text(), refs[0].name)


    def test_lines_survive_unicode_line_separators(self):
        rows = [{"text": "a\u2028b\u2029c\u0085d"}, {"text": "plain"}]
        path = self.root / "rows.jsonl"
        M["write_lines"](path, rows)
        self.assertEqual(M["read_lines"](path), rows)


if __name__ == "__main__":
    unittest.main()
