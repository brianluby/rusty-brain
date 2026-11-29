#!/usr/bin/env python3
"""Execute frozen BEAM jobs with shared durable spending reservations.

Only public synthetic BEAM context is sent. Private model reasoning is discarded;
provider usage, response identities, final text and raw-response hashes remain.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
from decimal import Decimal, ROUND_CEILING
import fcntl
import json
import os
from pathlib import Path
import runpy
import threading
import time
import urllib.error
import urllib.request

M = runpy.run_path(str(Path(__file__).with_name("beam-eval.py")))
require, digest, canonical = M["require"], M["digest"], M["canonical"]
read_json, read_lines, write_json = M["read_json"], M["read_lines"], M["write_json"]
RATES = {"deepseek": {"input": "0.30", "output": "1.20"},
         "deepseek_pro": {"input": "1.32", "output": "3.96"},
         "anthropic": {"input": "4.00", "output": "20.00"}}
KEY_ENV = {"deepseek": "DEEPSEEK_API_KEY", "deepseek_pro": "DEEPSEEK_API_KEY", "anthropic": "ANTHROPIC_API_KEY"}
ENDPOINTS = {"deepseek": "https://api.deepseek.com/chat/completions",
             "deepseek_pro": "https://api.deepseek.com/chat/completions",
             "anthropic": "https://api.anthropic.com/v1/messages"}


def micro_cost(provider, inputs, outputs, cache_write=0, cache_read=0):
    rates = RATES[provider]
    # Peak DeepSeek input prices even when cache/off-peak discounts apply.
    # Anthropic cache writes are bounded at the more expensive 1h rate.
    tokens = inputs + cache_read + 2 * cache_write
    amount = Decimal(tokens) * Decimal(rates["input"]) + Decimal(outputs) * Decimal(rates["output"])
    return int(amount.to_integral_value(rounding=ROUND_CEILING))


def payload(job, cap=None):
    s, p = job["settings"], job["prompt"]
    provider = {"deepseek-flash":"deepseek", "deepseek-v4-pro":"deepseek_pro", "claude-opus-5-5":"anthropic"}.get(s["model"])
    require(provider is not None, "unsupported frozen model")
    common = {"model": s["model"], "max_tokens": cap or s["max_output_tokens"], "stream": False}
    if provider.startswith("deepseek"):
        body = dict(common, messages=[{"role": "system", "content": p["system"]},
                                      {"role": "user", "content": p["user"]}],
                    thinking={"type": s.get("thinking", "disabled")})
        if s.get("reasoning_effort"):
            body["reasoning_effort"] = s["reasoning_effort"]
    else:
        # claude-opus-5-5 rejects thinking={"type": "disabled"}, so a frozen plan
        # without thinking cannot be honoured; refuse it instead of silently
        # enabling thinking the plan never recorded.
        require(s.get("thinking") == "enabled" and s.get("reasoning_effort"),
                "claude-opus-5-5 cannot run with thinking disabled; freeze --judge-effort")
        body = dict(common, system=p["system"], messages=[{"role": "user", "content": p["user"]}],
                    thinking={"type": "adaptive", "display": "omitted"},
                    output_config={"effort": s["reasoning_effort"]})
    if "temperature" in s:
        require(provider != "anthropic", "Opus 5.5 requires omitting temperature; freeze --judge-no-temperature")
        body["temperature"] = s["temperature"]
    return provider, body


def parse(provider, body, raw_bytes):
    data = json.loads(raw_bytes)
    usage = data["usage"]
    if provider.startswith("deepseek"):
        tokens_in, tokens_out = usage["prompt_tokens"], usage["completion_tokens"]
        text = data["choices"][0]["message"].get("content") or ""
        finish = data["choices"][0]["finish_reason"]
        cache_write = cache_read = 0
    else:
        tokens_in, tokens_out = usage["input_tokens"], usage["output_tokens"]
        text = "\n".join(b["text"] for b in data["content"] if b.get("type") == "text")
        finish = data["stop_reason"]
        cache_write, cache_read = usage.get("cache_creation_input_tokens", 0), usage.get("cache_read_input_tokens", 0)
    require(all(type(x) is int and x >= 0 for x in (tokens_in, tokens_out, cache_write, cache_read)), "invalid provider token usage")
    require(data["model"] == body["model"] or (provider == "deepseek" and "flash" in data["model"].lower()), "provider resolved an unexpected model")
    return {"text": text, "finish_reason": finish, "usage": usage, "provider_model": data["model"],
            "provider_response_id": data.get("id"), "raw_response_sha256": digest(raw_bytes),
            "cost_micro_usd_upper_bound": micro_cost(provider, tokens_in, tokens_out, cache_write, cache_read)}


def sync_path(path):
    fd = os.open(path, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


class Budget:
    def __init__(self, root, plan_hash, ceiling):
        self.root, self.limit = Path(root), int(Decimal(str(ceiling)) * 1_000_000)
        self.root.mkdir(parents=True, exist_ok=True)
        self.lockfile = (self.root / ".lock").open("a+")
        fcntl.flock(self.lockfile, fcntl.LOCK_EX | fcntl.LOCK_NB)
        self.lock = threading.Lock()
        config = {"plan_sha256": plan_hash, "ceiling_micro_usd": self.limit, "rates": RATES,
                  "rates_role": "conservative peak-price estimate; not an invoice", "executor_sha256": digest(Path(__file__).read_bytes())}
        path = self.root / "budget.json"
        if path.exists():
            require(read_json(path) == config, "budget identity or executor changed; refuse resume")
        else:
            write_json(path, config)
        self.used = 0
        for reserve in self.root.glob("*/reservation.json"):
            result = reserve.with_name("receipt.json")
            self.used += read_json(result)["cost_micro_usd_upper_bound"] if result.exists() else read_json(reserve)["reserved_micro_usd"]

    def reserve(self, attempt, job, provider, body):
        # UTF-8 request bytes bound text tokens, with margin for provider framing.
        amount = micro_cost(provider, len(canonical(body)) + 2048, body["max_tokens"])
        path = self.root / attempt
        with self.lock:
            require(not path.exists(), "attempt already exists; unresolved/failed calls are never replayed")
            require(self.used + amount <= self.limit, "budget ceiling reached before request")
            path.mkdir()
            write_json(path / "reservation.json", {"job_id": job["job_id"], "request_sha256": job["request_sha256"],
                       "payload_sha256": digest(canonical(body)), "reserved_micro_usd": amount, "provider": provider,
                       "max_tokens": body["max_tokens"]})
            # The reservation must survive power loss before any paid call is
            # sent, or a restart could spend past the ceiling.
            for durable in (path / "reservation.json", path, self.root):
                sync_path(durable)
            self.used += amount
        return path, amount

    def recorded(self, attempt, job, body):
        """Receipt of an attempt whose provider outcome is already on disk.

        A reservation without a receipt has an unknown outcome and stays
        blocked; `reserve` refuses it.
        """
        path = self.root / attempt
        if not (path / "receipt.json").exists():
            return None
        reservation = read_json(path / "reservation.json")
        require(reservation["request_sha256"] == job["request_sha256"]
                and reservation["payload_sha256"] == digest(canonical(body)),
                "recorded attempt belongs to a different request")
        return read_json(path / "receipt.json")

    def settle(self, path, reserved, receipt):
        with self.lock:
            write_json(path / "receipt.json", receipt)
            self.used += receipt["cost_micro_usd_upper_bound"] - reserved
            require(self.used <= self.limit, "provider usage exceeded conservative reservation; execution stopped")


class Runner:
    def __init__(self, budget, interval):
        self.budget = budget
        self.interval = interval
        self.clock_lock = threading.Lock()
        self.next_start = 0
        self.stop = threading.Event()

    def pace(self):
        # Wait for the dispatch slot before reserving, then re-check the stop
        # flag: another worker may have failed while this one slept.
        with self.clock_lock:
            delay = max(0, self.next_start - time.monotonic())
            self.next_start = max(time.monotonic(), self.next_start) + self.interval
        if delay:
            time.sleep(delay)
        require(not self.stop.is_set(), "execution stopped")

    def call(self, provider, body):
        key = os.environ[KEY_ENV[provider]]
        headers = {"Content-Type": "application/json"}
        if provider.startswith("deepseek"):
            headers["Authorization"] = "Bearer " + key
        else:
            headers.update({"x-api-key": key, "anthropic-version": "2023-06-01"})
        request = urllib.request.Request(ENDPOINTS[provider], data=canonical(body), headers=headers)
        with urllib.request.urlopen(request, timeout=600) as response:
            return response.read()

    def execute(self, job):
        require(re_full_hex(job["job_id"]), "unsafe job id")
        final_path = self.budget.root / (job["job_id"] + ".json")
        if final_path.exists():
            row = read_json(final_path)
            require(row["request_sha256"] == job["request_sha256"], "completed response identity changed")
            return row
        require(not self.stop.is_set(), "execution stopped")
        require(digest(canonical({"settings": job["settings"], "prompt": job["prompt"]})) == job["request_sha256"], "job request content changed")
        attempts = []
        caps = [job["settings"]["max_output_tokens"], job["settings"]["retry_max_output_tokens"]]
        for retry, cap in enumerate(caps):
            provider, body = payload(job, cap)
            attempt = f"{job['job_id']}-{retry}"
            receipt = self.budget.recorded(attempt, job, body)
            if receipt is None:
                self.pace()
                path, reserved = self.budget.reserve(attempt, job, provider, body)
                started = time.monotonic()
                raw = self.call(provider, body)
                receipt = parse(provider, body, raw)
                receipt["elapsed_s"] = time.monotonic() - started
                self.budget.settle(path, reserved, receipt)
            attempts.append(attempt)
            if receipt["finish_reason"] in ("length", "max_tokens"):
                continue
            require(receipt["finish_reason"] in ("stop", "end_turn"), "unexpected provider finish reason")
            require(receipt["text"].strip(), "empty model answer")
            if job["kind"] == "judge":
                # Fail here rather than spending the remaining judge budget on invalid output.
                score = json.loads(receipt["text"])
                require(type(score.get("score")) in (int, float) and score["score"] in (0, .5, 1), "invalid judge score")
                require(isinstance(score.get("reason"), str) and score["reason"].strip(), "missing judge reason")
            row = {"job_id": job["job_id"], "request_sha256": job["request_sha256"],
                   "model": job["settings"]["model"], "status": "ok", "text": receipt["text"],
                   "attempts": attempts, "provider_model": receipt["provider_model"], "usage": receipt["usage"]}
            write_json(final_path, row)
            return row
        raise ValueError("output limit reached on both declared attempts")


def require_keys(jobs):
    # A reservation for a call that cannot be sent is never replayed, so a
    # missing credential must stop the run before the ledger is touched.
    for name in sorted({KEY_ENV[payload(job)[0]] for job in jobs}):
        require(os.environ.get(name), f"{name} is not set; no reservation was made")


def re_full_hex(value):
    return isinstance(value, str) and len(value) == 64 and all(c in "0123456789abcdef" for c in value)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--artifact", type=Path, required=True)
    p.add_argument("--ledger", type=Path, required=True)
    p.add_argument("--workers", type=int, default=4)
    p.add_argument("--start-interval", type=float, default=1.5)
    p.add_argument("--execute", action="store_true", help="actually perform paid calls; default is dry-run")
    args = p.parse_args()
    is_reader = (args.artifact / "plan.json").exists()
    filename = "plan.json" if is_reader else "judges.json"
    meta = M["verified"](args.artifact, filename)
    jobs = read_lines(args.artifact / ("reader-jobs.jsonl" if is_reader else "judge-jobs.jsonl"))
    require(meta["semantic_embeddings"] is True, "live execution requires real semantic embeddings")
    require(args.workers > 0 and args.start_interval >= 0, "invalid dispatch limits")
    require(meta["max_cost_usd"] > 0, "positive frozen budget required")
    print(json.dumps({"jobs": len(jobs), "execute": args.execute, "ceiling_usd": meta["max_cost_usd"], "rates": RATES}), flush=True)
    if not args.execute:
        return
    require_keys(jobs)
    plan_hash = digest((args.artifact / "plan.json").read_bytes()) if is_reader else meta["plan_sha256"]
    budget = Budget(args.ledger, plan_hash, meta["max_cost_usd"])
    runner = Runner(budget, args.start_interval)
    completed = 0
    try:
        with ThreadPoolExecutor(max_workers=args.workers) as pool:
            futures = {pool.submit(runner.execute, j): j for j in jobs}
            for f in as_completed(futures):
                try:
                    f.result()
                except BaseException:
                    runner.stop.set()
                    for pending in futures:
                        pending.cancel()
                    raise
                completed += 1
                if completed % 10 == 0 or completed == len(jobs):
                    print(json.dumps({"completed": completed, "total": len(jobs), "reserved_or_spent_usd_upper_bound": budget.used / 1e6}), flush=True)
        rows = [read_json(budget.root / (j["job_id"] + ".json")) for j in jobs]
        out = args.artifact / ("reader-responses.jsonl" if is_reader else "judge-responses.jsonl")
        if not out.exists():
            M["write_lines"](out, rows)
        else:
            require(read_lines(out) == rows, "existing response export differs")
        print(json.dumps({"complete": True, "responses": str(out), "cost_usd_upper_bound": budget.used / 1e6}), flush=True)
    except BaseException as exc:
        # No prompt, credentials, private reasoning, or response text enters logs.
        print(json.dumps({"complete": False, "completed": completed, "error_type": type(exc).__name__, "error": str(exc), "reserved_or_spent_usd_upper_bound": budget.used / 1e6}), flush=True)
        raise SystemExit(1) from None


if __name__ == "__main__":
    main()
