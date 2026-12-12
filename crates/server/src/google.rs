//! Google Calendar for the family: each person connects their Google account once
//! (OAuth web flow, from the app); Jarvis then reads everyone's events and adds new ones.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use serde::Serialize;
use serde_json::{Value, json};

use crate::store::{CalendarAccount, Store};

const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const API: &str = "https://www.googleapis.com/calendar/v3";
const SCOPES: &str =
    "openid email https://www.googleapis.com/auth/calendar.events https://www.googleapis.com/auth/calendar.calendarlist.readonly";
const STATE_TTL: Duration = Duration::from_secs(15 * 60);

pub struct Google {
    http: reqwest::Client,
    client_id: String,
    client_secret: String,
    redirect_uri: String,
    store: Arc<Store>,
    /// OAuth `state` → whose account is being connected, and when it was asked for.
    pending: Mutex<HashMap<String, (String, Instant)>>,
    /// Account id → access token and when it expires.
    tokens: Mutex<HashMap<i64, (String, Instant)>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Event {
    pub person: String,
    pub calendar: String,
    pub title: String,
    /// RFC 3339 for timed events, YYYY-MM-DD for all-day ones.
    pub start: String,
    pub end: String,
    pub all_day: bool,
    pub location: Option<String>,
    #[serde(skip)]
    id: String,
}

impl Google {
    /// None when no OAuth client is configured: Calendar is then simply unavailable.
    pub fn new(store: Arc<Store>, public_url: &str) -> Option<Self> {
        let client_id = std::env::var("GOOGLE_CLIENT_ID").ok().filter(|s| !s.is_empty())?;
        let client_secret = std::env::var("GOOGLE_CLIENT_SECRET").ok().filter(|s| !s.is_empty())?;
        Some(Google {
            http: reqwest::Client::builder().timeout(Duration::from_secs(15)).build().expect("http client"),
            client_id,
            client_secret,
            redirect_uri: format!("{}/oauth/google/callback", public_url.trim_end_matches('/')),
            store,
            pending: Mutex::default(),
            tokens: Mutex::default(),
        })
    }

    /// The Google consent page to open for `person`.
    pub fn connect_url(&self, person: &str) -> String {
        let state = format!("{:032x}", rand::random::<u128>());
        let mut pending = self.pending.lock().unwrap();
        pending.retain(|_, (_, at)| at.elapsed() < STATE_TTL);
        pending.insert(state.clone(), (person.to_string(), Instant::now()));
        reqwest::Url::parse_with_params(
            AUTH_URL,
            [
                ("client_id", self.client_id.as_str()),
                ("redirect_uri", &self.redirect_uri),
                ("response_type", "code"),
                ("scope", SCOPES),
                // A refresh token every time, so reconnecting an account always works.
                ("access_type", "offline"),
                ("prompt", "consent"),
                ("state", &state),
            ],
        )
        .expect("static url")
        .to_string()
    }

    /// Finishes a connection from Google's redirect. Returns (person, email).
    pub async fn finish(&self, state: &str, code: &str) -> Result<(String, String)> {
        let (person, at) = self.pending.lock().unwrap().remove(state).ok_or_else(|| anyhow!("unknown or used sign-in link"))?;
        if at.elapsed() > STATE_TTL {
            bail!("the sign-in link expired; start again from the app");
        }
        let v: Value = self
            .http
            .post(TOKEN_URL)
            .form(&[
                ("code", code),
                ("client_id", &self.client_id),
                ("client_secret", &self.client_secret),
                ("redirect_uri", &self.redirect_uri),
                ("grant_type", "authorization_code"),
            ])
            .send()
            .await?
            .error_for_status()
            .context("Google refused the sign-in code")?
            .json()
            .await?;
        let refresh = v["refresh_token"].as_str().ok_or_else(|| anyhow!("Google sent no refresh token"))?;
        let email = id_token_email(v["id_token"].as_str().unwrap_or("")).unwrap_or_else(|| "unknown".into());
        self.store.upsert_calendar(&person, &email, refresh)?;
        Ok((person, email))
    }

    async fn access_token(&self, account: &CalendarAccount) -> Result<String> {
        if let Some((t, exp)) = self.tokens.lock().unwrap().get(&account.id)
            && Instant::now() < *exp
        {
            return Ok(t.clone());
        }
        let resp = self
            .http
            .post(TOKEN_URL)
            .form(&[
                ("refresh_token", account.refresh_token.as_str()),
                ("client_id", &self.client_id),
                ("client_secret", &self.client_secret),
                ("grant_type", "refresh_token"),
            ])
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("{}'s Google access was revoked or expired; reconnect it in the app", account.person);
        }
        let v: Value = resp.json().await?;
        let token = v["access_token"].as_str().ok_or_else(|| anyhow!("no access token"))?.to_string();
        let ttl = v["expires_in"].as_u64().unwrap_or(3600).saturating_sub(60);
        self.tokens.lock().unwrap().insert(account.id, (token.clone(), Instant::now() + Duration::from_secs(ttl)));
        Ok(token)
    }

    async fn get(&self, token: &str, url: reqwest::Url) -> Result<Value> {
        let resp = self.http.get(url).bearer_auth(token).send().await?;
        let status = resp.status();
        if !status.is_success() {
            bail!("Google Calendar {status}: {}", resp.text().await.unwrap_or_default());
        }
        Ok(resp.json().await?)
    }

    /// Everyone's events between `from` and `to` (RFC 3339), soonest first. An account
    /// that fails is reported in the second value instead of failing the rest.
    pub async fn events(&self, from: &str, to: &str) -> Result<(Vec<Event>, Vec<String>)> {
        let mut events: Vec<Event> = Vec::new();
        let mut problems = Vec::new();
        for account in self.store.calendars()? {
            match self.account_events(&account, from, to).await {
                Ok(mut e) => events.append(&mut e),
                Err(e) => problems.push(format!("{} ({}): {e:#}", account.person, account.email)),
            }
        }
        // A shared family calendar shows up once per member who can see it.
        let mut seen = std::collections::HashSet::new();
        events.retain(|e| seen.insert(e.id.clone()));
        events.sort_by(|a, b| a.start.cmp(&b.start));
        Ok((events, problems))
    }

    async fn account_events(&self, account: &CalendarAccount, from: &str, to: &str) -> Result<Vec<Event>> {
        let token = self.access_token(account).await?;
        let list = self.get(&token, reqwest::Url::parse(&format!("{API}/users/me/calendarList?minAccessRole=reader"))?).await?;
        let mut out = Vec::new();
        for cal in list["items"].as_array().into_iter().flatten() {
            if cal["selected"].as_bool() == Some(false) || cal["hidden"].as_bool() == Some(true) {
                continue;
            }
            let id = cal["id"].as_str().unwrap_or("primary");
            let name = cal["summaryOverride"].as_str().or(cal["summary"].as_str()).unwrap_or(id).to_string();
            let url = reqwest::Url::parse_with_params(
                &format!("{API}/calendars/{}/events", urlencode(id)),
                [("timeMin", from), ("timeMax", to), ("singleEvents", "true"), ("orderBy", "startTime"), ("maxResults", "50")],
            )?;
            let v = self.get(&token, url).await?;
            for e in v["items"].as_array().into_iter().flatten() {
                if e["status"] == "cancelled" {
                    continue;
                }
                let all_day = e["start"]["date"].is_string();
                let when = |k: &str| e[k]["dateTime"].as_str().or(e[k]["date"].as_str()).unwrap_or("").to_string();
                out.push(Event {
                    person: account.person.clone(),
                    calendar: name.clone(),
                    title: e["summary"].as_str().unwrap_or("(no title)").to_string(),
                    start: when("start"),
                    end: when("end"),
                    all_day,
                    location: e["location"].as_str().map(String::from),
                    id: e["iCalUID"].as_str().or(e["id"].as_str()).unwrap_or("").to_string(),
                });
            }
        }
        Ok(out)
    }

    /// Adds an event to `person`'s main calendar (the first account when empty or unknown).
    /// `start`/`end` are local "YYYY-MM-DDTHH:MM" for a timed event, or "YYYY-MM-DD" all day.
    pub async fn add_event(&self, person: &str, title: &str, start: &str, end: &str, time_zone: &str) -> Result<String> {
        let accounts = self.store.calendars()?;
        let account = accounts
            .iter()
            .find(|a| !person.is_empty() && (a.person.eq_ignore_ascii_case(person) || a.email.eq_ignore_ascii_case(person)))
            .or(accounts.first())
            .ok_or_else(|| anyhow!("no Google Calendar is connected; connect one in the homevoice app"))?;
        let token = self.access_token(account).await?;
        let point = |t: &str| {
            if t.len() == 10 {
                json!({"date": t})
            } else {
                json!({"dateTime": format!("{}:00", &t[..16.min(t.len())]), "timeZone": time_zone})
            }
        };
        let body = json!({"summary": title, "start": point(start), "end": point(end)});
        let resp = self.http.post(format!("{API}/calendars/primary/events")).bearer_auth(&token).json(&body).send().await?;
        let status = resp.status();
        if !status.is_success() {
            bail!("Google Calendar {status}: {}", resp.text().await.unwrap_or_default());
        }
        Ok(format!("Added \"{title}\" to {}'s calendar.", account.person))
    }
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// The email claim of an ID token. It came straight from Google's token endpoint over
/// TLS, so it is read without checking the signature.
fn id_token_email(id_token: &str) -> Option<String> {
    let payload = id_token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    v["email"].as_str().map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_email_from_an_id_token() {
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"email":"mom@example.com","sub":"1"}"#);
        assert_eq!(id_token_email(&format!("h.{payload}.s")).as_deref(), Some("mom@example.com"));
        assert_eq!(id_token_email("garbage"), None);
    }

    #[test]
    fn calendar_ids_are_escaped() {
        assert_eq!(urlencode("family123@group.calendar.google.com"), "family123%40group.calendar.google.com");
    }
}
