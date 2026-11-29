"""Budget/transport contracts with fake provider results only."""
import json
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest import mock

M = runpy.run_path(str(Path(__file__).resolve().parents[1] / "beam-live.py"))


def job(model="deepseek-flash", kind="answer"):
    settings = {"model": model, "max_output_tokens": 1024, "retry_max_output_tokens": 2048}
    if model == "deepseek-flash":
        settings.update(thinking="enabled", reasoning_effort="high")
    if model == "claude-opus-5-5":
        settings.update(thinking="enabled", reasoning_effort="low")
    return M["M"]["job"](kind, "fixture", settings, {"system": "fixture", "user": "Reply READY"})


def deepseek(finish="stop"):
    return json.dumps({"model": "deepseek-flash", "id": "fixture",
                       "choices": [{"finish_reason": finish, "message": {"content": "READY", "reasoning_content": "PRIVATE_REASONING_SENTINEL"}}],
                       "usage": {"prompt_tokens": 20, "completion_tokens": 10}}).encode()


class LiveTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)

    def budget(self, ceiling=25):
        budget = M["Budget"](self.root / "ledger", "a" * 64, ceiling)
        self.addCleanup(budget.lockfile.close)
        return budget

    def test_payload_uses_exact_settings_and_no_arm_metadata(self):
        j = job()
        provider, body = M["payload"](j)
        self.assertEqual(provider, "deepseek")
        self.assertEqual(body["thinking"], {"type": "enabled"})
        self.assertEqual(body["reasoning_effort"], "high")
        self.assertNotIn("temperature", body)
        self.assertNotIn("case_id", body)
        provider, body = M["payload"](job("claude-opus-5-5", "judge"))
        self.assertEqual(provider, "anthropic")
        self.assertEqual(body["thinking"], {"type": "adaptive", "display": "omitted"})
        self.assertEqual(body["output_config"], {"effort": "low"})

    def test_opus_sampling_parameter_rejected_before_any_paid_dispatch(self):
        j = job("claude-opus-5-5", "judge")
        j["settings"]["temperature"] = 0
        with self.assertRaisesRegex(ValueError, "omitting temperature"):
            M["payload"](j)

    def test_opus_plan_without_thinking_is_rejected_not_silently_changed(self):
        j = job("claude-opus-5-5", "judge")
        del j["settings"]["thinking"], j["settings"]["reasoning_effort"]
        with self.assertRaisesRegex(ValueError, "cannot run with thinking disabled"):
            M["payload"](j)

    def test_private_reasoning_not_persisted_and_cost_rounds_up(self):
        provider, body = M["payload"](job())
        receipt = M["parse"](provider, body, deepseek())
        self.assertEqual(receipt["text"], "READY")
        self.assertNotIn("PRIVATE_REASONING", json.dumps(receipt))
        self.assertEqual(receipt["cost_micro_usd_upper_bound"], 18)

    def test_pro_judge_uses_the_pro_endpoint_and_peak_prices(self):
        j = job("deepseek-v4-pro", "judge")
        j["settings"].update(thinking="enabled", reasoning_effort="high")
        provider, body = M["payload"](j)
        self.assertEqual(provider, "deepseek_pro")
        self.assertEqual(body["model"], "deepseek-v4-pro")
        self.assertEqual(body["reasoning_effort"], "high")
        self.assertEqual(M["micro_cost"](provider, 20, 10), 66)

    def test_completed_request_is_resumed_without_another_paid_call(self):
        runner = M["Runner"](self.budget(), 0)
        with mock.patch.object(runner, "call", return_value=deepseek()) as call:
            result = runner.execute(job())
            self.assertEqual(runner.execute(job()), result)
            self.assertEqual(call.call_count, 1)
        self.assertEqual(runner.budget.used, 18)

    def test_missing_key_is_refused_before_any_reservation(self):
        with mock.patch.dict("os.environ", {}, clear=True):
            with self.assertRaisesRegex(ValueError, "DEEPSEEK_API_KEY is not set"):
                M["require_keys"]([job()])
        with mock.patch.dict("os.environ", {"DEEPSEEK_API_KEY": "fixture"}, clear=True):
            M["require_keys"]([job()])
        self.assertFalse((self.root / "ledger").exists())

    def test_budget_blocks_call_before_dispatch(self):
        runner = M["Runner"](self.budget(.000001), 0)
        with mock.patch.object(runner, "call") as call:
            with self.assertRaisesRegex(ValueError, "budget ceiling"):
                runner.execute(job())
            call.assert_not_called()

    def test_uncertain_failure_keeps_reservation_and_is_not_replayed(self):
        runner = M["Runner"](self.budget(), 0)
        with mock.patch.object(runner, "call", side_effect=TimeoutError()) as call:
            with self.assertRaises(TimeoutError):
                runner.execute(job())
            held = runner.budget.used
            self.assertGreater(held, 0)
            with self.assertRaisesRegex(ValueError, "attempt already exists"):
                runner.execute(job())
            self.assertEqual(call.call_count, 1)
            self.assertEqual(runner.budget.used, held)

    def test_uniform_length_retry_is_charged_and_retained(self):
        runner = M["Runner"](self.budget(), 0)
        with mock.patch.object(runner, "call", side_effect=[deepseek("length"), deepseek()]) as call:
            result = runner.execute(job())
        self.assertEqual(len(result["attempts"]), 2)
        self.assertEqual(runner.budget.used, 36)
        self.assertEqual(call.call_args_list[1].args[1]["max_tokens"], 2048)

    def test_length_receipt_resumes_at_the_declared_retry(self):
        runner = M["Runner"](self.budget(), 0)
        with mock.patch.object(runner, "call", side_effect=[deepseek("length"), TimeoutError()]):
            with self.assertRaises(TimeoutError):
                runner.execute(job())
        # Attempt 0 has a receipt; attempt 1 is reservation-only and stays blocked.
        with mock.patch.object(runner, "call") as call:
            with self.assertRaisesRegex(ValueError, "attempt already exists"):
                runner.execute(job())
            call.assert_not_called()

    def test_interrupted_length_receipt_continues_without_repaying(self):
        runner = M["Runner"](self.budget(), 0)
        j = job()
        with mock.patch.object(runner, "call", return_value=deepseek("length")):
            with mock.patch.object(runner, "pace", side_effect=[None, KeyboardInterrupt()]):
                with self.assertRaises(KeyboardInterrupt):
                    runner.execute(j)
        with mock.patch.object(runner, "call", return_value=deepseek()) as call:
            result = runner.execute(j)
        self.assertEqual(call.call_count, 1)
        self.assertEqual(call.call_args.args[1]["max_tokens"], 2048)
        self.assertEqual(len(result["attempts"]), 2)
        self.assertEqual(runner.budget.used, 36)

    def test_success_receipt_rebuilds_the_final_response_without_a_call(self):
        runner = M["Runner"](self.budget(), 0)
        j = job()
        with mock.patch.object(runner, "call", return_value=deepseek()):
            first = runner.execute(j)
        (runner.budget.root / (j["job_id"] + ".json")).unlink()
        with mock.patch.object(runner, "call") as call:
            self.assertEqual(runner.execute(j), first)
            call.assert_not_called()

    def test_stop_set_during_the_dispatch_wait_prevents_the_call(self):
        runner = M["Runner"](self.budget(), 0)
        runner.next_start = M["time"].monotonic() + 0.05
        with mock.patch.dict(runner.pace.__func__.__globals__["time"].__dict__,
                             {"sleep": lambda _s: runner.stop.set()}):
            with mock.patch.object(runner, "call") as call:
                with self.assertRaisesRegex(ValueError, "execution stopped"):
                    runner.execute(job())
                call.assert_not_called()
        self.assertEqual(runner.budget.used, 0)

    def test_judge_output_must_be_valid_before_completion(self):
        runner = M["Runner"](self.budget(), 0)
        j = job("claude-opus-5-5", "judge")
        raw = json.dumps({"model": "claude-opus-5-5", "content": [{"type": "text", "text": "not JSON"}],
                          "stop_reason": "end_turn", "usage": {"input_tokens": 20, "output_tokens": 10}}).encode()
        with mock.patch.object(runner, "call", return_value=raw):
            with self.assertRaises(json.JSONDecodeError):
                runner.execute(j)
        self.assertFalse((runner.budget.root / (j["job_id"] + ".json")).exists())


if __name__ == "__main__":
    unittest.main()
