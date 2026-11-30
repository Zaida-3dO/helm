"""Which brain answers this turn: Flash while Strata has it loaded, the small
model while it does not.

Strata unloads its model after fifteen idle minutes. The first spoken request
after that waits about 22 s while Flash loads again. The 4B on Ollama
(qwen3.5:4b, thinking off) answers the same request with its first word in
about 7.6 s, so before each turn this module looks at Strata's own ``/health``
answer (it is open, needs no key, and carries ``"loaded": true|false``):

    loaded            -> Flash, exactly as before
    not loaded        -> the small model, unless the request is a bigger one,
                         which goes straight to Flash and pays the reload
    nothing listening -> the small model for everything (Flash cannot answer)
    cannot tell       -> Flash, exactly as before (no change from today)

``pick_route`` is pure. ``strata_loaded`` takes the same transport interface
as ``hubapi`` and ``agent_core`` (``await transport.request(method, url,
headers=..., data=..., timeout=...) -> (status, body)``), so it is tested with
an in-memory fake. Standard library only, plus the two small sibling modules.
"""

import json
import logging
import re
import time
from collections import namedtuple
from urllib.parse import urlsplit

from .agent_core import is_home_control
from .const import GPU_LEASE_SERVICE, LEASE_REPEAT_S
from .errors import RequestTimeout, TransportError

_LOGGER = logging.getLogger(__name__)

ROUTE_FLASH = "flash"
ROUTE_SMALL = "small"

# Strata answers /health in a few milliseconds; a hung or busy answer must not
# hold the turn up, and "cannot tell" falls back to today's Flash path.
HEALTH_TIMEOUT_S = 1.5

# The small model's own time budget. Past it the turn goes to Flash anyway
# (agent_core's one retry on the escalation endpoint), so a slow 4B costs a
# few seconds, never a dead end. Together with a cold Flash (30 s plus slack)
# a whole turn stays under the minute the satellite's stuck-turn check waits.
SMALL_TIMEOUT_S = 15.0

Route = namedtuple("Route", "name why")

# strata_loaded's answer when the connection itself is refused or unreachable
STRATA_DOWN = "down"


def health_url(model_url):
    """Strata's open /health address, from the address of its chat endpoint."""
    parts = urlsplit(str(model_url or ""))
    if not parts.scheme or not parts.netloc:
        return None
    return "%s://%s/health" % (parts.scheme, parts.netloc)


async def strata_loaded(transport, url, timeout=HEALTH_TIMEOUT_S):
    """True when Strata says its model is loaded, False when it says not,
    STRATA_DOWN when nothing is listening at all, None when it cannot be told:
    a slow answer, a wrong status, anything that is not the expected JSON."""
    if not url:
        return None
    try:
        status, raw = await transport.request("GET", url, headers={},
                                              data=None, timeout=timeout)
    except (RequestTimeout, TimeoutError):
        return None
    except TransportError:
        return STRATA_DOWN
    if status != 200:
        return None
    try:
        payload = json.loads(raw.decode("utf-8"))
    except (ValueError, AttributeError, UnicodeDecodeError):
        return None
    loaded = payload.get("loaded") if isinstance(payload, dict) else None
    return loaded if isinstance(loaded, bool) else None


# --------------------------------------------------------------------------
# what counts as a "bigger" request. The small model is good at the house
# (it matched the expected tool call 14 times in 15 in the benchmark), at the
# time and date, at jokes and small talk. It is the wrong brain for a request
# that asks for an explanation, something written, a comparison or a plan, or
# that simply runs long. Those go to Flash even when Flash has to reload first.
# A house request never counts as bigger: the lights are what the 4B is for,
# however many of them the sentence lists.

BIG_WORD_COUNT = 25

_BIG_WORDS = frozenset("""
explain explanation summarise summarize summary compare comparison translate
translation essay story poem recipe itinerary outline draft brainstorm
recommend recommendation analyse analyze
""".split())

_BIG_PHRASES = (
    "tell me about", "how does", "how do", "how would", "why does", "why do",
    "why is", "why are", "why did", "why would", "what causes",
    "difference between", "pros and cons", "step by step", "write me",
    "write a", "help me plan", "plan a", "should i",
)

_WORDS = re.compile(r"[a-z0-9']+")


def is_big_request(text, ctx=None):
    """True for a request the small model should not take."""
    if not isinstance(text, str) or not text.strip():
        return False
    if is_home_control(text, ctx):
        return False
    words = _WORDS.findall(text.lower())
    if len(words) >= BIG_WORD_COUNT:
        return True
    if set(words) & _BIG_WORDS:
        return True
    padded = " " + " ".join(words) + " "
    return any((" %s " % phrase) in padded for phrase in _BIG_PHRASES)


def pick_route(loaded, text, ctx=None):
    """The route for one turn. ``loaded`` is strata_loaded's answer."""
    if loaded is True:
        return Route(ROUTE_FLASH, "strata_loaded")
    if loaded == STRATA_DOWN:
        return Route(ROUTE_SMALL, "strata_down")
    if loaded is None:
        return Route(ROUTE_FLASH, "strata_unknown")
    if is_big_request(text, ctx):
        return Route(ROUTE_FLASH, "big_request")
    return Route(ROUTE_SMALL, "strata_unloaded")


async def open_gpu_lease(hass, runtime):
    """Ask the GPU wrapper for the 4B through the RESTful command Home
    Assistant already holds the wrapper's bearer token for (the token never
    reaches this component). Never raises. Does nothing when that command is
    not installed - the 4B then loads by itself on its first call, as it did
    before the wrapper existed - or when it was asked for a moment ago (a
    lease is idempotent per holder, so a second ask would only be noise).
    ``runtime`` is the entry's runtime dict; it remembers the last ask."""
    now = time.monotonic()
    last = runtime.get("lease_at")
    if last is not None and now - last < LEASE_REPEAT_S:
        return False
    domain, service = GPU_LEASE_SERVICE
    if not hass.services.has_service(domain, service):
        return False
    runtime["lease_at"] = now
    try:
        await hass.services.async_call(domain, service, {}, blocking=True)
    except Exception:  # noqa: BLE001 - the lease is a head start, never a need
        _LOGGER.warning("helm_speaker could not open the GPU lease",
                        exc_info=True)
        return False
    return True
