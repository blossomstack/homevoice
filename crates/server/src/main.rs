//! homevoice server: the family's voice assistant "Jarvis", for speakers on the LAN.
//! See PROTOCOL.md (speaker ↔ server) and README.md.

mod audio;
mod brain;
mod claude;
mod home;
mod session;
mod voice;
mod wake;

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
    let claude = claude::Claude::new(env("ANTHROPIC_API_KEY")?, env_or("CLAUDE_MODEL", "claude-opus-5-5"), env_or("CLAUDE_EFFORT", "low"));
    let home = Arc::new(home::Home::new(env_or("SPEAKING_SPEED", "0.9").parse().context("SPEAKING_SPEED")?));
    let brain = Arc::new(brain::Brain::new(claude, home.clone(), data.join("memory.md"), std::env::var("HOMEVOICE_LOCATION").ok()));
    let ctx = Arc::new(session::Ctx {
        data: data.clone(),
        voice_url: env("VOICE_URL")?,
        models: env_or("HOMEVOICE_MODELS", "/models").into(),
        wake_threshold: env_or("WAKE_THRESHOLD", "0.35").parse().context("WAKE_THRESHOLD")?,
        brain,
        home,
    });
    wake::Wake::new(&ctx.models, ctx.wake_threshold, "check").context("wake word models")?; // fail at start, not on connect
    let app = Arc::new(App { token: env("HOMEVOICE_TOKEN")?, ctx });

    let router = Router::new()
        .route("/health", get(|| async { "ok\n" }))
        .route("/speaker", get(speaker))
        .route("/debug/dump", axum::routing::post(dump))
        .with_state(app);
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
