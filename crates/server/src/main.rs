//! homevoice server: the family's voice assistant 小土豆 (Potato), for speakers on the LAN.
//! See PROTOCOL.md (speaker ↔ server) and README.md.

mod api;
mod archive;
mod audio;
mod beam;
mod brain;
mod claude;
mod google;
mod home;
mod qwen;
mod session;
mod store;
mod summary;
mod voice;
mod voicetest;
mod wake;
#[cfg(test)]
mod wake_eval;
mod wake_model;

use std::sync::Arc;

use anyhow::{Context, Result};
use axum::Router;
use axum::extract::{State, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

fn env(name: &str) -> Result<String> {
    std::env::var(name).with_context(|| format!("{name} is not set"))
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}

struct App {
    token: String,
    ctx: Arc<session::Ctx>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,ort=warn".into()))
        .init();

    let data = std::path::PathBuf::from(env_or("HOMEVOICE_DATA", "/data"));
    std::fs::create_dir_all(&data).context("creating the data dir")?;
    // The environment only seeds settings on first start; after that the app owns them.
    let d = store::Settings::default();
    let seed = store::Settings {
        speaking_speed: env_or("SPEAKING_SPEED", &d.speaking_speed.to_string()).parse().context("SPEAKING_SPEED")?,
        wake_threshold: env_or("WAKE_THRESHOLD", &d.wake_threshold.to_string()).parse().context("WAKE_THRESHOLD")?,
        model: env_or("CLAUDE_MODEL", &d.model),
        effort: env_or("CLAUDE_EFFORT", &d.effort),
        location: env_or("HOMEVOICE_LOCATION", ""),
        default_volume: d.default_volume,
        archive: d.archive,
        audio_retention_days: d.audio_retention_days,
        summaries_at_home: d.summaries_at_home,
    };
    let store = Arc::new(store::Store::open(&data.join("homevoice.db"), seed, &data.join("memory.md"))?);
    let public_url = env_or("HOMEVOICE_PUBLIC_URL", "http://localhost:8795");
    let google = google::Google::new(store.clone(), &public_url).map(Arc::new);
    tracing::info!(calendar = google.is_some(), "Google Calendar");
    let home = Arc::new(home::Home::new());
    let qwen = qwen::Qwen::from_env();
    tracing::info!(qwen4_fallback = qwen.is_some(), "brain");
    let brain =
        Arc::new(brain::Brain::new(claude::Claude::new(env("ANTHROPIC_API_KEY")?), qwen, home.clone(), store.clone(), google.clone()));
    let models = std::path::PathBuf::from(env_or("HOMEVOICE_MODELS", "/models"));
    // The speech recognizer for the transcript (stacks/homevoice "asr"); without it,
    // audio is kept and transcribed once it's there.
    let asr = std::env::var("ASR_URL").ok().filter(|s| !s.is_empty());
    tracing::info!(recognizer = asr.as_deref().unwrap_or("none"), "transcript");
    let archive = archive::Archive::start(store.clone(), home.clone(), data.clone(), asr.clone());
    let summaries = summary::Summarizer::start(store.clone(), claude::Claude::new(env("ANTHROPIC_API_KEY")?));
    archive::Segmenter::new(&models).context("voice detection model")?; // fail at start, not on connect
    let spotter = wake::Spotter::load(&models).context("wake word model")?;
    // Our own wake-word model, when one has been trained: shadow only for now.
    let wake_model = match data.join("models/wake.onnx") {
        p if p.exists() => Some(wake_model::WakeModel::load(&p).context("wake model")?),
        _ => None,
    };
    tracing::info!(own_model = wake_model.is_some(), "wake word");
    let tests = voicetest::VoiceTests::new(&data, asr, spotter.clone(), store.clone(), home.clone());
    let ctx = Arc::new(session::Ctx {
        data: data.clone(),
        voice_url: env("VOICE_URL")?,
        spotter,
        brain,
        home: home.clone(),
        store: store.clone(),
        archive,
        tests: tests.clone(),
        wake_model,
        models,
    });
    let app = Arc::new(App { token: env("HOMEVOICE_TOKEN")?, ctx });
    let api = api::Api::new(store, home, google, summaries, tests, data);

    let router = Router::new()
        .route("/health", get(|| async { "ok\n" }))
        .route("/speaker", get(speaker))
        .route("/debug/dump", axum::routing::post(dump))
        .with_state(app)
        .merge(api::router(api));
    let addr = env_or("HOMEVOICE_LISTEN", "0.0.0.0:8795");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("listening on {addr}");
    axum::serve(listener, router).await?;
    Ok(())
}

async fn speaker(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    if !authorized(&headers, &app.token) {
        return StatusCode::UNAUTHORIZED.into_response(); // before anything else, websocket or not
    }
    let ws = match ws {
        Ok(ws) => ws,
        Err(e) => return e.into_response(),
    };
    let ctx = app.ctx.clone();
    ws.on_upgrade(move |socket| session::run(socket, ctx))
}

/// Asks every connected speaker to save its last 20 s of audio (see session::Recent).
async fn dump(State(app): State<Arc<App>>, headers: HeaderMap) -> StatusCode {
    if !authorized(&headers, &app.token) {
        return StatusCode::UNAUTHORIZED;
    }
    app.ctx.home.dump();
    StatusCode::ACCEPTED
}

fn authorized(headers: &HeaderMap, token: &str) -> bool {
    let given = headers.get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("");
    constant_time_eq(given.as_bytes(), token.as_bytes())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
