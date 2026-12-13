//! The management API the homevoice app uses (see API.md). Phones pair by a code that a
//! speaker says out loud, so only someone in the home can pair; after that every call
//! carries the phone's own bearer token.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::google::Google;
use crate::home::{Announce, Home};
use crate::store::{Device, Settings, Store};
use crate::summary::{Summarizer, day_bounds};
use crate::voicetest::VoiceTests;

const PAIR_TTL: Duration = Duration::from_secs(5 * 60);
const PAIR_ATTEMPTS: u32 = 5;

pub struct Api {
    pub store: Arc<Store>,
    pub home: Arc<Home>,
    pub google: Option<Arc<Google>>,
    pub summaries: Arc<Summarizer>,
    pub tests: Arc<VoiceTests>,
    pub data: PathBuf,
    pairings: Mutex<HashMap<String, Pairing>>,
}

struct Pairing {
    code: String,
    name: String,
    started: Instant,
    attempts: u32,
}

impl Api {
    pub fn new(
        store: Arc<Store>,
        home: Arc<Home>,
        google: Option<Arc<Google>>,
        summaries: Arc<Summarizer>,
        tests: Arc<VoiceTests>,
        data: PathBuf,
    ) -> Arc<Self> {
        Arc::new(Api { store, home, google, summaries, tests, data, pairings: Mutex::default() })
    }
}

pub fn router(api: Arc<Api>) -> Router {
    Router::new()
        .route("/api/pair/start", post(pair_start))
        .route("/api/pair/finish", post(pair_finish))
        .route("/api/status", get(status))
        .route("/api/settings", put(put_settings))
        .route("/api/speakers/{name}/volume", post(speaker_volume))
        .route("/api/speakers/{name}/say", post(speaker_say))
        .route("/api/speakers/{name}/mute", post(speaker_mute))
        .route("/api/timers/cancel", post(cancel_timer))
        .route("/api/memory", get(list_notes).post(add_note))
        .route("/api/memory/{id}", put(edit_note).delete(delete_note))
        .route("/api/conversations", get(conversations).delete(clear_conversations))
        .route("/api/missed", get(missed))
        .route("/api/missed/{file}", get(missed_file).delete(delete_missed))
        .route("/api/transcript", get(transcript).delete(delete_transcript))
        .route("/api/transcript/search", get(search_transcript))
        .route("/api/transcript/{id}/audio", get(utterance_audio))
        .route("/api/summary", get(get_summary).post(make_summary))
        .route("/api/voicetests", get(list_voicetests).post(create_voicetest))
        .route("/api/voicetests/{id}", get(get_voicetest).delete(delete_voicetest))
        .route("/api/voicetests/{id}/takes/{n}/start", post(start_take))
        .route("/api/voicetests/{id}/takes/{n}/stop", post(stop_take))
        .route("/api/voicetests/{id}/takes/{n}/audio", get(take_audio))
        .route("/api/voicetests/{id}/score", post(score_voicetest))
        .route("/api/devices", get(devices))
        .route("/api/devices/{id}", delete(delete_device))
        .route("/api/calendar", get(calendar))
        .route("/api/calendar/connect", post(calendar_connect))
        .route("/api/calendar/events", get(calendar_events))
        .route("/api/calendar/{id}", delete(delete_calendar))
        .route("/oauth/google/callback", get(google_callback))
        .with_state(api)
}

type ApiResult = Result<Response, Response>;

fn err(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (status, Json(json!({"error": code, "message": message.into()}))).into_response()
}

fn internal(e: anyhow::Error) -> Response {
    tracing::warn!("api: {e:#}");
    err(StatusCode::INTERNAL_SERVER_ERROR, "internal", format!("{e:#}"))
}

fn ok(v: impl serde::Serialize) -> ApiResult {
    Ok(Json(v).into_response())
}

fn hash(token: &str) -> String {
    Sha256::digest(token.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// The paired phone making this call.
fn device(api: &Api, headers: &HeaderMap) -> Result<Device, Response> {
    let token = headers.get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("");
    if token.is_empty() {
        return Err(err(StatusCode::UNAUTHORIZED, "unpaired", "pair this phone first"));
    }
    match api.store.device_by_token(&hash(token)) {
        Ok(Some(d)) => Ok(d),
        Ok(None) => Err(err(StatusCode::UNAUTHORIZED, "unpaired", "this phone was removed or never paired")),
        Err(e) => Err(internal(e)),
    }
}

// Pairing.

#[derive(Deserialize)]
struct PairStart {
    name: String,
}

async fn pair_start(State(api): State<Arc<Api>>, Json(body): Json<PairStart>) -> ApiResult {
    if api.home.speakers().is_empty() {
        return Err(err(StatusCode::CONFLICT, "no_speaker", "no speaker is connected to say the code"));
    }
    let mut pairings = api.pairings.lock().unwrap();
    pairings.retain(|_, p| p.started.elapsed() < PAIR_TTL);
    if pairings.len() >= 3 {
        return Err(err(StatusCode::TOO_MANY_REQUESTS, "busy", "too many pairings in progress; wait a few minutes"));
    }
    let code = format!("{:06}", rand::random::<u32>() % 1_000_000);
    let id = format!("{:032x}", rand::random::<u128>());
    let name = body.name.trim().chars().take(60).collect::<String>();
    pairings.insert(
        id.clone(),
        Pairing { code: code.clone(), name: if name.is_empty() { "Phone".into() } else { name }, started: Instant::now(), attempts: 0 },
    );
    drop(pairings);
    tracing::debug!(%code, "pairing code"); // off unless RUST_LOG asks: the speaker is the only channel
    let digits = code.chars().map(String::from).collect::<Vec<_>>().join(", ");
    api.home.announce(Announce::Say { speaker: None, text: format!("Your pairing code is {digits}. Once more: {digits}.") });
    ok(json!({"pairing_id": id, "expires_in": PAIR_TTL.as_secs()}))
}

#[derive(Deserialize)]
struct PairFinish {
    pairing_id: String,
    code: String,
}

async fn pair_finish(State(api): State<Arc<Api>>, Json(body): Json<PairFinish>) -> ApiResult {
    let mut pairings = api.pairings.lock().unwrap();
    let Some(p) = pairings.get_mut(&body.pairing_id).filter(|p| p.started.elapsed() < PAIR_TTL) else {
        return Err(err(StatusCode::GONE, "expired", "that code expired; start again"));
    };
    let given: String = body.code.chars().filter(char::is_ascii_digit).collect();
    if given != p.code {
        p.attempts += 1;
        if p.attempts >= PAIR_ATTEMPTS {
            pairings.remove(&body.pairing_id);
            return Err(err(StatusCode::GONE, "expired", "too many wrong codes; start again"));
        }
        return Err(err(StatusCode::FORBIDDEN, "wrong_code", "that's not the code the speaker said"));
    }
    let name = p.name.clone();
    pairings.remove(&body.pairing_id);
    drop(pairings);
    let token = format!("{:032x}{:032x}", rand::random::<u128>(), rand::random::<u128>());
    let device = api.store.add_device(&name, &hash(&token)).map_err(internal)?;
    tracing::info!(device = %device.name, "phone paired");
    ok(json!({"token": token, "device": device}))
}

// Status and settings.

async fn status(State(api): State<Arc<Api>>, headers: HeaderMap) -> ApiResult {
    let me = device(&api, &headers)?;
    ok(json!({
        "device": me,
        "speakers": api.home.speakers(),
        "timers": api.home.timers(),
        "settings": api.store.settings(),
        "calendar": calendar_json(&api).map_err(internal)?,
    }))
}

async fn put_settings(State(api): State<Arc<Api>>, headers: HeaderMap, Json(body): Json<Settings>) -> ApiResult {
    device(&api, &headers)?;
    ok(api.store.update_settings(|s| *s = body).map_err(internal)?)
}

// Speakers and timers.

#[derive(Deserialize)]
struct Volume {
    /// 0-31, the speaker's volume scale.
    value: i32,
}

/// `name` is a speaker's name, or "all".
fn target(name: String) -> Option<String> {
    (name != "all").then_some(name)
}

async fn speaker_volume(State(api): State<Arc<Api>>, headers: HeaderMap, Path(name): Path<String>, Json(body): Json<Volume>) -> ApiResult {
    device(&api, &headers)?;
    api.home.announce(Announce::Volume { speaker: target(name), value: body.value.clamp(0, 31) });
    ok(json!({"speakers": api.home.speakers()}))
}

#[derive(Deserialize)]
struct Say {
    text: String,
}

async fn speaker_say(State(api): State<Arc<Api>>, headers: HeaderMap, Path(name): Path<String>, Json(body): Json<Say>) -> ApiResult {
    device(&api, &headers)?;
    let text = body.text.trim().chars().take(500).collect::<String>();
    if text.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "empty", "nothing to say"));
    }
    api.home.announce(Announce::Say { speaker: target(name), text });
    ok(json!({}))
}

#[derive(Deserialize)]
struct MuteBody {
    muted: bool,
}

/// Asks the speaker to turn its microphones off or on. The speaker reports back, and
/// that report is what the status shows: the app never claims a state the speaker isn't in.
async fn speaker_mute(State(api): State<Arc<Api>>, headers: HeaderMap, Path(name): Path<String>, Json(body): Json<MuteBody>) -> ApiResult {
    device(&api, &headers)?;
    api.home.announce(Announce::Mute { speaker: target(name), muted: body.muted });
    ok(json!({}))
}

#[derive(Deserialize)]
struct CancelTimer {
    /// Empty cancels every timer.
    label: String,
}

async fn cancel_timer(State(api): State<Arc<Api>>, headers: HeaderMap, Json(body): Json<CancelTimer>) -> ApiResult {
    device(&api, &headers)?;
    let cancelled = api.home.cancel_timer(body.label.trim());
    ok(json!({"cancelled": cancelled, "timers": api.home.timers()}))
}

// Memory.

async fn list_notes(State(api): State<Arc<Api>>, headers: HeaderMap) -> ApiResult {
    device(&api, &headers)?;
    ok(api.store.notes().map_err(internal)?)
}

#[derive(Deserialize)]
struct NoteBody {
    text: String,
}

async fn add_note(State(api): State<Arc<Api>>, headers: HeaderMap, Json(body): Json<NoteBody>) -> ApiResult {
    device(&api, &headers)?;
    if body.text.trim().is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "empty", "a note needs text"));
    }
    ok(api.store.add_note(&body.text).map_err(internal)?)
}

async fn edit_note(State(api): State<Arc<Api>>, headers: HeaderMap, Path(id): Path<i64>, Json(body): Json<NoteBody>) -> ApiResult {
    device(&api, &headers)?;
    if body.text.trim().is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "empty", "a note needs text"));
    }
    if !api.store.edit_note(id, &body.text).map_err(internal)? {
        return Err(err(StatusCode::NOT_FOUND, "not_found", "no such note"));
    }
    ok(json!({}))
}

async fn delete_note(State(api): State<Arc<Api>>, headers: HeaderMap, Path(id): Path<i64>) -> ApiResult {
    device(&api, &headers)?;
    api.store.delete_note(id).map_err(internal)?;
    ok(json!({}))
}

// Conversations.

#[derive(Deserialize)]
struct Page {
    before: Option<i64>,
    limit: Option<i64>,
}

async fn conversations(State(api): State<Arc<Api>>, headers: HeaderMap, Query(q): Query<Page>) -> ApiResult {
    device(&api, &headers)?;
    ok(api.store.log_page(q.before, q.limit.unwrap_or(100)).map_err(internal)?)
}

async fn clear_conversations(State(api): State<Arc<Api>>, headers: HeaderMap) -> ApiResult {
    device(&api, &headers)?;
    ok(json!({"deleted": api.store.clear_log().map_err(internal)?}))
}

// Missed-wake recordings (session::Recent writes them).

fn missed_dir(api: &Api) -> PathBuf {
    api.data.join("missed")
}

/// A recording's file name, refusing anything that could leave the directory.
fn missed_path(data: &std::path::Path, file: &str) -> Result<PathBuf, Response> {
    let safe = !file.is_empty()
        && file.ends_with(".wav")
        && file.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        && !file.contains("..");
    if !safe {
        return Err(err(StatusCode::BAD_REQUEST, "bad_name", "not a recording"));
    }
    Ok(data.join("missed").join(file))
}

async fn missed(State(api): State<Arc<Api>>, headers: HeaderMap) -> ApiResult {
    device(&api, &headers)?;
    let mut out: Vec<Value> = Vec::new();
    for entry in std::fs::read_dir(missed_dir(&api)).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        // <speaker>-<unix seconds>-<raw|clean>.wav; the app plays the cleaned one.
        let Some(stem) = name.strip_suffix("-clean.wav") else { continue };
        let Some((speaker, at)) = stem.rsplit_once('-') else { continue };
        out.push(json!({"file": name, "raw": format!("{stem}-raw.wav"), "speaker": speaker, "at": at.parse::<i64>().unwrap_or(0)}));
    }
    out.sort_by_key(|v| std::cmp::Reverse(v["at"].as_i64()));
    ok(out)
}

async fn missed_file(State(api): State<Arc<Api>>, headers: HeaderMap, Path(file): Path<String>) -> ApiResult {
    device(&api, &headers)?;
    let path = missed_path(&api.data, &file)?;
    let bytes = std::fs::read(&path).map_err(|_| err(StatusCode::NOT_FOUND, "not_found", "no such recording"))?;
    Ok(([(header::CONTENT_TYPE, "audio/wav")], bytes).into_response())
}

async fn delete_missed(State(api): State<Arc<Api>>, headers: HeaderMap, Path(file): Path<String>) -> ApiResult {
    device(&api, &headers)?;
    let path = missed_path(&api.data, &file)?;
    let _ = std::fs::remove_file(&path);
    if let Some(stem) = file.strip_suffix("-clean.wav") {
        let _ = std::fs::remove_file(missed_dir(&api).join(format!("{stem}-raw.wav")));
    }
    ok(json!({}))
}

// The transcript and its summaries.

#[derive(Deserialize)]
struct Day {
    /// YYYY-MM-DD, local; default today.
    day: Option<String>,
}

fn day_or_today(d: Option<String>) -> String {
    d.filter(|s| !s.is_empty()).unwrap_or_else(|| jiff::Zoned::now().date().to_string())
}

async fn transcript(State(api): State<Arc<Api>>, headers: HeaderMap, Query(q): Query<Day>) -> ApiResult {
    device(&api, &headers)?;
    let day = day_or_today(q.day);
    let (from, to) = day_bounds(&day).map_err(|e| err(StatusCode::BAD_REQUEST, "bad_day", format!("{e:#}")))?;
    ok(json!({"day": day, "utterances": api.store.transcript(from, to).map_err(internal)?}))
}

#[derive(Deserialize)]
struct Search {
    q: String,
}

async fn search_transcript(State(api): State<Arc<Api>>, headers: HeaderMap, Query(q): Query<Search>) -> ApiResult {
    device(&api, &headers)?;
    if q.q.trim().is_empty() {
        return ok(json!([]));
    }
    ok(api.store.search_transcript(&q.q, 100).map_err(internal)?)
}

/// An utterance's audio as WAV (stored as Ogg Opus; WAV plays everywhere).
async fn utterance_audio(State(api): State<Arc<Api>>, headers: HeaderMap, Path(id): Path<i64>) -> ApiResult {
    device(&api, &headers)?;
    let u = api.store.utterance(id).map_err(internal)?.ok_or_else(|| err(StatusCode::NOT_FOUND, "not_found", "no such utterance"))?;
    let rel = u.audio.ok_or_else(|| err(StatusCode::GONE, "expired", "this audio was deleted after the retention period"))?;
    let bytes = std::fs::read(api.data.join(&rel)).map_err(|_| err(StatusCode::GONE, "expired", "the audio file is gone"))?;
    let pcm = crate::archive::decode_ogg_opus(&bytes).map_err(internal)?;
    let raw: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    Ok(([(header::CONTENT_TYPE, "audio/wav")], crate::audio::wav(&raw, crate::audio::MIC_RATE as u32, 1)).into_response())
}

async fn delete_transcript(State(api): State<Arc<Api>>, headers: HeaderMap, Query(q): Query<Day>) -> ApiResult {
    device(&api, &headers)?;
    let day = q.day.filter(|s| !s.is_empty()).ok_or_else(|| err(StatusCode::BAD_REQUEST, "no_day", "say which day to delete"))?;
    let (from, to) = day_bounds(&day).map_err(|e| err(StatusCode::BAD_REQUEST, "bad_day", format!("{e:#}")))?;
    let files = api.store.delete_transcript(from, to).map_err(internal)?;
    for f in &files {
        let _ = std::fs::remove_file(api.data.join(f));
    }
    // The wake-word training copies of that day go too (archive::keep_for_training).
    let _ = std::fs::remove_dir_all(api.data.join("wakeclips").join(&day));
    tracing::info!(%day, files = files.len(), "transcript day deleted");
    ok(json!({"deleted_audio": files.len()}))
}

async fn get_summary(State(api): State<Arc<Api>>, headers: HeaderMap, Query(q): Query<Day>) -> ApiResult {
    device(&api, &headers)?;
    let day = day_or_today(q.day);
    ok(json!({"day": day, "summary": api.store.summary(&day).map_err(internal)?, "running": api.summaries.running(&day)}))
}

/// Writes (or rewrites) a day's summary in the background; poll GET for it.
async fn make_summary(State(api): State<Arc<Api>>, headers: HeaderMap, Query(q): Query<Day>) -> ApiResult {
    device(&api, &headers)?;
    let day = day_or_today(q.day);
    day_bounds(&day).map_err(|e| err(StatusCode::BAD_REQUEST, "bad_day", format!("{e:#}")))?;
    api.summaries.request(day.clone());
    Ok((StatusCode::ACCEPTED, Json(json!({"day": day, "running": true}))).into_response())
}

// Paired phones.

async fn devices(State(api): State<Arc<Api>>, headers: HeaderMap) -> ApiResult {
    device(&api, &headers)?;
    ok(api.store.devices().map_err(internal)?)
}

async fn delete_device(State(api): State<Arc<Api>>, headers: HeaderMap, Path(id): Path<i64>) -> ApiResult {
    device(&api, &headers)?;
    api.store.delete_device(id).map_err(internal)?;
    ok(json!({}))
}

// Google Calendar.

fn calendar_json(api: &Api) -> anyhow::Result<Value> {
    Ok(json!({"configured": api.google.is_some(), "accounts": api.store.calendars()?}))
}

async fn calendar(State(api): State<Arc<Api>>, headers: HeaderMap) -> ApiResult {
    device(&api, &headers)?;
    ok(calendar_json(&api).map_err(internal)?)
}

#[derive(Deserialize)]
struct Connect {
    person: String,
}

async fn calendar_connect(State(api): State<Arc<Api>>, headers: HeaderMap, Json(body): Json<Connect>) -> ApiResult {
    device(&api, &headers)?;
    let Some(google) = &api.google else {
        return Err(err(StatusCode::SERVICE_UNAVAILABLE, "not_configured", "Google sign-in isn't set up on the server yet"));
    };
    let person = body.person.trim();
    if person.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "no_person", "say whose calendar this is"));
    }
    ok(json!({"url": google.connect_url(person)}))
}

#[derive(Deserialize)]
struct Days {
    days: Option<i64>,
}

async fn calendar_events(State(api): State<Arc<Api>>, headers: HeaderMap, Query(q): Query<Days>) -> ApiResult {
    device(&api, &headers)?;
    let Some(google) = &api.google else {
        return Err(err(StatusCode::SERVICE_UNAVAILABLE, "not_configured", "Google sign-in isn't set up on the server yet"));
    };
    let tz = jiff::tz::TimeZone::system();
    let today = jiff::Zoned::now().date();
    let from = today.to_zoned(tz.clone()).map_err(|e| internal(e.into()))?;
    let to = (today + jiff::Span::new().days(q.days.unwrap_or(7).clamp(1, 31))).to_zoned(tz).map_err(|e| internal(e.into()))?;
    let (events, problems) = google.events(&from.timestamp().to_string(), &to.timestamp().to_string()).await.map_err(internal)?;
    ok(json!({"events": events, "problems": problems}))
}

async fn delete_calendar(State(api): State<Arc<Api>>, headers: HeaderMap, Path(id): Path<i64>) -> ApiResult {
    device(&api, &headers)?;
    api.store.delete_calendar(id).map_err(internal)?;
    ok(json!({}))
}

#[derive(Deserialize)]
struct Callback {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

/// Google sends the browser here after consent. The page hands control back to the app
/// (homevoice://calendar?...), which closes the sign-in sheet.
async fn google_callback(State(api): State<Arc<Api>>, Query(q): Query<Callback>) -> Response {
    let result = match (&api.google, q.code, q.state, q.error) {
        (_, _, _, Some(e)) => Err(format!("Google said: {e}")),
        (Some(g), Some(code), Some(state), None) => g.finish(&state, &code).await.map_err(|e| format!("{e:#}")),
        (None, ..) => Err("Google sign-in isn't set up on the server".into()),
        _ => Err("the sign-in reply was incomplete".into()),
    };
    let (title, back) = match &result {
        Ok((person, email)) => {
            tracing::info!(%person, %email, "calendar connected");
            (format!("Connected {email} as {person}'s calendar."), format!("homevoice://calendar?status=connected&email={}", enc(email)))
        }
        Err(e) => {
            tracing::warn!("calendar connect failed: {e}");
            (format!("Could not connect: {e}"), format!("homevoice://calendar?status=failed&message={}", enc(e)))
        }
    };
    Html(format!(
        "<!doctype html><meta name=viewport content='width=device-width'><title>homevoice</title>\
         <p style='font:17px -apple-system,sans-serif;margin:2em'>{}</p><script>location.href={:?}</script>",
        html_escape(&title),
        back
    ))
    .into_response()
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.~@".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recordings_cannot_escape_their_folder() {
        let data = std::path::Path::new("/data");
        assert!(missed_path(data, "lx01-1797102130-clean.wav").is_ok());
        for bad in ["../h.db", "..wav", "a/b.wav", "x.db", ""] {
            assert!(missed_path(data, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn tokens_are_stored_hashed() {
        assert_eq!(hash("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}

// The voice test (voicetest.rs).

#[derive(Deserialize)]
struct NewVoiceTest {
    speaker: Option<String>,
}

fn bad(e: anyhow::Error) -> Response {
    err(StatusCode::BAD_REQUEST, "bad_request", format!("{e:#}"))
}

async fn list_voicetests(State(api): State<Arc<Api>>, headers: HeaderMap) -> ApiResult {
    device(&api, &headers)?;
    ok(api.tests.list().map_err(internal)?)
}

async fn create_voicetest(State(api): State<Arc<Api>>, headers: HeaderMap, Json(body): Json<NewVoiceTest>) -> ApiResult {
    device(&api, &headers)?;
    let speakers = api.home.speakers();
    let Some(speaker) = speakers.iter().find(|s| body.speaker.as_ref().is_none_or(|n| *n == s.name)) else {
        return Err(err(StatusCode::CONFLICT, "no_speaker", "that speaker isn't connected"));
    };
    ok(api.tests.create(speaker.name.clone()).map_err(internal)?)
}

async fn get_voicetest(State(api): State<Arc<Api>>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    device(&api, &headers)?;
    ok(api.tests.get(&id).map_err(|e| err(StatusCode::NOT_FOUND, "not_found", format!("{e:#}")))?)
}

async fn delete_voicetest(State(api): State<Arc<Api>>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    device(&api, &headers)?;
    api.tests.delete(&id).map_err(bad)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn start_take(State(api): State<Arc<Api>>, headers: HeaderMap, Path((id, n)): Path<(String, usize)>) -> ApiResult {
    device(&api, &headers)?;
    let test = api.tests.get(&id).map_err(bad)?;
    match api.home.speakers().iter().find(|s| s.name == test.speaker) {
        None => return Err(err(StatusCode::CONFLICT, "no_speaker", format!("{} isn't connected", test.speaker))),
        Some(s) if s.muted => return Err(err(StatusCode::CONFLICT, "muted", format!("{}'s microphones are off", test.speaker))),
        Some(_) => {}
    }
    api.tests.start(&id, n).map_err(bad)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn stop_take(State(api): State<Arc<Api>>, headers: HeaderMap, Path((id, n)): Path<(String, usize)>) -> ApiResult {
    device(&api, &headers)?;
    ok(api.tests.stop(&id, n).map_err(bad)?)
}

#[derive(Deserialize)]
struct Variant {
    variant: Option<String>,
}

async fn take_audio(
    State(api): State<Arc<Api>>,
    headers: HeaderMap,
    Path((id, n)): Path<(String, usize)>,
    Query(q): Query<Variant>,
) -> ApiResult {
    device(&api, &headers)?;
    let tests = api.tests.clone();
    let variant = q.variant.unwrap_or_else(|| "mix".into());
    let wav = tokio::task::spawn_blocking(move || tests.audio(&id, n, &variant)).await.map_err(|e| internal(e.into()))?.map_err(bad)?;
    Ok(([(header::CONTENT_TYPE, "audio/wav")], wav).into_response())
}

async fn score_voicetest(State(api): State<Arc<Api>>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    device(&api, &headers)?;
    api.tests.score(&id).map_err(bad)?;
    Ok(StatusCode::ACCEPTED.into_response())
}
