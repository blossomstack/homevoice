# Management API

What the homevoice app uses to manage the server. Base URL: the server's public address (`HOMEVOICE_PUBLIC_URL`, at home `https://potato.lan.tthh.ca`). JSON in and out; errors are `{"error": "<code>", "message": "<text>"}`.

## Pairing a phone

There are no accounts. A phone pairs by a code that the speakers say out loud, so only someone in the home can pair.

1. `POST /api/pair/start {"name": "Shawn's iPhone"}` → `{"pairing_id", "expires_in": 300}`. Every connected speaker says a 6-digit code twice. `409 no_speaker` when no speaker is connected; `429 busy` with 3 pairings already open.
2. `POST /api/pair/finish {"pairing_id", "code": "482917"}` → `{"token", "device": {"id", "name", "created_at", "last_seen"}}`. `403 wrong_code` (5 tries), `410 expired`.

Every other call sends `Authorization: Bearer <token>`; without a valid one: `401 unpaired` (the phone was removed: pair again). The server keeps only a hash of the token.

## Calls

| Call | Does |
|---|---|
| `GET /api/status` | `{"device", "speakers": [{"name", "connected_at", "state": "idle"\|"listening"\|"replying", "volume": 0-31, "muted": bool}], "timers": [{"label", "seconds_left"}], "settings", "calendar"}` |
| `PUT /api/settings` | Replaces the settings (send them all), returns what was saved after clamping: `{"speaking_speed": 0.6-1.2, "wake_threshold": 0.05-0.6, "model", "effort": "low"\|"medium"\|"high", "location", "default_volume": 0-31, "archive": bool, "audio_retention_days": 1-3650, "summaries_at_home": bool}` |
| `POST /api/speakers/{name}/volume {"value": 0-31}` | `{name}` = a speaker, or `all` |
| `POST /api/speakers/{name}/say {"text"}` | The speaker says it (≤ 500 characters) |
| `POST /api/speakers/{name}/mute {"muted": bool}` | Asks the speaker to turn its microphones off/on. The status (`speakers[].muted`) changes when the speaker confirms. |
| `POST /api/timers/cancel {"label"}` | Empty label cancels all → `{"cancelled", "timers"}` |
| `GET /api/memory` | `[{"id", "text", "created_at"}]`: what Potato remembers |
| `POST /api/memory {"text"}`, `PUT /api/memory/{id} {"text"}`, `DELETE /api/memory/{id}` | Edit it |
| `GET /api/conversations?before=<id>&limit=<n>` | Newest first: `[{"id", "at", "speaker", "kind": "heard"\|"said"\|"quiet"\|"tool", "text"}]`. Kept 30 days. |
| `DELETE /api/conversations` | Clears the log → `{"deleted"}` |
| `GET /api/missed` | Wakes that heard no request: `[{"file", "raw", "speaker", "at"}]`, newest first |
| `GET /api/missed/{file}` | The WAV (16 kHz). `DELETE` removes it and its raw twin. |
| `GET /api/transcript?day=YYYY-MM-DD` | `{"day", "utterances": [{"id", "speaker", "who": "room"\|"potato", "start_ms", "end_ms", "text"}]}`, oldest first; default today (server's local day) |
| `GET /api/transcript/search?q=` | Newest first, up to 100 utterances containing `q`, any day |
| `GET /api/transcript/{id}/audio` | The utterance as WAV; `410 expired` once past the audio retention |
| `DELETE /api/transcript?day=` | Deletes a day's text and audio |
| `GET /api/summary?day=` | `{"day", "summary": {"day", "text", "model", "created_at"} \| null, "running": bool}` |
| `POST /api/summary?day=` | `202`: (re)writes the day's summary in the background; poll GET until `running` is false |
| `POST /api/voicetests {"speaker"?}` | Starts a voice test on a speaker (default: the first connected) → the test: `{"id", "speaker", "created_ms", "lines": [{"n", "station", "hint", "text", "echo", "wait"}], "takes": {n: take}, "score", "error", "scoring"}` |
| `GET /api/voicetests`, `GET /api/voicetests/{id}`, `DELETE /api/voicetests/{id}` | Past tests, newest first; one test; delete one |
| `POST /api/voicetests/{id}/takes/{n}/start` | Records line `n` from every mic (Potato talks over `echo` lines). Stay quiet for `wait` seconds, then read. `409 muted` / `no_speaker`. |
| `POST /api/voicetests/{id}/takes/{n}/stop` | Keeps the take → `{"seconds", "channels", "noise_db", "speech_db", "peak_db", "clipped"}` (dBFS: the room before reading, the loud parts of the reading, the loudest sample) |
| `POST /api/voicetests/{id}/score` | `202`: scores every take in the background (poll the test until `scoring` is false). `score.variants`, best first: `[{"name", "label", "live", "error_rate", "stations": [{"station", "error_rate"}], "woke", "wake_lines", "false_wakes"}]`; `score.takes`: `[{"n", "heard": [{"variant", "text", "errors", "words", "woke"}]}]` |
| `GET /api/voicetests/{id}/takes/{n}/audio?variant=` | The take as heard through a variant (`live`, `mix`, `echo`, `beam`, `beam_live`) as mono WAV, or `raw` for every channel |
| `GET /api/devices`, `DELETE /api/devices/{id}` | Paired phones |
| `GET /api/calendar` | `{"configured": bool, "accounts": [{"id", "person", "email", "created_at"}]}` |
| `POST /api/calendar/connect {"person": "Mom"}` | `{"url"}`: open it in a web sign-in sheet with callback scheme `homevoice`. Google returns to `/oauth/google/callback`, which ends at `homevoice://calendar?status=connected&email=…` or `?status=failed&message=…`. `503 not_configured` without a Google client on the server. |
| `GET /api/calendar/events?days=7` | `{"events": [{"person", "calendar", "title", "start", "end", "all_day", "location"}], "problems": [..]}` |
| `DELETE /api/calendar/{id}` | Disconnects an account |

Times are Unix seconds unless noted; event `start`/`end` are RFC 3339 (or `YYYY-MM-DD` when `all_day`).

## Google Calendar on the server

Set `GOOGLE_CLIENT_ID` and `GOOGLE_CLIENT_SECRET` from a Google Cloud OAuth client of type "Web application" whose authorized redirect URI is `<HOMEVOICE_PUBLIC_URL>/oauth/google/callback`. Scopes asked for: `calendar.events` and `calendar.calendarlist.readonly`. Publish the consent screen ("In production"): in testing mode Google expires the tokens after 7 days.
