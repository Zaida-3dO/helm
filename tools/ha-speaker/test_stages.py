"""Timing records, rotation and the replay engine - no Home Assistant
needed. Same synthetic-package loader as test_ha_glue."""

import asyncio
import importlib
import json
import os
import sys
import tempfile
import types
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_PKG = types.ModuleType("hs")
_PKG.__path__ = [_HERE]
sys.modules.setdefault("hs", _PKG)

agent_core = importlib.import_module("hs.agent_core")
replay = importlib.import_module("hs.replay")
stages = importlib.import_module("hs.stages")
timings = importlib.import_module("hs.timings")

TurnResult = agent_core.TurnResult


class Sink:
    def __init__(self):
        self.records = []

    def append(self, record):
        self.records.append(record)


def result(**over):
    base = dict(
        text="The kitchen light is on.", kind="answer",
        tool_calls=[{"name": "light", "args": {"action": "on"}, "ok": True,
                     "ms": 5}],
        timings={"prompt_ms": 12, "model_ms": [300, 400], "tool_ms": [5],
                 "total_ms": 800},
        model_used="qwen3.5:4b", prompt_hash="ab12cd34ef56ab12", tags={"arm": "A"})
    base.update(over)
    return TurnResult(**base)


class StageLogTest(unittest.TestCase):
    def test_record_fields_from_seen_stages(self):
        sink = Sink()
        log = stages.StageLog(sink)
        stt = {"listen_start_ts": 100.0, "collected_ts": 102.5,
               "done_ts": 103.0, "listened_s": 2.5, "stt_ms": 0.5}
        rec = log.finish_turn(turn_id="t1", device="dev-1", profile="path_a",
                              result=result(), kind="answer", tags={"arm": "A"},
                              stt=stt, text_in="lights on",
                              text_out="The kitchen light is on.", now=200.0)
        self.assertEqual(rec["stage_ms"]["speech"], 2500)
        self.assertEqual(rec["stage_ms"]["stt"], 500)
        self.assertEqual(rec["stage_ms"]["model"], 700)
        self.assertEqual(rec["stage_ms"]["tool"], [5])
        self.assertEqual(rec["stage_ms"]["answer_ready"], 800)
        self.assertEqual(rec["t"]["wake"], 100000)
        self.assertEqual(rec["t"]["speech_end"], 102500)
        self.assertEqual(rec["t"]["stt_done"], 103000)
        self.assertEqual(rec["t"]["answer_ready"], 200000)
        self.assertEqual(rec["profile"], "path_a")
        self.assertEqual(rec["tool_calls"][0]["name"], "light")
        self.assertIsNone(rec["stage_ms"]["wake_to_listen"])
        self.assertIsNone(rec["t"]["tts_end"])

    def test_unseen_stages_are_null_not_zero(self):
        sink = Sink()
        log = stages.StageLog(sink)
        rec = log.finish_turn(turn_id="t2", result=result(), now=50.0)
        for key in ("wake", "speech_end", "stt_done", "tts_start", "tts_end"):
            self.assertIsNone(rec["t"][key], key)
        self.assertIsNone(rec["stage_ms"]["speech"])
        self.assertIsNone(rec["stage_ms"]["stt"])
        # model numbers still real, from the agent's own timings
        self.assertEqual(rec["stage_ms"]["model"], 700)

    def test_no_secret_in_any_record(self):
        sink = Sink()
        log = stages.StageLog(sink)
        rec = log.finish_turn(turn_id="t3", result=result(), now=1.0)
        self.assertNotIn("sk-live", json.dumps(rec))


class TimingWriterTest(unittest.TestCase):
    def test_append_and_rotation(self):
        tmp = tempfile.mkdtemp()
        path = os.path.join(tmp, "helm_speaker", "timings.jsonl")
        writer = timings.TimingWriter(path, max_bytes=25)
        writer.append({"n": 1})
        writer.append({"n": 2})
        with open(path, encoding="utf-8") as fh:
            self.assertEqual(len(fh.read().splitlines()), 2)
        writer.append({"n": 3})  # passes the tiny cap -> rotates
        rotated = path + ".1"
        self.assertTrue(os.path.exists(rotated))
        with open(rotated, encoding="utf-8") as fh:
            self.assertEqual(len(fh.read().splitlines()), 3)
        writer.append({"n": 4})
        with open(path, encoding="utf-8") as fh:
            self.assertEqual(fh.read().strip(), '{"n": 4}')


class _Entry:
    def __init__(self, runtime_data, options=None):
        self.runtime_data = runtime_data
        self.options = options or {}


class SttJoinTest(unittest.TestCase):
    def test_take_stt_fresh_then_gone(self):
        entry = _Entry({"stt_last": {"done_ts": 10.0, "stt_ms": 0.4}})
        got = stages.take_stt(entry, done_not_before=5.0)
        self.assertEqual(got["stt_ms"], 0.4)
        self.assertIsNone(stages.take_stt(entry, done_not_before=5.0))

    def test_take_stt_rejects_old_capture(self):
        entry = _Entry({"stt_last": {"done_ts": 1.0}})
        self.assertIsNone(stages.take_stt(entry, done_not_before=5.0))

    def test_note_turn_without_log_is_harmless(self):
        entry = _Entry({})
        stages.note_turn(None, entry, device_id=None, turn_id="abc12345",
                         text_in="x", text_out="y", kind="answer",
                         result=result())  # no exception, nothing written


class ScriptedTransport:
    """Answers like an OpenAI chat endpoint: scripted bodies in order."""

    def __init__(self, bodies):
        self.bodies = list(bodies)
        self.seen_data = []

    async def request(self, method, url, *, headers=None, data=None,
                      timeout=None):
        self.seen_data.append(json.loads(data.decode("utf-8")))
        if not self.bodies:
            raise agent_core.TransportError("script empty")
        return 200, json.dumps(self.bodies.pop(0)).encode("utf-8")


def chat(message, finish="stop"):
    return {"choices": [{"message": message, "finish_reason": finish}]}


class ReplayGoldenTest(unittest.TestCase):
    def test_run_set_dry_tool_chain_and_expect(self):
        transport = ScriptedTransport([
            chat({"role": "assistant", "content": None, "tool_calls": [
                {"id": "c1", "type": "function", "function": {
                    "name": "light",
                    "arguments": json.dumps(
                        {"target": "Kitchen lights", "action": "on"})}}]}),
            chat({"role": "assistant",
                  "content": "The kitchen light is on."}),
        ])
        house = {"Kitchen": {
            "lights": [["Kitchen lights", "light.kitchen"]],
            "climates": []}}
        control = replay.HomeControl(replay.CliBackend(house), dry=True)
        cfg = agent_core.Config(model_url="http://model.test/v1/chat",
                                model_name="qwen3.5:4b",
                                api_key="sk-live-secret")
        sink = Sink()
        rows = replay.load_set([
            '{"id": "lights-on", "text": "turn on the kitchen lights",'
            ' "expect": {"tool": "light", "args": {"action": "on"}}}'])
        written = asyncio.run(replay.run_set(
            rows, config=cfg, control=control, emit=sink,
            transport=transport, tags={"arm": "A"}))
        self.assertEqual(len(written), 1)
        rec = written[0]
        self.assertEqual(rec["kind"], "answer")
        self.assertEqual(rec["expect_match"], True)
        self.assertEqual(rec["tool_calls"][0]["name"], "light")
        self.assertTrue(rec["tool_calls"][0]["ok"])
        # the tool answer came back into the second model call
        roles = [m["role"] for m in transport.seen_data[1]["messages"]]
        self.assertIn("tool", roles)
        blob = json.dumps(sink.records)
        self.assertNotIn("sk-live-secret", blob)
        summary = replay.summarize(written)
        self.assertEqual(summary[0]["rows"], 1)
        self.assertEqual(summary[0]["match"], "1/1")


class SatelliteWatcherTest(unittest.TestCase):
    SAT = "assist_satellite.office"

    def cycle(self, watcher, stamps, entity=None):
        rows = []
        for state, ts in stamps:
            row = watcher.observe(entity or self.SAT, state, ts)
            if row:
                rows.append(row)
        return rows[-1] if rows else None

    def test_a_normal_answer_has_a_stretch_near_one(self):
        sink = Sink()
        text = "x" * 42   # one second to start plus three of speech
        w = stages.SatelliteWatcher(sink, lambda e, start, now: text)
        row = self.cycle(w, [("idle", 0), ("listening", 10.0),
                             ("processing", 12.0), ("responding", 14.0),
                             ("idle", 18.4)])
        self.assertEqual(row["kind"], "satellite_cycle")
        self.assertEqual((row["listening_s"], row["processing_s"],
                          row["responding_s"]), (2.0, 2.0, 4.4))
        self.assertEqual(row["expected_speech_s"], 4.0)
        self.assertEqual(row["stretch"], 1.1)
        self.assertNotIn("slow_playback", row)
        self.assertEqual(sink.records, [row])

    def test_playback_that_drags_is_flagged(self):
        sink = Sink()
        w = stages.SatelliteWatcher(sink, lambda e, s, n: "x" * 28)  # 3 s
        row = self.cycle(w, [("idle", 0), ("listening", 1.0),
                             ("processing", 2.0), ("responding", 3.0),
                             ("idle", 9.0)])
        self.assertEqual(row["stretch"], 2.0)
        self.assertTrue(row["slow_playback"])

    def test_a_short_answer_with_normal_setup_is_not_flagged(self):
        sink = Sink()
        w = stages.SatelliteWatcher(sink, lambda e, s, n: "Done.")
        row = self.cycle(w, [("listening", 1.0), ("processing", 2.0),
                             ("responding", 3.0), ("idle", 4.2)])
        self.assertNotIn("slow_playback", row)

    def test_the_flag_starts_exactly_at_the_stretch_limit(self):
        sink = Sink()
        text = "x" * 14   # expected 2.0 s
        w = stages.SatelliteWatcher(sink, lambda e, s, n: text)
        just_under = self.cycle(w, [("listening", 0), ("responding", 1.0),
                                    ("idle", 4.19)])
        self.assertNotIn("slow_playback", just_under)
        at = self.cycle(w, [("listening", 10), ("responding", 11.0),
                            ("idle", 14.2)])
        self.assertTrue(at["slow_playback"])

    def test_without_the_sentence_the_times_are_still_written(self):
        sink = Sink()
        w = stages.SatelliteWatcher(sink)
        row = self.cycle(w, [("idle", 0), ("listening", 1.0),
                             ("responding", 3.0), ("idle", 5.0)])
        self.assertIsNone(row["text_chars"])
        self.assertNotIn("stretch", row)
        self.assertEqual(row["responding_s"], 2.0)

    def test_a_wake_with_no_answer_writes_nothing(self):
        sink = Sink()
        w = stages.SatelliteWatcher(sink, lambda e, s, n: "hello")
        self.cycle(w, [("idle", 0), ("listening", 1.0), ("idle", 4.0)])
        self.assertEqual(sink.records, [])

    def test_unavailable_after_responding_writes_nothing(self):
        sink = Sink()
        w = stages.SatelliteWatcher(sink, lambda e, s, n: "hello")
        self.cycle(w, [("listening", 1.0), ("responding", 3.0),
                       ("unavailable", 4.0)])
        self.assertEqual(sink.records, [])

    def test_repeated_states_and_a_lookup_that_fails_are_harmless(self):
        sink = Sink()

        def boom(entity, start, now):
            raise RuntimeError("no text")
        w = stages.SatelliteWatcher(sink, boom)
        row = self.cycle(w, [("listening", 1.0), ("listening", 1.5),
                             ("responding", 3.0), ("responding", 3.1),
                             ("idle", 5.0)])
        self.assertEqual(row["listening_s"], 2.0)
        self.assertIsNone(row["text_chars"])

    def test_a_wake_during_playback_closes_the_first_exchange(self):
        sink = Sink()
        w = stages.SatelliteWatcher(sink, lambda e, s, n: "x" * 28)
        self.cycle(w, [("listening", 1.0), ("processing", 2.0),
                       ("responding", 3.0),
                       ("listening", 5.0),          # woken again, no idle
                       ("processing", 6.0), ("responding", 7.0),
                       ("idle", 9.0)])
        first, second = sink.records
        self.assertTrue(first["interrupted"])
        self.assertNotIn("stretch", first)
        self.assertEqual(first["responding_s"], 2.0)
        self.assertEqual(second["listening_s"], 1.0)
        self.assertEqual(second["responding_s"], 2.0)
        self.assertNotIn("interrupted", second)

    def test_two_speakers_do_not_share_a_cycle(self):
        sink = Sink()
        w = stages.SatelliteWatcher(sink, lambda e, s, n: "x" * 28)
        w.observe("assist_satellite.a", "listening", 1.0)
        w.observe("assist_satellite.b", "listening", 1.5)
        w.observe("assist_satellite.a", "responding", 2.0)
        w.observe("assist_satellite.b", "responding", 2.5)
        w.observe("assist_satellite.a", "idle", 4.0)
        w.observe("assist_satellite.b", "idle", 5.5)
        a, b = sink.records
        self.assertEqual((a["entity"], a["responding_s"]),
                         ("assist_satellite.a", 2.0))
        self.assertEqual((b["entity"], b["responding_s"]),
                         ("assist_satellite.b", 3.0))


class FakeBus:
    def __init__(self):
        self.listeners = []

    def async_listen(self, event_type, listener):
        self.listeners.append((event_type, listener))
        return lambda: self.listeners.remove((event_type, listener))


class FakeHass:
    def __init__(self, tmp):
        self.bus = FakeBus()
        self.config = types.SimpleNamespace(
            path=lambda *parts: os.path.join(tmp, *parts))

    def async_add_executor_job(self, fn, *args):
        fn(*args)


class FakeEntry:
    def __init__(self):
        self.runtime_data = {}
        self.options = {}
        self.unloads = []

    def async_on_unload(self, unsub):
        self.unloads.append(unsub)


class FakeEvent:
    def __init__(self, entity_id, state, stamp=None):
        self.data = {"entity_id": entity_id,
                     "new_state": types.SimpleNamespace(state=state)}
        if stamp is not None:
            self.time_fired_timestamp = stamp


class StartWiringTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        self.hass, self.entry = FakeHass(self.tmp), FakeEntry()
        stages.start(self.hass, self.entry)
        (_, self.listener), = self.hass.bus.listeners

    def rows(self):
        path = os.path.join(self.tmp, "helm_speaker", "timings.jsonl")
        if not os.path.isfile(path):
            return []
        with open(path, encoding="utf-8") as fh:
            return [json.loads(line) for line in fh]

    def feed(self, entity, state, stamp):
        self.listener(FakeEvent(entity, state, stamp))

    def test_the_listener_is_unhooked_when_the_entry_unloads(self):
        self.assertEqual(len(self.entry.unloads), 1)
        self.entry.unloads[0]()
        self.assertEqual(self.hass.bus.listeners, [])

    def test_only_satellites_count_and_event_time_is_used(self):
        self.entry.runtime_data["last_spoken"] = {"ts": 10.0, "text": "x" * 28}
        for entity, state, stamp in [
                ("light.kitchen", "responding", 100.0),   # not a speaker
                ("assist_satellite.o", "listening", 10.0),
                ("assist_satellite.o", "responding", 12.0),
                ("assist_satellite.o", "idle", 14.0)]:
            self.feed(entity, state, stamp)
        (row,) = self.rows()
        self.assertEqual(row["entity"], "assist_satellite.o")
        self.assertEqual(row["responding_s"], 2.0)
        self.assertEqual(row["text_chars"], 28)

    def test_a_sentence_is_used_once_and_only_inside_its_cycle(self):
        # written long before this cycle began: Home Assistant answered itself
        self.entry.runtime_data["last_spoken"] = {"ts": 1.0, "text": "old"}
        for state, stamp in [("listening", 50.0), ("responding", 52.0),
                             ("idle", 54.0)]:
            self.feed("assist_satellite.o", state, stamp)
        (row,) = self.rows()
        self.assertIsNone(row["text_chars"])

    def test_events_without_what_we_need_are_ignored(self):
        bad = FakeEvent("assist_satellite.o", "listening")
        bad.data["new_state"] = None
        self.listener(bad)
        self.listener(types.SimpleNamespace(data={}))

    def test_a_disk_error_is_swallowed(self):
        os.makedirs(os.path.join(self.tmp, "helm_speaker", "timings.jsonl"))
        with self.assertLogs(stages._LOGGER, "ERROR"):
            for state, stamp in [("listening", 1.0), ("responding", 2.0),
                                 ("idle", 3.0)]:
                self.feed("assist_satellite.o", state, stamp)   # no raise

    def test_note_turn_remembers_what_was_spoken(self):
        stages.note_turn(None, self.entry, device_id="d", turn_id="t",
                         text_in="hi", text_out="Hello there", kind="answer",
                         result=result())
        self.assertEqual(self.entry.runtime_data["last_spoken"]["text"],
                         "Hello there")


if __name__ == "__main__":
    unittest.main()
