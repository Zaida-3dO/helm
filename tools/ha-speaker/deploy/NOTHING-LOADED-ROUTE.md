# Going live: the nothing-loaded route, the "which lights" rule, faster dimming

Built 30 Nov 2026 on `feat/speaker-route` (on top of `feat/speaker-agent` 4e003581).
Nothing here has been copied into Home Assistant yet.

## 1. The component (route + lights rule)

1. `powershell -File tools\ha-speaker\deploy\install-speaker.ps1 -WhatIf`, then without `-WhatIf`.
   It backs up `H:\custom_components\helm_speaker` to `H:\custom_components_backup_helm_speaker_<time>`,
   copies the runtime files (`route.py` is new) and the translations, and checks the copy by hash.
2. Check the NAS load (rule `home-and-servers`: wait above about 8 on 4 cores), then **restart Home Assistant**.
   A reload of the integration is not enough: Python files are only read again at start.
3. Nothing to configure. The route is on by default. It uses the two saved profiles:
   `path_b` = Flash through Strata's now lane, `path_a` = the 4B on Ollama. The saved `path_a` has
   thinking on; the route turns it off for itself (the saved profile is not edited).
   Switch it off with Settings -> Helm Speaker -> Configure -> "Pick the model by itself" (then the
   `input_select.helm_speaker_path` choice rules again, as before).
4. UNDO: copy the backup folder back over `H:\custom_components\helm_speaker` and restart.

## 2. Ready the 4B while the person is still speaking (optional, one automation)

Without this the 4B's GPU lease is asked for at the start of the turn, in the background, and the
4B loads about as fast as the first request needs it (7.6 s to first word in the benchmark). With it
the load overlaps the speech and the speech-to-text step. In `H:\packages\voice_warmup.yaml`
replace the automation `helm_speaker_lease_on_wake` with:

```yaml
  - id: helm_speaker_lease_on_wake
    alias: "Voice: ready the 4B on wake word when Strata has nothing loaded"
    description: "helm_speaker.prepare looks at Strata's /health and, only if its model is not loaded, asks the GPU wrapper for the 4B (through rest_command.gpu_lease_open)."
    mode: single
    triggers:
      - trigger: state
        entity_id: assist_satellite.home_assistant_voice_098f30_assist_satellite
        to: "listening"
    actions:
      - action: helm_speaker.prepare
        continue_on_error: true
```

Back up the file first, then Developer tools -> YAML -> Reload automations. `rest_command.gpu_lease_open`
and the secret `gpu_wrapper_auth` stay exactly as they are: the wrapper's token never goes into the
component. UNDO: put the old automation back and reload automations.

## 3. Faster dimming (one file, no restart)

`deploy/helm_light_dim.yaml` -> `H:\custom_sentences\en\helm_light_dim.yaml` (new folder), then run the
action `conversation.reload` (Developer tools -> Actions). Undo: delete the file, run it again.

## What to test (the live steps are the user's: they change lights)

1. With Strata loaded (use it, or send it one request), say "Hey Jarvis, what time is it": answers as
   before. The Home Assistant log has a `helm_speaker timing` line; the stages file row carries
   `route: flash`.
2. Wait for Strata's 15-minute idle unload (GET `http://192.168.1.160:18731/health` shows
   `"loaded": false`), then ask "what's the temperature in the kitchen" or "tell me a joke": the row
   says `route: small`, the first word comes in about 7 to 8 s instead of 22.
3. Same state, ask "explain how a heat pump works": the row says `route: flash, route_why: big_request`
   and takes the reload time. Expected.
4. In the Home office say "turn on the lights": only the main Home office light comes on, not the
   curtain light or the Horizon strip. "Turn off all the lights" turns off all three. "Turn on the home
   office lights" still means all three, as before.
5. After section 3 is installed, say "dim the home office lights to forty percent" slowly and clearly:
   done in under a second, and the log shows Home Assistant's own answer, no model turn.
