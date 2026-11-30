"""Model-profile plumbing: entry data and options in, agent_core.Config out.

A config entry carries one live setup (the fields the user typed) plus an
optional ``options`` block holding two named profiles - ``path_a`` and
``path_b``, one active at a time. That is how the benchmark swaps arms
without a restart: rewrite options, rebuild one Config, done. Secrets (the
model key) never leave this module towards a log line: use redact().

Pure standard library so it can be tested without Home Assistant loaded;
only ``agent_core`` is imported, and that is pure too.
"""

import json

from .agent_core import Config
from .const import (
    CONF_AUTO_ROUTE,
    CONF_EXTRA_BODY,
    CONF_EXTRA_HEADERS,
    CONF_MODEL_KEY,
    CONF_MODEL_NAME,
    CONF_MODEL_URL,
    CONF_PROFILE,
    CONF_THINKING,
    CONF_TIMEOUT_S,
    CONF_TOKEN,
    CONF_URL,
    MAX_JSON_FIELD,
    PROFILES,
)
from .route import SMALL_TIMEOUT_S, health_url


def parse_json_field(text):
    """A free-text JSON box in the UI -> (dict_or_None, error_key_or_None)."""
    if text is None:
        return {}, None
    text = str(text).strip()
    if not text:
        return {}, None
    if len(text) > MAX_JSON_FIELD:
        return None, "json_too_long"
    try:
        value = json.loads(text)
    except ValueError:
        return None, "bad_json"
    if not isinstance(value, dict):
        return None, "bad_json"
    return value, None


def profile_from_form(form):
    """Turn one form submission into a stored profile dict."""
    headers, herr = parse_json_field(form.get(CONF_EXTRA_HEADERS))
    body, berr = parse_json_field(form.get(CONF_EXTRA_BODY))
    if herr or berr:
        raise ValueError(herr or berr)
    return {
        "model_url": (form.get(CONF_MODEL_URL) or "").strip().rstrip("/"),
        "model_name": (form.get(CONF_MODEL_NAME) or "").strip(),
        "api_key": form.get(CONF_MODEL_KEY) or None,
        "thinking": bool(form.get(CONF_THINKING, True)),
        "extra_headers": headers or {},
        "extra_body": body or {},
        "timeout_s": float(form.get(CONF_TIMEOUT_S) or 30),
    }


def profiles_from_entry(data, options):
    """Both named profiles for an entry. With no options yet (an entry made
    before profiles existed, or a fresh single setup) both start from the
    live fields, so switching is always safe."""
    stored = (options or {}).get("profiles") or {}
    base = {
        "model_url": data.get(CONF_MODEL_URL) or "",
        "model_name": data.get(CONF_MODEL_NAME) or "",
        "api_key": data.get(CONF_MODEL_KEY),
        "thinking": bool(data.get(CONF_THINKING, True)),
        "extra_headers": data.get("headers") or {},
        "extra_body": data.get("body") or {},
        "timeout_s": float(data.get(CONF_TIMEOUT_S) or 30),
    }
    out = {}
    for name in PROFILES:
        merged = dict(base)
        merged.update(stored.get(name) or {})
        out[name] = merged
    return out


def active_profile(options):
    name = (options or {}).get(CONF_PROFILE)
    return name if name in PROFILES else PROFILES[0]


def _config_for(profile):
    """One stored profile as a Config. The thinking checkbox arrives at an
    OpenAI-style endpoint as the request body's "think" switch (Ollama reads
    that name) when it is on; an explicit entry in the free-form body box
    always wins, so a different server's spelling - or forcing thinking off
    with "think": false - can override it."""
    body = dict(profile["extra_body"])
    if profile["thinking"] and "think" not in body:
        # only inject when on: strict endpoints reject unknown request fields,
        # and the server default already means off for most models
        body["think"] = True
    return Config(
        model_url=profile["model_url"],
        model_name=profile["model_name"],
        api_key=profile["api_key"] or None,
        extra_headers=dict(profile["extra_headers"]),
        extra_body=body,
        thinking=profile["thinking"],
        timeout_s=profile["timeout_s"],
    )


def build_model_config(data, options):
    """The Config for the active profile. The hub fields are deliberately
    not here: escalation to a second model endpoint is only what a profile's
    own extra settings give it; the household hub runs through hubapi."""
    return _config_for(profiles_from_entry(data, options)[active_profile(options)])


def build_route(data, options):
    """The two brains the nothing-loaded route chooses between.

    ``flash`` is the path_b profile as saved (Strata's now lane). ``small`` is
    the path_a profile, the 4B on Ollama, with its thinking switched OFF
    whatever the saved profile says: a spoken request cannot wait for a
    thinking pass, and the saved path_a profile was made with it on. Its
    escalation lane is path_b with path_b's own key, headers, body and time
    budget, so a request the small model cannot finish goes to Flash set up
    the way Flash is set up.

    The route is off (``enabled`` False) when the option says so, or when the
    two profiles do not differ (a fresh entry whose profiles both came from
    the same fields has nothing to choose between)."""
    profiles = profiles_from_entry(data, options)
    opts = options or {}
    flash = _config_for(profiles["path_b"])
    small_profile = dict(profiles["path_a"])
    small_body = {k: v for k, v in small_profile["extra_body"].items()
                  if k != "think"}
    small_body["think"] = False
    small_profile["extra_body"] = small_body
    small_profile["thinking"] = False
    small_profile["timeout_s"] = min(float(small_profile["timeout_s"]),
                                     SMALL_TIMEOUT_S)
    small = _config_for(small_profile)
    small.escalate_url = flash.model_url
    small.escalate_model = flash.model_name
    small.escalate_api_key = flash.api_key
    small.escalate_extra_headers = dict(flash.extra_headers)
    small.escalate_extra_body = dict(flash.extra_body)
    small.escalate_timeout_s = flash.timeout_s
    distinct = (small.model_url, small.model_name) != (flash.model_url,
                                                      flash.model_name)
    return {
        "enabled": bool(opts.get(CONF_AUTO_ROUTE, True)) and distinct
                   and bool(small.model_url) and bool(flash.model_url),
        "small": small,
        "flash": flash,
        "health_url": opts.get("strata_health_url") or health_url(flash.model_url),
    }


# A header name that smells like a secret has no business in a log line.
_SECRETISH = ("key", "token", "auth", "secret", "subscription")


def redact(profile):
    """A logging-safe view of a profile: the key becomes ***, and so does any
    header value whose *name* says auth, key or token."""
    out = dict(profile)
    if out.get("api_key"):
        out["api_key"] = "***"
    headers = out.get("extra_headers")
    if isinstance(headers, dict):
        out["extra_headers"] = {
            name: ("***" if any(word in str(name).lower() for word in _SECRETISH)
                   else value)
            for name, value in headers.items()}
    return out
