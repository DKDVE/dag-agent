//! Retries of failed LLM calls: which failures are retried, how long to wait
//! between attempts, and how the node's single time budget bounds it all.

use std::borrow::Cow;
use std::fmt;
use std::future::Future;
use std::time::{Duration, SystemTime};

use rig::error::{ErrorKind, ErrorReport};
use rig::run::PromptError;
use tokio::time::Instant;

use super::llm::prompt_error;
use super::provider::Provider;
use crate::engine::NodeError;

/// Chooses how long to wait before a retry, given the largest wait allowed.
///
/// The randomness only changes when a retry starts, never what is sent or
/// returned, so it does not affect determinism or cache keys.
pub trait Jitter: Send + Sync {
    /// Returns a wait between zero and `bound`. Larger values are cut to
    /// `bound`.
    fn pick(&self, bound: Duration) -> Duration;
}

/// Full jitter: a wait drawn uniformly from `[0, bound]`.
#[derive(Debug, Clone, Copy, Default)]
pub struct FullJitter;

impl Jitter for FullJitter {
    fn pick(&self, bound: Duration) -> Duration {
        let bound_ns = u64::try_from(bound.as_nanos()).unwrap_or(u64::MAX);
        Duration::from_nanos(fastrand::u64(0..=bound_ns))
    }
}

/// Is told about each retry as it is about to happen, and about each node
/// that a fallback provider served.
pub trait RetryObserver: Send + Sync {
    /// Called once per retry, before its wait starts.
    fn on_retry(&self, event: &RetryEvent);

    /// Called once when a node succeeds on a provider other than the first
    /// of its route. Does nothing unless overridden.
    fn on_failover(&self, _event: &FailoverEvent) {}
}

/// A node that a fallback provider served, after the providers before it
/// failed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FailoverEvent {
    /// ID of the node.
    pub node_id: String,
    /// Name of the provider that served the node.
    pub served_by: String,
    /// Each provider tried before it, in order, with why its turn ended,
    /// e.g. `("primary", "3 attempts failed, last: HTTP 503")`.
    pub failed: Vec<(String, String)>,
}

impl fmt::Display for FailoverEvent {
    /// Formats the event as one line, e.g.
    /// ``warning: node `writer` was served by fallback provider `backup` after `primary` failed (3 attempts failed, last: HTTP 503)``.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "warning: node `{}` was served by fallback provider `{}` after ",
            self.node_id, self.served_by
        )?;
        for (i, (provider, reason)) in self.failed.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, "`{provider}` failed ({reason})")?;
        }
        Ok(())
    }
}

/// A retry that is about to happen.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RetryEvent {
    /// ID of the node being retried.
    pub node_id: String,
    /// Name of the provider being retried.
    pub provider: String,
    /// Number of the attempt about to start: 2 for the first retry.
    pub attempt: u32,
    /// Attempts allowed in total.
    pub max_attempts: u32,
    /// Why the previous attempt failed, e.g. `HTTP 503` or
    /// `connection error: …`.
    pub reason: String,
    /// How long the retry waits before it starts.
    pub wait: Duration,
}

impl fmt::Display for RetryEvent {
    /// Formats the event as one line, e.g.
    /// ``retry: node `writer`, attempt 2 of 3 after HTTP 503 (waiting 0.4 s)``.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "retry: node `{}`, attempt {} of {} after {} (waiting {})",
            self.node_id,
            self.attempt,
            self.max_attempts,
            self.reason,
            seconds(self.wait)
        )
    }
}

/// What one failed attempt means for the next.
#[derive(Debug, PartialEq, Eq)]
enum Failure {
    /// Worth retrying on the same provider.
    Retry {
        /// HTTP status, if the provider replied.
        status: Option<u16>,
        /// `HTTP <status>` or `connection error: <message>`.
        reason: String,
        /// The wait the provider asked for, on 429 and 503 only.
        retry_after: Option<Duration>,
    },
    /// Ends this provider's turn at once, without a retry; the next
    /// provider, if any, is called.
    EndTurn(NodeError),
    /// Fails the node at once.
    Fatal(NodeError),
}

/// Error code of an OpenAI-compatible 429 whose quota is used up.
const QUOTA_CODE: &str = "insufficient_quota";

/// Classifies a failed attempt on `provider`.
fn classify(error: &PromptError, provider: &str) -> Failure {
    let report: Cow<'_, ErrorReport> = match error {
        PromptError::Provider(error) => Cow::Owned(error.report()),
        PromptError::Report(report) => Cow::Borrowed(report),
        _ => return Failure::Fatal(prompt_error(error)),
    };
    match report.http_status {
        Some(429) if quota_exhausted(&report) => Failure::EndTurn(NodeError::ProviderError(
            format!("{provider}: 429 {QUOTA_CODE} (quota exhausted)"),
        )),
        Some(status @ (429 | 500..=599)) => Failure::Retry {
            status: Some(status),
            reason: format!("HTTP {status}"),
            retry_after: if matches!(status, 429 | 503) {
                retry_after(&report, SystemTime::now())
            } else {
                None
            },
        },
        Some(_) => Failure::Fatal(NodeError::ProviderError(format!("{provider}: {error}"))),
        None if report.kind == ErrorKind::Http && report.retryable => Failure::Retry {
            status: None,
            reason: format!("connection error: {}", report.message),
            retry_after: None,
        },
        None => Failure::Fatal(prompt_error(error)),
    }
}

/// Whether the body's `error.code` says the quota is used up.
fn quota_exhausted(report: &ErrorReport) -> bool {
    let Ok(Some(body)) = report.provider_response_json() else {
        return false;
    };
    body.pointer("/error/code").and_then(|code| code.as_str()) == Some(QUOTA_CODE)
}

/// Reads the `Retry-After` header: a number of seconds or an HTTP date.
fn retry_after(report: &ErrorReport, now: SystemTime) -> Option<Duration> {
    let value = report.provider_response_headers()?.get("retry-after")?;
    parse_retry_after(value.to_str().ok()?, now)
}

fn parse_retry_after(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    if let Ok(secs) = value.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    let date = httpdate::parse_http_date(value).ok()?;
    Some(date.duration_since(now).unwrap_or(Duration::ZERO))
}

/// Returns the backoff bound before retry `n` (1 for the first retry):
/// `min(max, base × 2^(n−1))`, without overflowing.
fn backoff_bound(n: u32, base: Duration, max: Duration) -> Duration {
    let factor = 1u32.checked_shl(n.saturating_sub(1)).unwrap_or(u32::MAX);
    base.saturating_mul(factor).min(max)
}

/// Text put in place of the API key.
pub(crate) const REDACTED: &str = "<redacted>";

/// Replaces every exact copy of `secret` in `text` with [`REDACTED`].
///
/// A provider's error body is relayed as is, and some echo the key they were
/// sent. A masked or partial copy (`sk-ab…`) is not recognised.
pub(crate) fn redact(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        return text.to_owned();
    }
    text.replace(secret, REDACTED)
}

/// Returns `error` with [`redact`] applied to its message.
pub(crate) fn redact_error(error: NodeError, secret: &str) -> NodeError {
    match error {
        NodeError::BudgetExhausted(m) => NodeError::BudgetExhausted(redact(&m, secret)),
        NodeError::Timeout(m) => NodeError::Timeout(redact(&m, secret)),
        NodeError::ProviderError(m) => NodeError::ProviderError(redact(&m, secret)),
        NodeError::ValidationError(m) => NodeError::ValidationError(redact(&m, secret)),
        NodeError::CycleDetected(m) => NodeError::CycleDetected(redact(&m, secret)),
    }
}

/// Returns the wait before retry `n` without `Retry-After`: what `jitter`
/// picks, cut to [`backoff_bound`].
fn backoff_wait(n: u32, provider: &Provider, jitter: &dyn Jitter) -> Duration {
    let bound = backoff_bound(n, provider.backoff_base(), provider.backoff_max());
    jitter.pick(bound).min(bound)
}

/// Formats a duration in seconds: whole seconds when whole, otherwise with
/// one decimal.
pub(crate) fn seconds(duration: Duration) -> String {
    if duration.subsec_nanos() == 0 {
        format!("{} s", duration.as_secs())
    } else {
        format!("{:.1} s", duration.as_secs_f64())
    }
}

fn attempts(n: u32) -> String {
    match n {
        1 => "1 attempt".into(),
        n => format!("{n} attempts"),
    }
}

/// How one provider's turn ended without a reply.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TurnEnd {
    /// The node fails at once; no other provider is called.
    Fatal(NodeError),
    /// This provider's turn is over: retries used up, an over-budget
    /// `Retry-After`, a backoff past the deadline, an exhausted quota, or the
    /// attempt cap hit.
    Over {
        /// The error a single provider reports.
        error: NodeError,
        /// Attempts made on this provider.
        attempts: u32,
        /// The cap of the last attempt, if the turn ended because that
        /// attempt hit it.
        cap: Option<Duration>,
    },
    /// The node's time budget ran out before the next attempt could start.
    Exhausted {
        /// The error a single provider reports.
        error: NodeError,
        /// Attempts made on this provider.
        attempts: u32,
    },
}

impl TurnEnd {
    /// The error a node with this provider alone reports.
    pub(crate) fn into_error(self) -> NodeError {
        match self {
            Self::Fatal(error) | Self::Over { error, .. } | Self::Exhausted { error, .. } => error,
        }
    }
}

/// Everything [`call_with_retries`] needs besides the attempt itself.
pub(crate) struct Retries<'a> {
    /// Provider being called.
    pub provider: &'a Provider,
    /// The node's deadline; no attempt or wait goes past it.
    pub deadline: Instant,
    /// Providers not yet tried, the current one included; at least 1.
    pub providers_left: u32,
    /// Picks the backoff.
    pub jitter: &'a dyn Jitter,
    /// Told about each retry.
    pub observer: Option<&'a dyn RetryObserver>,
    /// ID of the node, for the observer.
    pub node_id: &'a str,
    /// The API key, removed from every retry reason the observer sees.
    pub secret: &'a str,
}

/// Calls `attempt` until it succeeds, fails for good, runs out of attempts or
/// would run past the node's deadline.
///
/// Connection errors, 429 (other than an exhausted quota) and 5xx are
/// retried. An attempt that hits its cap is not retried; it ends the turn
/// with [`NodeError::Timeout`]. A wait that would end at or past the
/// deadline, and an exhausted quota, end the provider's turn at once with
/// [`NodeError::ProviderError`].
pub(crate) async fn call_with_retries<T, F, Fut>(
    retries: Retries<'_>,
    mut attempt: F,
) -> Result<T, TurnEnd>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, PromptError>>,
{
    let Retries {
        provider,
        deadline,
        providers_left,
        jitter,
        observer,
        node_id,
        secret,
    } = retries;
    let name = provider.name();
    let max_attempts = provider.max_attempts();
    let mut n: u32 = 1;
    loop {
        let start = Instant::now();
        let remaining = deadline.saturating_duration_since(start);
        if remaining.is_zero() {
            return Err(TurnEnd::Exhausted {
                error: NodeError::Timeout(format!(
                    "time budget ran out before attempt {n}; {} made on provider `{name}`",
                    attempts(n - 1)
                )),
                attempts: n - 1,
            });
        }
        // The same `Instant` as the engine's guard when the cap is the whole
        // budget, so this timer always fires first (see `engine::execute`).
        let attempt_deadline = match provider.attempt_timeout() {
            Some(cap) => start.checked_add(cap).map_or(deadline, |d| d.min(deadline)),
            None if providers_left <= 1 => deadline,
            None => start + remaining / providers_left,
        };
        let error = match tokio::time::timeout_at(attempt_deadline, attempt()).await {
            Ok(Ok(value)) => return Ok(value),
            Ok(Err(error)) => error,
            Err(_) => {
                let cap = attempt_deadline.saturating_duration_since(start);
                return Err(TurnEnd::Over {
                    error: NodeError::Timeout(format!(
                        "no reply within {} ms on attempt {n}; {} made on provider `{name}`",
                        cap.as_millis(),
                        attempts(n)
                    )),
                    attempts: n,
                    cap: Some(cap),
                });
            }
        };
        let over = |error| TurnEnd::Over {
            error,
            attempts: n,
            cap: None,
        };
        let (status, reason, retry_after) = match classify(&error, name) {
            Failure::Fatal(error) => return Err(TurnEnd::Fatal(error)),
            Failure::EndTurn(error) => return Err(over(error)),
            Failure::Retry {
                status,
                reason,
                retry_after,
            } => (status, redact(&reason, secret), retry_after),
        };
        if n >= max_attempts {
            return Err(over(NodeError::ProviderError(format!(
                "{name}: {} failed, last: {reason}",
                attempts(n)
            ))));
        }

        // Read once: the check and the sleep use the same instant, so the
        // sleep ends strictly before the deadline.
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        let wait = match retry_after {
            Some(wait) => wait,
            None => backoff_wait(n, provider, jitter),
        };
        // Compared as durations, so a huge `Retry-After` cannot overflow.
        if wait >= remaining {
            let message = match (retry_after, status) {
                (Some(_), Some(status)) => format!(
                    "{name}: {status}, Retry-After {} exceeds remaining budget {}",
                    seconds(wait),
                    seconds(remaining)
                ),
                _ => format!(
                    "{name}: {} made, last: {reason}; backoff {} exceeds remaining budget {}",
                    attempts(n),
                    seconds(wait),
                    seconds(remaining)
                ),
            };
            return Err(over(NodeError::ProviderError(message)));
        }
        n += 1;
        if let Some(observer) = observer {
            observer.on_retry(&RetryEvent {
                node_id: node_id.to_owned(),
                provider: name.to_owned(),
                attempt: n,
                max_attempts,
                reason,
                wait,
            });
        }
        tokio::time::sleep_until(now + wait).await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Mutex;

    use proptest::prelude::*;
    use rig::error::ProviderError;
    use rig::http_client::{Error as HttpError, HeaderMap, HeaderValue, StatusCode};

    use super::*;
    use crate::config::ProviderSpec;

    /// The error rig gives for a reply with `status`, `headers` and `body`.
    fn reply(status: u16, headers: &[(&'static str, &str)], body: &str) -> PromptError {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            if let Ok(value) = HeaderValue::from_str(value) {
                map.insert(*name, value);
            }
        }
        let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let error = HttpError::non_success_with_details(status, map, body.into());
        PromptError::Provider(ProviderError::from_transport_error(error))
    }

    fn refused() -> PromptError {
        let error = HttpError::transient("connection refused");
        PromptError::Provider(ProviderError::from_transport_error(error))
    }

    fn is_retry(failure: &Failure) -> bool {
        matches!(failure, Failure::Retry { .. })
    }

    #[test]
    fn classification() {
        for status in [429, 500, 502, 503, 599] {
            assert!(
                is_retry(&classify(&reply(status, &[], ""), "p")),
                "{status}"
            );
        }
        for status in [400, 401, 403, 404, 408, 425] {
            assert!(
                matches!(
                    classify(&reply(status, &[], ""), "p"),
                    Failure::Fatal(NodeError::ProviderError(message)) if message.starts_with("p: ")
                ),
                "{status}"
            );
        }
        assert!(matches!(
            classify(&refused(), "p"),
            Failure::Retry { status: None, reason, .. } if reason.starts_with("connection error: ")
        ));
        let permanent = PromptError::Provider(ProviderError::from_transport_error(
            HttpError::permanent("bad request builder"),
        ));
        assert!(!is_retry(&classify(&permanent, "p")));
    }

    #[test]
    fn quota_code_classification() {
        let quota = r#"{"error":{"code":"insufficient_quota","message":"no money"}}"#;
        // Decision P2: it ends this provider's turn, without a retry.
        assert_eq!(
            classify(&reply(429, &[], quota), "default"),
            Failure::EndTurn(NodeError::ProviderError(
                "default: 429 insufficient_quota (quota exhausted)".into()
            ))
        );
        for body in [
            r#"{"error":{"code":"rate_limit_exceeded"}}"#,
            r#"{"message":"slow down"}"#,
            "not json",
        ] {
            assert!(is_retry(&classify(&reply(429, &[], body), "p")), "{body}");
        }
        // The rule is for 429 only.
        assert!(is_retry(&classify(&reply(503, &[], quota), "p")));
    }

    #[test]
    fn retry_after_only_on_429_and_503() {
        let after = |status| match classify(&reply(status, &[("retry-after", "12")], ""), "p") {
            Failure::Retry { retry_after, .. } => retry_after,
            Failure::EndTurn(_) | Failure::Fatal(_) => None,
        };
        assert_eq!(after(429), Some(Duration::from_secs(12)));
        assert_eq!(after(503), Some(Duration::from_secs(12)));
        assert_eq!(after(500), None);
        assert_eq!(after(502), None);
    }

    #[test]
    fn retry_after_http_date() {
        let now = httpdate::parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT");
        let Ok(now) = now else {
            panic!("bad date");
        };
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:50:07 GMT", now),
            Some(Duration::from_secs(30))
        );
        // A date in the past means no wait.
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:49:00 GMT", now),
            Some(Duration::ZERO)
        );
        assert_eq!(parse_retry_after(" 7 ", now), Some(Duration::from_secs(7)));
        assert_eq!(parse_retry_after("soon", now), None);
    }

    #[test]
    fn seconds_are_formatted() {
        assert_eq!(seconds(Duration::from_secs(55)), "55 s");
        assert_eq!(seconds(Duration::from_millis(1200)), "1.2 s");
        assert_eq!(seconds(Duration::from_millis(300)), "0.3 s");
        assert_eq!(
            seconds(Duration::from_secs(u64::MAX)),
            format!("{} s", u64::MAX)
        );
    }

    /// Returns the bound it is given.
    struct Full;

    impl Jitter for Full {
        fn pick(&self, bound: Duration) -> Duration {
            bound
        }
    }

    /// Returns the given value whatever the bound.
    struct Fixed(Duration);

    impl Jitter for Fixed {
        fn pick(&self, _bound: Duration) -> Duration {
            self.0
        }
    }

    /// Records every retry.
    #[derive(Default)]
    struct Events(Mutex<Vec<RetryEvent>>);

    impl RetryObserver for Events {
        fn on_retry(&self, event: &RetryEvent) {
            if let Ok(mut events) = self.0.lock() {
                events.push(event.clone());
            }
        }
    }

    fn provider(spec: ProviderSpec) -> Provider {
        Provider::from_config(Some(&spec), &|_| Err(std::env::VarError::NotPresent))
    }

    /// Runs the loop over attempts that return `script` in turn, with the
    /// default provider and a deadline `budget` from now.
    async fn run(
        spec: ProviderSpec,
        budget: Duration,
        jitter: &dyn Jitter,
        script: Vec<PromptError>,
    ) -> (Result<(), NodeError>, u32, Vec<RetryEvent>) {
        let provider = provider(spec);
        let events = Events::default();
        let calls = AtomicU32::new(0);
        let script = Mutex::new(script.into_iter());
        let result = call_with_retries(
            Retries {
                provider: &provider,
                deadline: Instant::now() + budget,
                providers_left: 1,
                jitter,
                observer: Some(&events),
                node_id: "n",
                secret: "sk-SECRET",
            },
            || {
                calls.fetch_add(1, Ordering::SeqCst);
                let next = script.lock().ok().and_then(|mut s| s.next());
                async move { next.map_or(Ok(()), Err) }
            },
        )
        .await
        .map_err(TurnEnd::into_error);
        let events = events.0.into_inner().unwrap_or_default();
        (result, calls.load(Ordering::SeqCst), events)
    }

    #[tokio::test(start_paused = true)]
    async fn huge_retry_after_does_not_panic() {
        let huge = reply(429, &[("retry-after", "18446744073709551615")], "");
        let (result, calls, _) = run(
            ProviderSpec::default(),
            Duration::from_secs(60),
            &Full,
            vec![huge],
        )
        .await;
        assert_eq!(calls, 1);
        assert_eq!(
            result,
            Err(NodeError::ProviderError(format!(
                "default: 429, Retry-After {} s exceeds remaining budget 60 s",
                u64::MAX
            )))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn retry_events_are_reported() {
        let start = Instant::now();
        let (result, calls, events) = run(
            ProviderSpec::default(),
            Duration::from_secs(60),
            &Full,
            vec![reply(503, &[], ""), refused()],
        )
        .await;
        assert_eq!((result, calls), (Ok(()), 3));
        assert_eq!(start.elapsed(), Duration::from_millis(1500));
        let summary: Vec<(u32, &str, Duration)> = events
            .iter()
            .map(|e| (e.attempt, e.reason.as_str(), e.wait))
            .collect();
        assert_eq!(summary[0], (2, "HTTP 503", Duration::from_millis(500)));
        assert_eq!(summary[1].0, 3);
        assert!(summary[1].1.starts_with("connection error: "));
        assert_eq!(
            events[0].to_string(),
            "retry: node `n`, attempt 2 of 3 after HTTP 503 (waiting 0.5 s)"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn jitter_above_bound_is_clamped() {
        let start = Instant::now();
        let (result, _, events) = run(
            ProviderSpec::default(),
            Duration::from_secs(60),
            &Fixed(Duration::from_secs(3600)),
            vec![reply(500, &[], "")],
        )
        .await;
        assert_eq!(result, Ok(()));
        assert_eq!(events[0].wait, Duration::from_millis(500));
        assert_eq!(start.elapsed(), Duration::from_millis(500));
    }

    #[tokio::test(start_paused = true)]
    async fn key_is_redacted_from_retry_reasons() {
        let echoing = PromptError::Provider(ProviderError::from_transport_error(
            HttpError::transient("refused for key sk-SECRET"),
        ));
        let (result, _, events) = run(
            ProviderSpec::default(),
            Duration::from_secs(60),
            &Full,
            vec![echoing],
        )
        .await;
        assert_eq!(result, Ok(()));
        assert!(
            !events[0].reason.contains("sk-SECRET"),
            "{}",
            events[0].reason
        );
        assert!(events[0].reason.contains(REDACTED), "{}", events[0].reason);
    }

    #[test]
    fn redaction_covers_every_variant() {
        let all = [
            NodeError::BudgetExhausted("a k1 b".into()),
            NodeError::Timeout("k1".into()),
            NodeError::ProviderError("Bearer k1, k1".into()),
            NodeError::ValidationError("k1".into()),
            NodeError::CycleDetected("k1".into()),
        ];
        for error in all {
            let redacted = redact_error(error, "k1").to_string();
            assert!(
                !redacted.contains("k1") && redacted.contains(REDACTED),
                "{redacted}"
            );
        }
        assert_eq!(redact("text", ""), "text");
    }

    proptest! {
        /// For any attempt, base, cap and jitter value, the wait stays within
        /// `[0, min(cap, base × 2^(n−1))]` and computing it never panics.
        #[test]
        fn backoff_bound_holds(
            n in 1..=64u32,
            base_ms in 0..=3_600_000u64,
            max_ms in 0..=3_600_000u64,
            picked_ns in any::<u64>(),
        ) {
            let (base, max) = (Duration::from_millis(base_ms), Duration::from_millis(max_ms));
            let bound = backoff_bound(n, base, max);
            let exact = u128::from(base_ms) << (n - 1).min(64);
            prop_assert!(bound <= max);
            prop_assert_eq!(bound.as_millis(), exact.min(u128::from(max_ms)));
            let provider = provider(ProviderSpec {
                backoff_base_ms: Some(base_ms),
                backoff_max_ms: Some(max_ms),
                ..ProviderSpec::default()
            });
            let wait = backoff_wait(n, &provider, &Fixed(Duration::from_nanos(picked_ns)));
            prop_assert!(wait <= bound);
            let full = FullJitter.pick(bound);
            prop_assert!(full <= bound);
        }
    }
}
