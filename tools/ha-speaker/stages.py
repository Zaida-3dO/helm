"""Per-stage timing records for the benchmark (plan section 5).

One record per turn, written through timings.TimingWriter. The fields are
fixed: ``stage_ms`` holds durations, ``t`` absolute millisecond stamps.
A field stays null when no component can observe it - we never invent a
number. What this build can really see:

* the speaker capture and transcription window (stt.py hands its own
  measurements over through runtime_data["stt_last"]);
* prompt, model and tool durations from agent_core's TurnResult;
* the speaker's own state changes (listening, processing, responding, idle)
  are watched by SatelliteWatcher below and written as their own
  "satellite_cycle" rows: how long the speaker spent answering against how
  long the sentence should take to say. A long answer stretched over a short
  sentence is how choppy or stalled playback shows up;
* the exact wake word and TTS stamps are not observable from inside this
  integration (the assist pipeline pushes those only to websocket
  subscribers), so the turn row keeps them null unless a caller supplies them.

The pure part (StageLog) runs without Home Assistant; start() wires it to
a live hass.
"""

import logging
import time

from .timings import TimingWriter

_LOGGER = logging.getLogger(__name__)

TIMINGS_DIRNAME = "helm_speaker"
STT_FRESH_SECONDS = 15.0  # join a capture only if it just happened
SAT_DOMAIN_PREFIX = "assist_satellite."
SAT_TEXT_FRESH_SECONDS = 90.0   # the sentence a cycle spoke was written this recently
SPEECH_CHARS_PER_SECOND = 14.0  # about what Piper takes to say plain English
SPEECH_SETUP_S = 1.0            # fixed cost before the first word is heard
STRETCH_FLAG = 1.6              # answering this much longer than the words need


class StageLog:
    """Assembles and writes one record per turn."""

    def __init__(self, writer):
        self.writer = writer

    def finish_turn(self, *, turn_id, device=None, profile=None, result,
                    kind=None, tags=None, text_in=None, text_out=None,
                    stt=None, sat=None, now=None):
        """result: agent_core TurnResult (or anything exposing the same
        attributes). stt/sat are optional dicts from whoever can observe
        those stages. Keys not seen are null."""
        now = time.time() if now is None else now
        timings = getattr(result, "timings", None) or {}
        model_ms = timings.get("model_ms") or []
        tool_ms = timings.get("tool_ms") or []
        stt = stt or {}
        sat = sat or {}

        t_wake = _ms(stt.get("listen_start_ts"))
        t_stt_done = _ms(stt.get("done_ts"))
        t_model_start = None
        if timings.get("total_ms") is not None and model_ms:
            # the agent knows when its first call began, relative to turn
            # start; only an upper bound against "now" is available here
            t_model_start = int(now * 1000) - int(timings["total_ms"]) \
                + (int(timings.get("prompt_ms") or 0))
        t_answer_ready = int(now * 1000)

        stage_ms = {
            "wake_to_listen": None,
            "speech": _sec_ms(stt.get("listened_s")),
            "stt": _sec_ms(stt.get("stt_ms")),
            "prompt": timings.get("prompt_ms"),
            "model": int(sum(model_ms)) if model_ms else None,
            "tool": [int(v) for v in tool_ms] or None,
            "answer_ready": timings.get("total_ms"),
            "tts": None,
        }
        t = {
            "wake": t_wake,
            "speech_end": _ms(stt.get("collected_ts")),
            "stt_done": t_stt_done,
            "model_start": t_model_start,
            "model_done": None,  # not separately observed; model_ms gives the sum
            "tool_done": None,
            "answer_ready": t_answer_ready,
            "tts_start": _ms(sat.get("tts_start_ts")),
            "tts_end": _ms(sat.get("tts_end_ts")),
        }

        record = {
            "ts": round(now, 3),
            "turn_id": turn_id,
            "device": device or None,
            "profile": profile,
            "model": getattr(result, "model_used", None),
            "prompt_hash": getattr(result, "prompt_hash", None),
            "tags": tags or {},
            "stage_ms": stage_ms,
            "t": t,
            "tool_calls": getattr(result, "tool_calls", None) or [],
            "kind": kind or getattr(result, "kind", None),
        }
        if text_in is not None:
            record["text_in"] = text_in
        if text_out is not None:
            record["text_out"] = text_out
        # A5 in review terms: the model said nothing but a tool did the work,
        # and we spoke the tool's own line - worth marking on the row so the
        # benchmark can tell that answer apart from a generated one
        if getattr(result, "empty_final", False):
            record["empty_final"] = True
        # the home-control gate: words forced back through a tool call
        # (guard_reprompt) and/or a success claim replaced by our own honest
        # sentence (guard_blocked) - rows the benchmark must not count as clean
        if getattr(result, "guard_reprompt", False):
            record["guard_reprompt"] = True
        if getattr(result, "guard_blocked", False):
            record["guard_blocked"] = True
        self.writer.append(record)
        return record


class SatelliteWatcher:
    """Turns the speaker's state changes into one row per spoken answer.

    A cycle starts when the speaker leaves idle and ends when it is idle
    again. For each cycle the row has the seconds spent listening,
    processing and responding, and - when the sentence it spoke is known -
    how long that sentence should take to say and how many times longer the
    answer really took (``stretch``). Playback that stutters or stalls
    makes ``responding_s`` run long against the words, so a stretch well
    above 1 on a short sentence is the sign to look at the speaker's
    network. Pure: the caller passes the clock and the spoken text lookup.
    """

    def __init__(self, writer, spoken_text=None):
        self.writer = writer
        # callable(entity_id, cycle_start, now) -> the sentence this cycle
        # spoke, or None when no turn wrote one inside it (Home Assistant's
        # own answers, announcements and timer alarms have no sentence)
        self.spoken_text = spoken_text
        self._cycles = {}                # entity_id -> {state: first stamp}
        self._last = {}                  # entity_id -> last state seen

    def observe(self, entity_id, state, now):
        """One state change. Returns the written row when a cycle ended."""
        state = str(state or "")
        previous = self._last.get(entity_id)
        self._last[entity_id] = state
        if state == previous:
            return None
        if state in ("idle", "unavailable", "unknown"):
            cycle = self._cycles.pop(entity_id, None)
            if cycle and "responding" in cycle and state == "idle":
                return self._finish(entity_id, cycle, now)
            return None
        cycle = self._cycles.setdefault(entity_id, {})
        row = None
        if "responding" in cycle and state in ("listening", "processing"):
            # a new exchange began without passing through idle (a wake during
            # playback, a follow-up): close the old one as cut short, with no
            # stretch, and start again so the two never merge into one row
            row = self._finish(entity_id, cycle, now, interrupted=True)
            cycle = self._cycles[entity_id] = {}
        cycle.setdefault(state, now)
        return row

    def _finish(self, entity_id, cycle, now, interrupted=False):
        listening = cycle.get("listening")
        processing = cycle.get("processing")
        responding = cycle["responding"]

        def span(a, b):
            return None if a is None or b is None else round(b - a, 2)

        start = min(cycle.values())
        text = None
        if not interrupted:
            try:
                text = (self.spoken_text(entity_id, start, now)
                        if self.spoken_text else None)
            except Exception:  # noqa: BLE001 - bookkeeping only
                text = None
        row = {
            "kind": "satellite_cycle",
            "ts": round(now, 3),
            "entity": entity_id,
            "listening_s": span(listening, processing if processing
                                is not None else responding),
            "processing_s": span(processing, responding),
            "responding_s": span(responding, now),
            "text_chars": len(text) if text else None,
        }
        if interrupted:
            row["interrupted"] = True
        if text:
            expected = SPEECH_SETUP_S + len(text) / SPEECH_CHARS_PER_SECOND
            row["expected_speech_s"] = round(expected, 2)
            stretch = round(row["responding_s"] / expected, 2)
            row["stretch"] = stretch
            if stretch >= STRETCH_FLAG:
                row["slow_playback"] = True
        self.writer.append(row)
        return row


def _ms(ts_seconds):
    return None if ts_seconds is None else int(float(ts_seconds) * 1000)


def _sec_ms(seconds):
    return None if seconds is None else int(round(float(seconds) * 1000))


def start(hass, entry):
    """Create the stage log for this entry (called from async_setup_entry)."""
    path = hass.config.path(TIMINGS_DIRNAME, "timings.jsonl")
    log = StageLog(TimingWriter(path))
    entry.runtime_data["stages"] = log

    def spoken_text(entity_id, cycle_start, now):
        # the sentence a turn wrote while this cycle was running, used once
        last = (entry.runtime_data or {}).pop("last_spoken", None)
        if last and last["ts"] >= cycle_start - 1.0:
            return last["text"]
        return None

    def write(row):
        try:
            log.writer.append(row)
        except Exception:  # noqa: BLE001 - bookkeeping after speech
            _LOGGER.exception("could not write a satellite timing row")

    class _OffLoopWriter:
        """The append is disk I/O: keep it off the event loop."""

        def append(self, row):
            hass.async_add_executor_job(write, row)

    watcher = SatelliteWatcher(_OffLoopWriter(), spoken_text)

    def on_state(event):
        entity_id = event.data.get("entity_id") or ""
        if not entity_id.startswith(SAT_DOMAIN_PREFIX):
            return
        new = event.data.get("new_state")
        if new is None:
            return
        try:
            stamp = getattr(event, "time_fired_timestamp", None)
            watcher.observe(entity_id, new.state,
                            time.time() if stamp is None else stamp)
        except Exception:  # noqa: BLE001 - bookkeeping must never touch speech
            _LOGGER.exception("could not note a speaker state change")

    # Home Assistant runs a plain function on a worker thread; this one must
    # run on the event loop (async_add_executor_job is not thread-safe).
    try:
        from homeassistant.core import callback  # noqa: PLC0415
        on_state = callback(on_state)
    except ImportError:  # plain-python tests: no Home Assistant
        pass
    unsub = hass.bus.async_listen("state_changed", on_state)
    if hasattr(entry, "async_on_unload"):
        entry.async_on_unload(unsub)
    _LOGGER.debug("helm_speaker timings go to %s", path)


def take_stt(entry, done_not_before):
    """Pop the stt.py measurement if it is fresh enough to belong to this
    turn (single-speaker join: the newest capture wins)."""
    last = (entry.runtime_data or {}).pop("stt_last", None)
    if not last:
        return None
    try:
        if float(last.get("done_ts") or 0.0) < done_not_before:
            return None
    except (TypeError, ValueError):
        return None
    return last


def note_turn(hass, entry, *, device_id, turn_id, text_in, text_out, kind,
              result):
    """Best effort: a timing record must never break or delay speech."""
    log = (entry.runtime_data or {}).get("stages")
    if log is None:
        return
    options = entry.options or {}
    profile = options.get("profile") or "path_a"
    if text_out:
        # the speaker's next answering cycle will be speaking this sentence
        entry.runtime_data["last_spoken"] = {"ts": time.time(),
                                             "text": str(text_out)}
    stt = take_stt(entry, time.time() - STT_FRESH_SECONDS)

    def write():
        try:
            log.finish_turn(
                turn_id=turn_id, device=device_id, profile=profile,
                result=result, kind=kind, tags=getattr(result, "tags", None),
                text_in=text_in, text_out=text_out, stt=stt)
        except Exception:  # noqa: BLE001 - bookkeeping after speech
            _LOGGER.exception("could not write timing record for %s",
                              turn_id[:8])

    if hass is not None and hasattr(hass, "async_add_executor_job"):
        # the append is disk I/O: keep it off the event loop (Home Assistant
        # warns loudly about blocking writes there). Fire and forget - write()
        # swallows its own failures.
        hass.async_add_executor_job(write)
    else:
        write()  # plain-python tests and replay: no loop to protect
