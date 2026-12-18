//! Photo coaching after a miss (issue 230): "Ask what went wrong".
//!
//! When Identify finds no wall, the answer's `retake` hint says what to change
//! from the matcher's own numbers. A climber who wants more can tap "Ask what
//! went wrong": the page sends the same photo again to `POST /web/identify/coach`
//! with the answer's request id, and a vision model looks at it and says, in a
//! sentence or two, what to change: a tree in the way, the wall too small, glare.
//!
//! It costs money per answer, so it's capped twice, and the caps are checked
//! before the model is asked:
//! - each account gets [`Limits::per_day`] answers in any 24 hours;
//! - everyone together may spend [`Limits::monthly_usd`] in a calendar month
//!   (UTC). The next answer's worst-case cost has to fit under it.
//!
//! What each answer cost is kept in the database ([`Ledger`]), so a restart
//! doesn't reset either cap.
//!
//! Privacy: the photo goes to the model's provider for this one answer. The
//! server doesn't keep it, nor the advice. It remembers only that an account
//! asked, when, and what it cost. As with "keep this photo", the photo must be
//! the one a no-match answer was for, by the same account, within a day, and
//! each answer is coached once.

use crate::kept::Refused;
use crate::serve::{ApiError, Server, read_form};
use crate::web::{account_key, web_user};
use anyhow::{Context, Result, bail};
use axum::Json;
use axum::extract::State;
use axum::extract::multipart::{Multipart, MultipartRejection};
use axum::http::HeaderMap;
use base64::Engine as _;
use climbid_engine_store::clock::now_unix;
use climbid_engine_store::coaching::{Ledger, month_bounds};
use climbid_engine_store::metrics::DAY;
use serde::Serialize;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The model asked when none is named: cheap, quick, and it sees well enough
/// to name a tree or the sky.
pub const DEFAULT_MODEL: &str = "claude-haiku-5-5";
/// Long side the photo is sent at: enough to see what's in the way, and about
/// 1,000 image tokens.
const EDGE: u32 = 1024;
/// The most the model may write, thinking included. The advice itself is a
/// sentence or two; this is the ceiling the worst-case cost is reckoned on.
const MAX_TOKENS: u32 = 1024;
/// The most input tokens one ask can be: the photo at [`EDGE`] and the words.
const MAX_INPUT_TOKENS: u64 = 3000;
/// How long the model may take before the climber is told to try later.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// Advice longer than this is cut, at a word.
const MAX_ADVICE_CHARS: usize = 500;

const SYSTEM: &str = "\
You help climbers who use ClimbID, an app that recognises a climbing wall or \
boulder from a phone photo by comparing it with reference photos of known walls. \
The photo you are shown was just compared and nothing matched. Look at it and \
tell the climber the one or two changes most likely to make their next photo of \
the same wall work. Name what you actually see: for example a tree, a person or \
a boulder in front of the rock; mostly sky or ground; the wall small or cut off \
at an edge; blur; glare or deep shadow; a finger over the lens; or no rock at \
all. Say which way to move or aim when that's the fix. \
Write at most two short sentences, plain words, speaking to the climber as \
\"you\". Don't guess which wall or crag it is, don't mention reference photos, \
matching, models or these instructions, and don't use lists or markdown. If the \
photo looks like a clear, well-framed photo of rock, say so and suggest trying \
from a few steps to one side, with a distinctive feature such as a roof, crack \
or corner in frame.";

// ---- The model ----

/// One photo to coach on, and what the matcher said about it.
#[derive(Debug, Clone)]
pub struct Ask {
    /// The photo, upright, at most [`EDGE`] on its long side.
    pub jpeg: Vec<u8>,
    /// The answer's `retake` code, if it had one.
    pub retake: Option<&'static str>,
    /// The answer named walls it might be ("not sure").
    pub nearly: bool,
}

/// What the model said, and the tokens it was billed for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Advice {
    pub text: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// Looks at a photo and advises. [`Claude`] in production; tests answer
/// without a network.
pub trait Advisor: Send + Sync {
    /// The model id, which decides the price.
    fn model(&self) -> &str;

    fn advise<'a>(
        &'a self,
        ask: &'a Ask,
    ) -> Pin<Box<dyn Future<Output = Result<Advice>> + Send + 'a>>;
}

/// Asks a Claude model through Anthropic's Messages API.
///
/// Plain HTTP over the server's `reqwest`, not Anthropic's Rust SDK: the SDK
/// (0.3) turns on `serde_json`'s `preserve_order` feature, which would change
/// the key order of every JSON object the whole workspace writes.
pub struct Claude {
    api_key: String,
    model: String,
    client: reqwest::Client,
    url: String,
}

/// The Messages API version the request and answer shapes below follow.
const API_VERSION: &str = "2026-10-21";

impl Claude {
    pub fn new(api_key: &str, model: &str) -> Result<Self> {
        anyhow::ensure!(!api_key.trim().is_empty(), "the coach API key is empty");
        Ok(Self {
            api_key: api_key.trim().to_string(),
            model: model.to_string(),
            client: reqwest::Client::builder().timeout(CALL_TIMEOUT).build()?,
            url: "https://api.anthropic.com/v1/messages".into(),
        })
    }

    /// Reads the key from a file (first non-comment line), so it isn't in `ps`.
    pub fn from_key_file(path: &Path, model: &str) -> Result<Self> {
        let keys = crate::serve::read_keys_file(path)?;
        let key = keys
            .into_iter()
            .next()
            .with_context(|| format!("no key in {}", path.display()))?;
        Self::new(&key, model)
    }

    /// The request body for `ask`.
    fn body(&self, ask: &Ask) -> serde_json::Value {
        serde_json::json!({
            "model": self.model,
            "max_tokens": MAX_TOKENS,
            "system": SYSTEM,
            // A short look at one photo: little to think through.
            "output_config": { "effort": "low" },
            "messages": [{
                "role": "user",
                "content": [
                    {
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": "image/jpeg",
                            "data": base64::engine::general_purpose::STANDARD.encode(&ask.jpeg),
                        },
                    },
                    { "type": "text", "text": context_line(ask) },
                ],
            }],
        })
    }
}

/// The parts of a Messages API answer the coach reads.
#[derive(Debug, serde::Deserialize)]
struct Reply {
    #[serde(default)]
    content: Vec<Block>,
    stop_reason: Option<String>,
    usage: Usage,
}

#[derive(Debug, serde::Deserialize)]
struct Block {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    text: String,
}

#[derive(Debug, serde::Deserialize)]
struct Usage {
    input_tokens: u64,
    output_tokens: u64,
}

impl Reply {
    /// The advice: its text blocks (thinking blocks are left out).
    fn advice(self) -> Result<Advice> {
        match self.stop_reason.as_deref() {
            Some("refusal") => bail!("the coach declined to answer"),
            Some("max_tokens") => bail!("the coach ran out of room"),
            _ => {}
        }
        let text: Vec<String> = self
            .content
            .into_iter()
            .filter(|b| b.kind == "text")
            .map(|b| b.text)
            .collect();
        Ok(Advice {
            text: text.join(" "),
            input_tokens: self.usage.input_tokens,
            output_tokens: self.usage.output_tokens,
        })
    }
}

impl Advisor for Claude {
    fn model(&self) -> &str {
        &self.model
    }

    fn advise<'a>(
        &'a self,
        ask: &'a Ask,
    ) -> Pin<Box<dyn Future<Output = Result<Advice>> + Send + 'a>> {
        Box::pin(async move {
            let r = self
                .client
                .post(&self.url)
                .header("x-api-key", &self.api_key)
                .header("anthropic-version", API_VERSION)
                .json(&self.body(ask))
                .send()
                .await
                .context("asking the coach")?;
            let status = r.status();
            if !status.is_success() {
                // The error's type and message, never the key.
                let body = r.text().await.unwrap_or_default();
                bail!(
                    "the coach answered {status}: {}",
                    body.chars().take(300).collect::<String>()
                );
            }
            r.json::<Reply>()
                .await
                .context("reading the coach's answer")?
                .advice()
        })
    }
}

/// The words sent with the photo: what the matcher already told the climber,
/// so the advice adds to it rather than contradicts it.
fn context_line(ask: &Ask) -> String {
    let hint = ask.retake.map_or("try again", |code| match code {
        "more_rock" => "there's little rock texture in the photo",
        "blurry" => "the photo's detail looks faint, maybe blurred",
        "step_back" => "step back to get more of the wall in",
        "step_closer" => "the wall looks small; walk closer",
        "turn_left" => "the wall carries on to the left",
        "turn_right" => "the wall carries on to the right",
        "aim_higher" => "the wall carries on above the photo",
        "aim_lower" => "aim lower; the top of the photo has little rock",
        "no_location" => "the photo had no location",
        "poor_location" => "the phone's location was rough",
        _ => "try again from another spot",
    });
    let nearly = if ask.nearly {
        " It nearly matched a wall."
    } else {
        ""
    };
    format!("Nothing matched.{nearly} The app's own hint was: {hint}. What should I change?")
}

/// Trims the advice to plain words of at most [`MAX_ADVICE_CHARS`].
fn tidy(text: &str) -> Option<String> {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let flat = flat.trim_matches(|c: char| c == '"' || c.is_whitespace());
    if flat.is_empty() {
        return None;
    }
    if flat.chars().count() <= MAX_ADVICE_CHARS {
        return Some(flat.to_string());
    }
    let cut: String = flat.chars().take(MAX_ADVICE_CHARS).collect();
    let at = cut.rfind(' ').unwrap_or(cut.len());
    Some(format!("{}…", cut[..at].trim_end_matches([',', ';', ':'])))
}

// ---- Prices and caps ----

/// Dollars per million tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Price {
    pub input: f64,
    pub output: f64,
}

impl Price {
    /// Anthropic's list price for `model`, for the caps. Only models whose price
    /// is known here can be used: the spend cap is only as good as the price.
    pub fn of(model: &str) -> Option<Self> {
        Some(match model {
            "claude-haiku-5-5" => Self {
                input: 0.10,
                output: 0.50,
            },
            "claude-sonnet-5-5" => Self {
                input: 2.0,
                output: 10.0,
            },
            "claude-opus-5-5" => Self {
                input: 4.0,
                output: 20.0,
            },
            _ => return None,
        })
    }

    /// What `input` and `output` tokens cost, in millionths of a dollar, rounded up.
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    pub fn micro_usd(self, input: u64, output: u64) -> u64 {
        // Dollars per million tokens is millionths of a dollar per token.
        (input as f64 * self.input + output as f64 * self.output).ceil() as u64
    }

    /// The most one ask can cost.
    pub fn worst_case(self) -> u64 {
        self.micro_usd(MAX_INPUT_TOKENS, u64::from(MAX_TOKENS))
    }
}

/// How much coaching the server gives.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    /// Answers per account in any 24 hours.
    pub per_day: u32,
    /// Dollars all answers together may cost in a calendar month (UTC).
    pub monthly_usd: f64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            per_day: 5,
            monthly_usd: 2.0,
        }
    }
}

/// Why an account can't be coached now.
#[derive(Debug, PartialEq, Eq)]
pub enum Closed {
    /// It used its answers for the day; one frees up in this many seconds.
    DailyUsed { wait_s: u32 },
    /// This month's spend is used up until this time (unix seconds).
    MonthSpent { until_unix: i64 },
}

/// Coaching, with its caps: on when the server has a key for the model.
pub struct Coach {
    advisor: Arc<dyn Advisor>,
    price: Price,
    ledger: Ledger,
    limits: Limits,
    /// One ask at a time, so two can't both fit under the cap and then overshoot it.
    turn: tokio::sync::Mutex<()>,
}

impl Coach {
    pub fn new(advisor: Arc<dyn Advisor>, ledger: Ledger, limits: Limits) -> Result<Self> {
        let price = Price::of(advisor.model()).with_context(|| {
            format!(
                "no price known for {}; the spend cap needs one (see coach::Price::of)",
                advisor.model()
            )
        })?;
        anyhow::ensure!(limits.per_day > 0, "--coach-per-day must be at least 1");
        anyhow::ensure!(
            limits.monthly_usd.is_finite() && limits.monthly_usd > 0.0,
            "--coach-monthly-usd must be more than 0"
        );
        Ok(Self {
            advisor,
            price,
            ledger,
            limits,
            turn: tokio::sync::Mutex::new(()),
        })
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn cap_micro_usd(&self) -> u64 {
        (self.limits.monthly_usd * 1_000_000.0).floor() as u64
    }

    /// Answers `owner` may still get now, or why none.
    pub fn room(&self, owner: &[u8; 32], now: i64) -> Result<Result<u32, Closed>> {
        let (month, next_month) = month_bounds(now);
        if self.ledger.spent_since(month)? + self.price.worst_case() > self.cap_micro_usd() {
            return Ok(Err(Closed::MonthSpent {
                until_unix: next_month,
            }));
        }
        // The last 24 hours: an answer exactly a day old has freed up.
        let since = now - DAY + 1;
        let used = self.ledger.answers_since(owner, since)?;
        if used >= self.limits.per_day {
            let oldest = self.ledger.oldest_since(owner, since)?.unwrap_or(now);
            let wait = (oldest + DAY - now).clamp(1, DAY);
            return Ok(Err(Closed::DailyUsed {
                wait_s: u32::try_from(wait).unwrap_or(u32::MAX),
            }));
        }
        Ok(Ok(self.limits.per_day - used))
    }

    /// How many answers `owner` may still get now: 0 when a cap is reached or
    /// the ledger can't be read. Sent with a no-match answer, so the page knows
    /// whether to offer the button.
    pub fn left(&self, owner: &[u8; 32]) -> u32 {
        match self.room(owner, now_unix()) {
            Ok(Ok(n)) => n,
            Ok(Err(_)) => 0,
            Err(e) => {
                eprintln!("coach: reading the ledger: {e:#}");
                0
            }
        }
    }
}

// ---- The route ----

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) struct CoachOut {
    advice: String,
    /// Answers this account may still get today.
    left_today: u32,
}

fn gone() -> ApiError {
    ApiError::gone(
        "that answer is too old, or you asked about it already; identify the photo again",
    )
}

/// `POST /web/identify/coach`: the climber asked what went wrong with the photo
/// of a no-match answer. Multipart: `request_id`, and `photo` (the same bytes
/// sent to identify, or whose SHA-256 was sent with its features).
pub(crate) async fn coach_after(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    mp: Result<Multipart, MultipartRejection>,
) -> Result<Json<CoachOut>, ApiError> {
    let who = web_user(&st, &headers, true)?;
    let Some(coach) = st.coach.clone() else {
        return Err(ApiError::not_found("this server doesn't coach photos"));
    };
    let owner = account_key(&who);
    // Before reading the upload: no answer to ask about, no upload read.
    if !st.misses.has_any(owner, Instant::now()) {
        return Err(gone());
    }
    st.take(owner, Instant::now())
        .map_err(ApiError::rate_limited)?;
    let mp = mp.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let _upload = st.upload_permit().await?;
    let form = read_form(mp).await?;
    let request_id = form
        .request_id
        .clone()
        .filter(|r| crate::kept::valid_id(r))
        .ok_or_else(|| ApiError::bad_request("no request_id, or not one identify gave"))?;
    let photo = form
        .photo
        .as_deref()
        .ok_or_else(|| ApiError::bad_request("no photo part"))?;
    let check = |mark| {
        st.misses
            .coach(&request_id, owner, photo, Instant::now(), mark)
            .map_err(|r| match r {
                Refused::Gone => gone(),
                Refused::OtherPhoto => {
                    ApiError::bad_request("that isn't the photo that was identified")
                }
            })
    };
    let miss = check(false)?;
    let jpeg = {
        let photo = photo.to_vec();
        tokio::task::spawn_blocking(move || small_jpeg(&photo))
            .await
            .map_err(ApiError::internal)?
            .map_err(|e| ApiError::bad_request(format!("{e:#}")))?
    };
    // One at a time from here, so the caps hold. A long queue answers busy.
    let _turn = tokio::time::timeout(st.slot_wait(), coach.turn.lock())
        .await
        .map_err(|_| ApiError::busy())?;
    // Checked again inside the turn: a double tap waited for the first.
    check(false)?;
    match coach.room(&owner, now_unix()).map_err(ApiError::internal)? {
        Ok(_) => {}
        Err(Closed::DailyUsed { wait_s }) => {
            return Err(ApiError::limit(
                format!(
                    "you've asked {} times in the last day; ask again later",
                    coach.limits.per_day
                ),
                wait_s,
            ));
        }
        Err(Closed::MonthSpent { until_unix }) => {
            return Err(ApiError::resting(
                "photo coaching is resting until next month",
                u32::try_from(until_unix - now_unix()).unwrap_or(u32::MAX),
            ));
        }
    }
    let ask = Ask {
        jpeg,
        retake: miss.retake(),
        nearly: !miss.suggestions().is_empty(),
    };
    let advice = coach.advisor.advise(&ask).await;
    let advice = match advice {
        Ok(a) => a,
        Err(e) => {
            eprintln!("coach {request_id}: {e:#}");
            return Err(ApiError::upstream(
                "couldn't get advice just now; try again in a minute",
            ));
        }
    };
    let cost = coach
        .price
        .micro_usd(advice.input_tokens, advice.output_tokens);
    coach
        .ledger
        .record(&owner, now_unix(), cost)
        .map_err(ApiError::internal)?;
    // Billed either way; only a real answer uses up asking about this photo.
    let text = tidy(&advice.text)
        .ok_or_else(|| ApiError::upstream("couldn't get advice just now; try again in a minute"))?;
    check(true)?;
    eprintln!(
        "coach {request_id}: {} in, {} out, {cost} micro-USD",
        advice.input_tokens, advice.output_tokens
    );
    Ok(Json(CoachOut {
        advice: text,
        left_today: coach.left(&owner),
    }))
}

/// The photo upright, at most [`EDGE`] on its long side, as a JPEG.
fn small_jpeg(photo: &[u8]) -> Result<Vec<u8>> {
    let img = climbid_engine_matcher::features::load_upright_bytes(photo)
        .context("that photo can't be read")?;
    let img = if img.width().max(img.height()) > EDGE {
        img.resize(EDGE, EDGE, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let mut out = std::io::Cursor::new(Vec::new());
    img.to_rgb8()
        .write_to(&mut out, image::ImageFormat::Jpeg)
        .context("encoding the photo")?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed(&'static str);
    impl Advisor for Fixed {
        fn model(&self) -> &str {
            self.0
        }
        fn advise<'a>(
            &'a self,
            _: &'a Ask,
        ) -> Pin<Box<dyn Future<Output = Result<Advice>> + Send + 'a>> {
            Box::pin(async { bail!("not asked in these tests") })
        }
    }

    // 2026-12-18 18:57:20 UTC.
    const NOW: i64 = 1_797_620_240;

    fn coach(limits: Limits) -> Coach {
        Coach::new(
            Arc::new(Fixed(DEFAULT_MODEL)),
            Ledger::memory().unwrap(),
            limits,
        )
        .unwrap()
    }

    #[test]
    fn prices_are_millionths_of_a_dollar_rounded_up() {
        let haiku = Price::of("claude-haiku-5-5").unwrap();
        assert_eq!(haiku.micro_usd(1_000_000, 0), 100_000);
        assert_eq!(haiku.micro_usd(0, 1_000_000), 500_000);
        // 1,600 in and 150 out: about $0.00024.
        assert_eq!(haiku.micro_usd(1600, 150), 235);
        assert_eq!(haiku.micro_usd(1, 0), 1);
        // The worst case: 3,000 in, 1,024 out.
        assert_eq!(haiku.worst_case(), 812);
        assert_eq!(Price::of("claude-opus-5-5").unwrap().worst_case(), 32_480);
        assert!(Price::of("gpt-something").is_none());
    }

    #[test]
    fn a_model_without_a_known_price_or_silly_limits_is_refused() {
        let ledger = || Ledger::memory().unwrap();
        let e = Coach::new(
            Arc::new(Fixed("claude-mystery")),
            ledger(),
            Limits::default(),
        )
        .err()
        .unwrap();
        assert!(format!("{e:#}").contains("no price known"), "{e:#}");
        for limits in [
            Limits {
                per_day: 0,
                monthly_usd: 2.0,
            },
            Limits {
                per_day: 5,
                monthly_usd: 0.0,
            },
            Limits {
                per_day: 5,
                monthly_usd: f64::NAN,
            },
        ] {
            assert!(Coach::new(Arc::new(Fixed(DEFAULT_MODEL)), ledger(), limits).is_err());
        }
    }

    #[test]
    fn each_account_gets_its_daily_answers_then_waits_for_the_oldest() {
        let c = coach(Limits {
            per_day: 2,
            monthly_usd: 2.0,
        });
        let (a, b) = ([1u8; 32], [2u8; 32]);
        assert_eq!(c.room(&a, NOW).unwrap(), Ok(2));
        c.ledger.record(&a, NOW - 3600, 300).unwrap();
        assert_eq!(c.room(&a, NOW).unwrap(), Ok(1));
        c.ledger.record(&a, NOW - 60, 300).unwrap();
        // The oldest of the two frees up 23 hours from now.
        assert_eq!(
            c.room(&a, NOW).unwrap(),
            Err(Closed::DailyUsed { wait_s: 23 * 3600 })
        );
        // Someone else isn't held to it.
        assert_eq!(c.room(&b, NOW).unwrap(), Ok(2));
        // A day after the first, to the second, one is free again.
        assert!(c.room(&a, NOW + 23 * 3600 - 1).unwrap().is_err());
        assert_eq!(c.room(&a, NOW + 23 * 3600).unwrap(), Ok(1));
    }

    #[test]
    fn the_month_cap_closes_coaching_for_everyone_until_the_first() {
        let c = coach(Limits {
            per_day: 5,
            monthly_usd: 0.01,
        });
        let (a, b) = ([1u8; 32], [2u8; 32]);
        // $0.01 = 10,000; the next ask could cost 812.
        c.ledger.record(&b, NOW - 3 * DAY, 9_000).unwrap();
        assert_eq!(c.room(&a, NOW).unwrap(), Ok(5));
        c.ledger.record(&b, NOW - DAY, 200).unwrap();
        let (_, next) = month_bounds(NOW);
        assert_eq!(
            c.room(&a, NOW).unwrap(),
            Err(Closed::MonthSpent { until_unix: next })
        );
        assert_eq!(c.left(&a), 0);
        // Last month's spend doesn't count.
        let last_month = coach(Limits {
            per_day: 5,
            monthly_usd: 0.01,
        });
        let (start, _) = month_bounds(NOW);
        last_month.ledger.record(&b, start - 1, 9_999).unwrap();
        assert_eq!(last_month.room(&a, NOW).unwrap(), Ok(5));
    }

    #[test]
    fn the_context_line_passes_on_the_apps_own_hint() {
        let ask = |retake, nearly| Ask {
            jpeg: vec![],
            retake,
            nearly,
        };
        let line = context_line(&ask(Some("turn_left"), true));
        assert!(line.contains("nearly matched"), "{line}");
        assert!(line.contains("carries on to the left"), "{line}");
        let line = context_line(&ask(None, false));
        assert!(!line.contains("nearly"), "{line}");
        assert!(line.contains("try again"), "{line}");
        // Every code the matcher gives has words of its own.
        for code in climbid_engine_matcher::answer::RETAKE_CODES {
            let line = context_line(&ask(Some(code), false));
            assert!(
                !line.contains("another spot") || code == "different_angle",
                "{code}"
            );
        }
    }

    #[test]
    fn the_request_sends_the_photo_the_hint_and_the_model() {
        let c = Claude::new(" key\n", "claude-haiku-5-5").unwrap();
        assert_eq!(c.api_key, "key");
        let ask = Ask {
            jpeg: vec![0xff, 0xd8, 0xff],
            retake: Some("aim_lower"),
            nearly: false,
        };
        let b = c.body(&ask);
        assert_eq!(b["model"], "claude-haiku-5-5");
        assert_eq!(b["max_tokens"], MAX_TOKENS);
        assert_eq!(b["output_config"]["effort"], "low");
        let content = &b["messages"][0]["content"];
        assert_eq!(content[0]["source"]["media_type"], "image/jpeg");
        assert_eq!(content[0]["source"]["data"], "/9j/");
        assert!(content[1]["text"].as_str().unwrap().contains("aim lower"));
        assert!(
            b["system"]
                .as_str()
                .unwrap()
                .contains("at most two short sentences")
        );
        assert!(Claude::new("  ", "claude-haiku-5-5").is_err());
    }

    #[test]
    fn a_reply_gives_its_text_and_tokens_or_says_why_not() {
        let reply = |stop: &str| -> Reply {
            serde_json::from_value(serde_json::json!({
                "id": "msg_1", "type": "message", "role": "assistant",
                "content": [
                    {"type": "thinking", "thinking": "", "signature": "x"},
                    {"type": "text", "text": "A tree hides the wall."},
                    {"type": "text", "text": "Step left."}
                ],
                "stop_reason": stop,
                "usage": {"input_tokens": 1600, "output_tokens": 150, "cache_read_input_tokens": 0}
            }))
            .unwrap()
        };
        assert_eq!(
            reply("end_turn").advice().unwrap(),
            Advice {
                text: "A tree hides the wall. Step left.".into(),
                input_tokens: 1600,
                output_tokens: 150,
            }
        );
        let e = reply("refusal").advice().unwrap_err();
        assert!(format!("{e}").contains("declined"), "{e}");
        assert!(reply("max_tokens").advice().is_err());
    }

    #[test]
    fn advice_is_flattened_and_cut_at_a_word() {
        assert_eq!(
            tidy("  \"A tree covers\n the wall.  Step left.\" ").as_deref(),
            Some("A tree covers the wall. Step left.")
        );
        assert_eq!(tidy(" \n "), None);
        let long = "word ".repeat(200);
        let cut = tidy(&long).unwrap();
        assert!(cut.chars().count() <= MAX_ADVICE_CHARS + 1, "{}", cut.len());
        assert!(cut.ends_with("word…"), "{cut}");
    }

    #[test]
    fn the_photo_goes_upright_and_small() {
        let img = image::RgbImage::from_fn(3000, 2000, |x, y| {
            image::Rgb([(x % 251) as u8, (y % 241) as u8, 90])
        });
        let mut big = std::io::Cursor::new(Vec::new());
        img.write_to(&mut big, image::ImageFormat::Jpeg).unwrap();
        let small = small_jpeg(big.get_ref()).unwrap();
        let back = image::load_from_memory(&small).unwrap();
        assert_eq!((back.width(), back.height()), (1024, 683));
        assert!(small_jpeg(b"not a photo").is_err());
    }
}
