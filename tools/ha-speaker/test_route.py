"""The nothing-loaded route: Strata's /health answer picks Flash or the small
model, a bigger request goes to Flash either way, the 4B runs with thinking
off and hands a turn it cannot finish to Flash set up the way Flash is, and
the GPU wrapper's lease is asked for through Home Assistant's own RESTful
command (the bearer token never reaches this component).

Run with:  python -B -m unittest test_route   (no Home Assistant needed)
"""

import asyncio
import json
import os
import sys
import types
import unittest

# route.py and profiles.py import their siblings relatively; borrow the same
# synthetic package test_ha_glue uses instead of executing __init__.py.
_HERE = os.path.dirname(os.path.abspath(__file__))
_PKG = types.ModuleType("hs")
_PKG.__path__ = [_HERE]
sys.modules.setdefault("hs", _PKG)

import importlib  # noqa: E402

route = importlib.import_module("hs.route")
profiles = importlib.import_module("hs.profiles")
agent_core = importlib.import_module("hs.agent_core")
errors = importlib.import_module("hs.errors")

FLASH_URL = "http://192.168.1.160:18731/v1/chat/completions"
SMALL_URL = "http://192.168.1.160:11434/v1/chat/completions"


class HealthTransport:
    """Strata's /health: one scripted outcome, every request recorded."""

    def __init__(self, outcome):
        self.outcome = outcome
        self.seen = []

    async def request(self, method, url, *, headers=None, data=None,
                      timeout=None):
        self.seen.append((method, url, dict(headers or {}), timeout))
        if isinstance(self.outcome, BaseException):
            raise self.outcome
        return self.outcome


def health(body):
    return (200, json.dumps(body).encode())


def loaded_of(outcome):
    t = HealthTransport(outcome)
    return asyncio.run(route.strata_loaded(
        t, "http://192.168.1.160:18731/health")), t


class StrataLoadedTest(unittest.TestCase):
    def test_the_health_answer_is_read_without_any_key(self):
        got, t = loaded_of(health({"status": "ok", "loaded": True}))
        self.assertIs(got, True)
        got, _ = loaded_of(health({"status": "ok", "loaded": False}))
        self.assertIs(got, False)
        # one bounded GET, open route: no key, no body
        self.assertEqual(t.seen, [("GET", "http://192.168.1.160:18731/health",
                                   {}, route.HEALTH_TIMEOUT_S)])
        self.assertLessEqual(route.HEALTH_TIMEOUT_S, 2.0)

    def test_every_case_that_cannot_tell_is_none_and_a_dead_port_is_down(self):
        table = [
            (errors.RequestTimeout("slow"), None),     # busy or hung
            (TimeoutError(), None),
            (errors.TransportError("refused"), route.STRATA_DOWN),
            ((503, b"{}"), None),                      # answering, but sick
            ((200, b"<html>"), None),                  # not Strata at all
            ((200, b"[1]"), None),                     # wrong shape
            (health({"loaded": "yes"}), None),         # not a real bool
            (health({"status": "ok"}), None),          # no such field
        ]
        for outcome, want in table:
            with self.subTest(repr(outcome)):
                got, _ = loaded_of(outcome)
                self.assertEqual(got, want)

    def test_no_address_means_cannot_tell(self):
        t = HealthTransport(health({"loaded": False}))
        self.assertIsNone(asyncio.run(route.strata_loaded(t, None)))
        self.assertEqual(t.seen, [])

    def test_health_address_comes_from_the_chat_address(self):
        self.assertEqual(route.health_url(FLASH_URL),
                         "http://192.168.1.160:18731/health")
        self.assertEqual(route.health_url("https://strata.example/v1/chat"),
                         "https://strata.example/health")
        self.assertIsNone(route.health_url(""))
        self.assertIsNone(route.health_url("not a url"))


class BiggerRequestTest(unittest.TestCase):
    """The rule, in plain words: a house request is never big; anything else
    is big when it asks to explain, write, compare or plan, or runs to 25
    words or more."""

    SMALL = [
        "what time is it", "what's the date today", "tell me a joke",
        "turn on the kitchen lights", "dim the home office lights to forty percent",
        "set a timer for ten minutes", "what's the temperature in the kitchen",
        "good morning", "thank you", "is the heating on",
        "turn off the kitchen lights and set the bedroom to red and make the"
        " living room warm white and turn the heating up to twenty one degrees"
        " in the kitchen then start a timer for five minutes",
    ]
    BIG = [
        "explain how a heat pump works", "why is the sky blue",
        "how does a mortgage overpayment work", "compare a heat pump and a boiler",
        "what's the difference between a latte and a flat white",
        "write me a short poem about the garden", "tell me about the roman empire",
        "give me a summary of the news", "help me plan a trip to lisbon",
        "should i buy a new dishwasher", "translate good morning into spanish",
        "can you tell me what to do about the fact that the shower has started"
        " leaking again and the landlord has not replied to any of my messages"
        " this month",
    ]

    def test_small_requests_stay_small(self):
        for text in self.SMALL:
            with self.subTest(text):
                self.assertFalse(route.is_big_request(text), text)

    def test_bigger_requests_are_big(self):
        for text in self.BIG:
            with self.subTest(text):
                self.assertTrue(route.is_big_request(text), text)

    def test_the_word_count_edge(self):
        base = " ".join(["word"] * 24)
        self.assertFalse(route.is_big_request(base))
        self.assertTrue(route.is_big_request(base + " word"))

    def test_empty_or_odd_input_is_not_big(self):
        for text in ("", "   ", None, 7):
            self.assertFalse(route.is_big_request(text))


class PickRouteTest(unittest.TestCase):
    def test_table(self):
        small, big = "what time is it", "explain how a heat pump works"
        house = "turn on the lights"
        cases = [
            (True, small, route.ROUTE_FLASH, "strata_loaded"),
            (True, big, route.ROUTE_FLASH, "strata_loaded"),
            (False, small, route.ROUTE_SMALL, "strata_unloaded"),
            (False, house, route.ROUTE_SMALL, "strata_unloaded"),
            (False, big, route.ROUTE_FLASH, "big_request"),
            (None, small, route.ROUTE_FLASH, "strata_unknown"),   # as today
            (None, big, route.ROUTE_FLASH, "strata_unknown"),
            (route.STRATA_DOWN, small, route.ROUTE_SMALL, "strata_down"),
            # nothing is listening: even a big request takes the one brain left
            (route.STRATA_DOWN, big, route.ROUTE_SMALL, "strata_down"),
        ]
        for loaded, text, name, why in cases:
            with self.subTest("%s %s" % (loaded, text)):
                got = route.pick_route(loaded, text)
                self.assertEqual((got.name, got.why), (name, why))


# ---------------------------------------------------------------------------
# profiles: the two brains of the route


def entry_data(**over):
    data = {"model_url": FLASH_URL, "model_name": "flash", "model_api_key": "k-flash",
            "thinking": True, "headers": {}, "body": {}, "timeout_s": 30}
    data.update(over)
    return data


def two_profiles(**over):
    """path_a as saved today (the 4B WITH thinking on) and path_b (Flash)."""
    options = {"profile": "path_b", "profiles": {
        "path_a": {"model_url": SMALL_URL, "model_name": "qwen3.5:4b",
                   "api_key": None, "thinking": True,
                   "extra_headers": {}, "extra_body": {"think": True},
                   "timeout_s": 30},
        "path_b": {"model_url": FLASH_URL, "model_name": "flash",
                   "api_key": "k-flash", "thinking": False,
                   "extra_headers": {"X-Strata-Priority": "now"},
                   "extra_body": {"chat_template_kwargs":
                                  {"enable_thinking": False}},
                   "timeout_s": 30}}}
    options.update(over)
    return options


class BuildRouteTest(unittest.TestCase):
    def test_the_small_model_never_thinks_whatever_was_saved(self):
        built = profiles.build_route(entry_data(), two_profiles())
        small = built["small"]
        self.assertEqual(small.model_name, "qwen3.5:4b")
        self.assertEqual(small.model_url, SMALL_URL)
        self.assertFalse(small.thinking)
        self.assertIs(small.extra_body["think"], False)
        # the saved profile itself is untouched: only this route changes it
        saved = profiles.profiles_from_entry(entry_data(), two_profiles())
        self.assertTrue(saved["path_a"]["thinking"])
        self.assertIs(saved["path_a"]["extra_body"]["think"], True)

    def test_the_small_model_has_a_short_time_budget(self):
        built = profiles.build_route(entry_data(), two_profiles())
        self.assertEqual(built["small"].timeout_s, route.SMALL_TIMEOUT_S)
        opts = two_profiles()
        opts["profiles"]["path_a"]["timeout_s"] = 8
        self.assertEqual(profiles.build_route(entry_data(), opts)["small"]
                         .timeout_s, 8)
        # the worst turn - small model out of time, then a cold Flash - must
        # stay under the 60 s the satellite waits before calling a turn stuck
        small, flash = built["small"], built["flash"]
        worst = (small.timeout_s + 5) + (flash.timeout_s + 5)
        self.assertLess(worst, 60)

    def test_flash_is_the_saved_path_b_and_the_handoff_target(self):
        built = profiles.build_route(entry_data(), two_profiles())
        flash, small = built["flash"], built["small"]
        self.assertEqual((flash.model_url, flash.model_name),
                         (FLASH_URL, "flash"))
        self.assertEqual(flash.extra_headers, {"X-Strata-Priority": "now"})
        self.assertEqual(small.escalate_url, FLASH_URL)
        self.assertEqual(small.escalate_model, "flash")
        self.assertEqual(small.escalate_api_key, "k-flash")
        self.assertEqual(small.escalate_extra_headers,
                         {"X-Strata-Priority": "now"})
        self.assertEqual(small.escalate_extra_body,
                         {"chat_template_kwargs": {"enable_thinking": False}})
        self.assertEqual(small.escalate_timeout_s, flash.timeout_s)
        self.assertNotIn("think", small.escalate_extra_body)

    def test_the_health_address_follows_flash(self):
        built = profiles.build_route(entry_data(), two_profiles())
        self.assertEqual(built["health_url"],
                         "http://192.168.1.160:18731/health")
        opts = two_profiles(strata_health_url="http://x:1/health")
        self.assertEqual(profiles.build_route(entry_data(), opts)["health_url"],
                         "http://x:1/health")

    def test_on_by_default_off_by_option_off_when_nothing_differs(self):
        self.assertTrue(profiles.build_route(entry_data(), two_profiles())
                        ["enabled"])
        self.assertFalse(profiles.build_route(
            entry_data(), two_profiles(auto_route=False))["enabled"])
        # a fresh entry: both profiles came from the same fields
        self.assertFalse(profiles.build_route(entry_data(), {})["enabled"])

    def test_the_active_profile_is_unchanged_by_all_this(self):
        cfg = profiles.build_model_config(entry_data(), two_profiles())
        self.assertEqual(cfg.model_name, "flash")
        self.assertEqual(cfg.extra_headers, {"X-Strata-Priority": "now"})


# ---------------------------------------------------------------------------
# the turn engine: 4B first, Flash for what the 4B cannot finish


class TwoEndpointTransport:
    """Chat endpoints by address: scripted per URL, every request recorded."""

    def __init__(self, scripts):
        self.scripts = {u: list(v) for u, v in scripts.items()}
        self.seen = []

    async def request(self, method, url, headers=None, data=None, timeout=None):
        body = json.loads(data.decode("utf-8"))
        self.seen.append({"url": url, "headers": dict(headers or {}),
                          "body": body, "timeout": timeout})
        item = self.scripts[url].pop(0)
        if item == "offline":
            raise errors.TransportError("connection refused")
        if item == "timeout":
            raise errors.RequestTimeout("slow")
        return 200, json.dumps({"choices": [{"message": item,
                                             "finish_reason": None}]}).encode()


class Tools:
    ask_enabled = False
    schemas = [{"type": "function", "function": {
        "name": "light", "description": "x",
        "parameters": {"type": "object", "properties": {}}}}]

    def __init__(self):
        self.calls = []

    async def execute(self, name, args):
        self.calls.append((name, dict(args)))
        return {"ok": True, "text": "done"}


CTX = {"now": "2026-11-30 09:00", "room": "Kitchen", "area": "Kitchen",
       "areas": {"Kitchen": {"lights": ["Kitchen lights"], "climates": []}}}


def run_route_turn(scripts, text="tell me a joke", tools=None):
    built = profiles.build_route(entry_data(), two_profiles())
    transport = TwoEndpointTransport(scripts)
    tools = tools or Tools()
    result = asyncio.run(agent_core.run_turn(
        built["small"], transport, tools, CTX, text, clock=lambda: 0.0))
    return result, transport, tools


class SmallThenFlashTest(unittest.TestCase):
    def test_the_small_model_answers_with_thinking_off_and_no_handoff(self):
        result, tr, _ = run_route_turn({SMALL_URL: [{"content": "Here is one."}]})
        self.assertEqual((result.kind, result.text), ("answer", "Here is one."))
        self.assertEqual([s["url"] for s in tr.seen], [SMALL_URL])
        self.assertIs(tr.seen[0]["body"]["think"], False)
        self.assertNotIn("X-Strata-Priority", tr.seen[0]["headers"])

    def test_a_dead_small_model_hands_the_turn_to_flash_and_it_is_spoken(self):
        for failure in ("offline", "timeout"):
            with self.subTest(failure):
                result, tr, _ = run_route_turn({
                    SMALL_URL: [failure],
                    FLASH_URL: [{"content": "Flash has it."}]})
                self.assertEqual(result.kind, "answer")
                self.assertEqual(result.text, "Flash has it.")
                self.assertEqual(result.model_used, "escalate")
                self.assertEqual([s["url"] for s in tr.seen],
                                 [SMALL_URL, FLASH_URL])

    def test_the_handoff_speaks_with_flashs_own_settings(self):
        _, tr, _ = run_route_turn({SMALL_URL: ["offline"],
                                   FLASH_URL: [{"content": "ok"}]})
        flash = tr.seen[1]
        self.assertEqual(flash["headers"].get("X-Strata-Priority"), "now")
        self.assertEqual(flash["headers"].get("Authorization"), "Bearer k-flash")
        self.assertEqual(flash["body"]["model"], "flash")
        self.assertEqual(flash["body"]["chat_template_kwargs"],
                         {"enable_thinking": False})
        self.assertNotIn("think", flash["body"])      # Flash is not Ollama
        self.assertEqual(flash["timeout"], 30 + 5)

    def test_an_empty_small_answer_is_finished_by_flash(self):
        result, tr, _ = run_route_turn({
            SMALL_URL: [{"content": ""}],
            FLASH_URL: [{"content": "Better answer."}]})
        self.assertEqual((result.kind, result.text),
                         ("answer", "Better answer."))

    def test_both_brains_down_still_ends_in_a_spoken_error_line(self):
        result, _, _ = run_route_turn({SMALL_URL: ["offline"],
                                       FLASH_URL: ["offline"]})
        self.assertEqual(result.kind, agent_core.KIND_OFFLINE)
        self.assertEqual(result.text, agent_core.OFFLINE_TEXT)
        result, _, _ = run_route_turn({SMALL_URL: ["timeout"],
                                       FLASH_URL: ["timeout"]})
        self.assertEqual(result.kind, agent_core.KIND_TIMEOUT)
        self.assertEqual(result.text, agent_core.TIMEOUT_TEXT)

    def test_flash_asking_for_helm_is_a_hub_escalation_as_ever(self):
        ask = {"content": None, "tool_calls": [{
            "id": "1", "type": "function",
            "function": {"name": "ask_helm",
                         "arguments": json.dumps({"text": "my calendar"})}}]}
        tools = Tools()
        tools.ask_enabled = True
        result, _, _ = run_route_turn({SMALL_URL: ["offline"],
                                       FLASH_URL: [ask]}, tools=tools)
        self.assertEqual(result.kind, agent_core.KIND_ESCALATE)
        self.assertEqual(result.escalate_text, "my calendar")

    def test_a_house_request_the_small_model_will_not_carry_out_is_not_retried(self):
        # the gate outranks the handoff: no tool, no claim, no second brain
        result, tr, _ = run_route_turn({
            SMALL_URL: [{"content": "Done, the lights are on."},
                        {"content": "Done, the lights are on."}]},
            text="turn on the kitchen lights")
        self.assertEqual(result.kind, agent_core.KIND_ERROR)
        self.assertEqual(result.text, agent_core.CONTROL_TEXT)
        self.assertTrue(all(s["url"] == SMALL_URL for s in tr.seen))


# ---------------------------------------------------------------------------
# the GPU wrapper's lease through Home Assistant's own RESTful command


class LeaseServices:
    def __init__(self, installed=True, fail=False):
        self.installed = installed
        self.fail = fail
        self.calls = []

    def has_service(self, domain, service):
        return self.installed and (domain, service) == (
            "rest_command", "gpu_lease_open")

    async def async_call(self, domain, service, data=None, **kwargs):
        self.calls.append((domain, service, dict(data or {}),
                           kwargs.get("blocking")))
        if self.fail:
            raise RuntimeError("the wrapper said no")


def ask_lease(services, runtime):
    hass = types.SimpleNamespace(services=services)
    return asyncio.run(route.open_gpu_lease(hass, runtime))


class OpenLeaseTest(unittest.TestCase):
    def test_the_installed_command_is_called_once_and_remembered(self):
        services, runtime = LeaseServices(), {}
        self.assertTrue(ask_lease(services, runtime))
        self.assertEqual(services.calls,
                         [("rest_command", "gpu_lease_open", {}, True)])
        # a second ask a moment later is skipped: the lease is idempotent
        self.assertFalse(ask_lease(services, runtime))
        self.assertEqual(len(services.calls), 1)
        # ...and asked for again once the repeat window has passed
        runtime["lease_at"] -= route.LEASE_REPEAT_S + 1
        self.assertTrue(ask_lease(services, runtime))
        self.assertEqual(len(services.calls), 2)

    def test_no_command_installed_means_the_4b_loads_by_itself(self):
        services, runtime = LeaseServices(installed=False), {}
        self.assertFalse(ask_lease(services, runtime))
        self.assertEqual(services.calls, [])

    def test_a_failing_lease_never_breaks_the_turn(self):
        services, runtime = LeaseServices(fail=True), {}
        with self.assertLogs("hs.route", level="WARNING"):
            self.assertFalse(ask_lease(services, runtime))

    def test_no_wrapper_token_is_held_or_sent_by_this_component(self):
        # the lease is opened with an empty payload: the URL, the bearer
        # header and the holder all live in the RESTful command's own YAML
        services = LeaseServices()
        ask_lease(services, {})
        self.assertEqual(services.calls[0][2], {})
        with open(os.path.join(_HERE, "route.py"), encoding="utf-8") as fh:
            source = fh.read()
        for word in ("Bearer", "18970", "wrapper.token"):
            self.assertNotIn(word, source)


if __name__ == "__main__":
    unittest.main()
