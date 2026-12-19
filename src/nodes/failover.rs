//! Failover: a node's route of providers is tried in order until one
//! answers, within the node's single time budget.

use std::future::Future;

use rig::run::PromptError;
use tokio::time::Instant;

use super::provider::Provider;
use super::retry::{
    call_with_retries, redact, redact_error, FailoverEvent, Jitter, Retries, RetryObserver, TurnEnd,
};
use crate::engine::{NodeError, ServedBy};

/// One provider of a node's route and the model string it is sent.
pub(crate) struct Step<'a> {
    /// The provider.
    pub provider: &'a Provider,
    /// The whole model string, e.g. `openai:auto`.
    pub model: &'a str,
}

/// Everything [`call_with_failover`] needs besides the turns themselves.
pub(crate) struct Failover<'a> {
    /// The providers to try, in order; at least one.
    pub route: &'a [Step<'a>],
    /// The node's deadline, shared by every provider.
    pub deadline: Instant,
    /// Picks the backoff.
    pub jitter: &'a dyn Jitter,
    /// Told about each retry and about a failover.
    pub observer: Option<&'a dyn RetryObserver>,
    /// ID of the node.
    pub node_id: &'a str,
}

/// A reply and who served it.
#[derive(Debug)]
pub(crate) struct Served<T> {
    /// The reply.
    pub value: T,
    /// The provider and model that served it.
    pub served_by: ServedBy,
    /// The event to report when a fallback served it and the reply is
    /// accepted; `None` when the first provider served it.
    pub failover: Option<FailoverEvent>,
}

/// How one finished turn is reported.
struct Turn {
    /// Name of the provider.
    provider: String,
    /// Why the turn ended, without the provider's name.
    reason: String,
    /// Attempts made on the provider.
    attempts: u32,
}

/// Calls the providers of `failover.route` in order until one answers.
///
/// It does not call [`RetryObserver::on_failover`]: a reply from a fallback
/// carries the event in [`Served::failover`] for the caller to report.
///
/// For each provider, `setup` is called once with the provider and its
/// model string; it returns the API key read for that provider and the
/// attempt to make, which [`call_with_retries`] repeats as that provider's
/// settings allow. Each attempt is capped at the remaining budget divided by
/// the providers not yet tried, or at the provider's `attempt_timeout_ms`
/// (Decision R1).
///
/// A turn that ends with retries used up, an over-budget `Retry-After`, a
/// backoff past the deadline, an exhausted quota or the attempt cap moves on
/// to the next provider. A fatal error, including one from `setup`, fails the
/// node at once, after the reasons of any earlier turns.
///
/// # Errors
///
/// - With one provider, its own error, unchanged (item 02's messages).
/// - [`NodeError::Timeout`] if the last turn hit its attempt cap or the
///   budget ran out before it could start, naming the attempts per provider.
/// - [`NodeError::ProviderError`] starting `all providers failed: ` if every
///   turn ended otherwise.
/// - A fatal error, prefixed with the earlier turns' reasons.
///
/// Every API key read by `setup` is removed from the error and from the
/// reasons the observer sees.
pub(crate) async fn call_with_failover<T, S, F, Fut>(
    failover: Failover<'_>,
    mut setup: S,
) -> Result<Served<T>, NodeError>
where
    S: FnMut(&Provider, &str) -> Result<(String, F), NodeError>,
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, PromptError>>,
{
    let Failover {
        route,
        deadline,
        jitter,
        observer,
        node_id,
    } = failover;
    let several = route.len() > 1;
    let mut secrets: Vec<String> = Vec::with_capacity(route.len());
    let mut turns: Vec<Turn> = Vec::with_capacity(route.len());
    let redact_all = |error: NodeError, secrets: &[String]| {
        secrets
            .iter()
            .fold(error, |error, secret| redact_error(error, secret))
    };

    for (i, step) in route.iter().enumerate() {
        let name = step.provider.name();
        let (secret, attempt) = match setup(step.provider, step.model) {
            Ok(turn) => turn,
            Err(error) if several => {
                // `Provider::check` already names the provider.
                let named = message(&error).contains(&format!("provider `{name}`"));
                let error = if named {
                    error
                } else {
                    with_message(error, |m| format!("{name}: {m}"))
                };
                return Err(redact_all(after(error, &turns), &secrets));
            }
            Err(error) => return Err(redact_all(error, &secrets)),
        };
        secrets.push(secret);
        let providers_left = u32::try_from(route.len() - i).unwrap_or(u32::MAX);
        let result = call_with_retries(
            Retries {
                provider: step.provider,
                deadline,
                providers_left,
                jitter,
                observer,
                node_id,
                secret: secrets.last().map_or("", String::as_str),
            },
            attempt,
        )
        .await;
        let end = match result {
            Ok(value) => {
                // Reported by the caller once it accepts the reply, so a
                // reply it rejects (e.g. cut off) prints no warning.
                let failover = (i > 0).then(|| FailoverEvent {
                    node_id: node_id.to_owned(),
                    served_by: name.to_owned(),
                    failed: turns
                        .into_iter()
                        .map(|turn| (turn.provider, turn.reason))
                        .collect(),
                });
                return Ok(Served {
                    value,
                    served_by: ServedBy::new(name, step.model, i > 0),
                    failover,
                });
            }
            Err(end) => end,
        };
        let last = i + 1 == route.len();
        match end {
            TurnEnd::Fatal(error) => {
                return Err(redact_all(after(error, &turns), &secrets));
            }
            end if !several => return Err(redact_all(end.into_error(), &secrets)),
            TurnEnd::Over {
                error,
                attempts,
                cap,
            } => {
                let reason = match cap {
                    Some(cap) => format!("no reply within {} ms", cap.as_millis()),
                    None => strip_name(&error, name),
                };
                turns.push(Turn {
                    provider: name.to_owned(),
                    reason: redact_reasons(&reason, &secrets),
                    attempts,
                });
                if last {
                    let error = match cap {
                        Some(cap) => NodeError::Timeout(format!(
                            "no reply within {} ms on attempt {attempts} on provider `{name}`; {}",
                            cap.as_millis(),
                            tally(&turns)
                        )),
                        None => all_failed(&turns),
                    };
                    return Err(redact_all(error, &secrets));
                }
            }
            TurnEnd::Exhausted { attempts, .. } => {
                // The budget is gone, so no later provider could start either.
                turns.push(Turn {
                    provider: name.to_owned(),
                    reason: "time budget ran out".into(),
                    attempts,
                });
                let error = NodeError::Timeout(format!(
                    "time budget ran out before attempt {} on provider `{name}`; {}",
                    attempts + 1,
                    tally(&turns)
                ));
                return Err(redact_all(error, &secrets));
            }
        }
    }
    // `route` is never empty; reaching here means it was.
    Err(NodeError::ValidationError(
        "the node has no provider".into(),
    ))
}

/// Removes every secret in `secrets` from `text`.
fn redact_reasons(text: &str, secrets: &[String]) -> String {
    secrets
        .iter()
        .fold(text.to_owned(), |text, secret| redact(&text, secret))
}

/// The error's message without a leading `<name>: `.
fn strip_name(error: &NodeError, name: &str) -> String {
    let message = message(error);
    match message
        .strip_prefix(name)
        .and_then(|m| m.strip_prefix(": "))
    {
        Some(rest) => rest.to_owned(),
        None => message.to_owned(),
    }
}

/// ``N attempts made: `a` 1, `b` 2``.
fn tally(turns: &[Turn]) -> String {
    let total: u32 = turns.iter().map(|turn| turn.attempts).sum();
    let each: Vec<String> = turns
        .iter()
        .map(|turn| format!("`{}` {}", turn.provider, turn.attempts))
        .collect();
    let noun = if total == 1 { "attempt" } else { "attempts" };
    format!("{total} {noun} made: {}", each.join(", "))
}

/// ``all providers failed: a: …; b: …``.
fn all_failed(turns: &[Turn]) -> NodeError {
    NodeError::ProviderError(format!("all providers failed: {}", reasons(turns)))
}

/// ``a: …; b: …``.
fn reasons(turns: &[Turn]) -> String {
    let each: Vec<String> = turns
        .iter()
        .map(|turn| format!("{}: {}", turn.provider, turn.reason))
        .collect();
    each.join("; ")
}

/// `error` with the earlier turns' reasons in front, so no failure is hidden.
fn after(error: NodeError, turns: &[Turn]) -> NodeError {
    if turns.is_empty() {
        return error;
    }
    let earlier = reasons(turns);
    with_message(error, |m| format!("{earlier}; {m}"))
}

/// The message of `error`, whatever its variant.
fn message(error: &NodeError) -> &str {
    match error {
        NodeError::BudgetExhausted(m)
        | NodeError::Timeout(m)
        | NodeError::ProviderError(m)
        | NodeError::ValidationError(m)
        | NodeError::CycleDetected(m) => m,
    }
}

/// `error` with its message replaced by `f` of it, keeping the variant.
fn with_message(error: NodeError, f: impl FnOnce(&str) -> String) -> NodeError {
    match error {
        NodeError::BudgetExhausted(m) => NodeError::BudgetExhausted(f(&m)),
        NodeError::Timeout(m) => NodeError::Timeout(f(&m)),
        NodeError::ProviderError(m) => NodeError::ProviderError(f(&m)),
        NodeError::ValidationError(m) => NodeError::ValidationError(f(&m)),
        NodeError::CycleDetected(m) => NodeError::CycleDetected(f(&m)),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use proptest::prelude::*;
    use rig::error::ProviderError;
    use rig::http_client::{Error as HttpError, HeaderMap, HeaderValue, StatusCode};

    use super::*;
    use crate::config::Dag;
    use crate::nodes::provider::ProviderSet;

    /// What one attempt does.
    #[derive(Debug, Clone, Copy)]
    enum Outcome {
        Hang,
        Fail503,
        Fail401,
        Quota429,
        RetryAfter(u64),
        Ok(u64),
    }

    fn outcome() -> impl Strategy<Value = Outcome> {
        prop_oneof![
            Just(Outcome::Hang),
            Just(Outcome::Fail503),
            Just(Outcome::Fail401),
            Just(Outcome::Quota429),
            (0..=120u64).prop_map(Outcome::RetryAfter),
            (0..=90_000u64).prop_map(Outcome::Ok),
        ]
    }

    /// The error rig gives for a reply with `status`, `headers` and `body`.
    fn reply(status: u16, headers: &[(&'static str, String)], body: &str) -> PromptError {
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

    /// Returns the bound it is given.
    struct Full;

    impl Jitter for Full {
        fn pick(&self, bound: Duration) -> Duration {
            bound
        }
    }

    /// One attempt as it happened.
    #[derive(Debug, Clone)]
    struct Attempt {
        provider: usize,
        outcome: Outcome,
        start: Instant,
        /// The longest the attempt was allowed to take.
        cap: Duration,
        /// When it returned or was cut.
        end: Option<Instant>,
        /// Whether it returned `Ok`.
        ok: bool,
    }

    /// Sets `end` when the attempt's future is dropped, finished or cut.
    struct EndGuard(Arc<Mutex<Vec<Attempt>>>, usize);

    impl Drop for EndGuard {
        fn drop(&mut self) {
            if let Ok(mut log) = self.0.lock() {
                if let Some(attempt) = log.get_mut(self.1) {
                    attempt.end.get_or_insert_with(Instant::now);
                }
            }
        }
    }

    fn set_of(timeouts: &[Option<u64>], max_attempts: &[u32]) -> ProviderSet {
        let mut toml = String::from("default_provider = \"p0\"\n");
        for (i, (timeout, attempts)) in timeouts.iter().zip(max_attempts).enumerate() {
            toml.push_str(&format!(
                "[providers.p{i}]\nmax_attempts = {attempts}\nbackoff_base_ms = 100\nbackoff_max_ms = 1000\n"
            ));
            if let Some(ms) = timeout {
                toml.push_str(&format!("attempt_timeout_ms = {ms}\n"));
            }
        }
        toml.push_str("[[nodes]]\nid = \"a\"\nmodel = \"openai:auto\"\npreamble = \"p\"\n");
        let dag: Dag = match toml::from_str(&toml) {
            Ok(dag) => dag,
            Err(error) => panic!("{error}"),
        };
        match ProviderSet::from_config(&dag, &|_| Err(std::env::VarError::NotPresent)) {
            Ok(set) => set.with_api_key("k"),
            Err(error) => panic!("{error}"),
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]

        /// Over any route, budget and per-attempt outcomes, failover keeps
        /// to the deadline, the route order, the per-attempt caps and the
        /// rules for 401 and exhausted quota.
        #[test]
        fn failover_invariants(
            n in 1..=4usize,
            budget_ms in 1..=120_000u64,
            timeouts in prop::collection::vec(prop::option::of(1..=90_000u64), 4),
            max_attempts in prop::collection::vec(1..=3u32, 4),
            scripts in prop::collection::vec(prop::collection::vec(outcome(), 1..=3), 4),
        ) {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .start_paused(true)
                .build()
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let set = set_of(&timeouts[..n], &max_attempts[..n]);
            let names: Vec<String> = (0..n).map(|i| format!("p{i}")).collect();
            let (result, log, start, deadline, returned) = runtime.block_on(async {
                let route: Vec<Step<'_>> = names
                    .iter()
                    .filter_map(|name| set.get(name))
                    .map(|provider| Step { provider, model: "openai:auto" })
                    .collect();
                let start = Instant::now();
                let deadline = start + Duration::from_millis(budget_ms);
                let log: Arc<Mutex<Vec<Attempt>>> = Arc::default();
                let mut index = 0;
                let result = call_with_failover(
                    Failover {
                        route: &route,
                        deadline,
                        jitter: &Full,
                        observer: None,
                        node_id: "a",
                    },
                    |provider: &Provider, _model: &str| {
                        let i = index;
                        index += 1;
                        let script = scripts[i].clone();
                        let timeout = provider.attempt_timeout();
                        let providers_left = u32::try_from(n - i).unwrap_or(1);
                        let log = Arc::clone(&log);
                        let mut turn_attempt = 0;
                        let attempt = move || {
                            let outcome = script[turn_attempt.min(script.len() - 1)];
                            turn_attempt += 1;
                            let now = Instant::now();
                            let remaining = deadline.saturating_duration_since(now);
                            let cap = match timeout {
                                Some(t) => t.min(remaining),
                                None => remaining / providers_left,
                            };
                            let slot = {
                                let mut log = log.lock().unwrap_or_else(|e| e.into_inner());
                                log.push(Attempt { provider: i, outcome, start: now, cap, end: None, ok: false });
                                log.len() - 1
                            };
                            let log = Arc::clone(&log);
                            async move {
                                let guard = EndGuard(Arc::clone(&log), slot);
                                let result = match outcome {
                                    Outcome::Hang => std::future::pending().await,
                                    Outcome::Ok(ms) => {
                                        tokio::time::sleep(Duration::from_millis(ms)).await;
                                        if let Ok(mut log) = log.lock() {
                                            log[slot].ok = true;
                                        }
                                        Ok(())
                                    }
                                    Outcome::Fail503 => Err(reply(503, &[], "")),
                                    Outcome::Fail401 => Err(reply(401, &[], "")),
                                    Outcome::Quota429 => Err(reply(429, &[], r#"{"error":{"code":"insufficient_quota"}}"#)),
                                    Outcome::RetryAfter(s) => Err(reply(429, &[("retry-after", s.to_string())], "")),
                                };
                                drop(guard);
                                result
                            }
                        };
                        Ok((String::from("k"), attempt))
                    },
                )
                .await;
                let returned = Instant::now();
                let log = log.lock().unwrap_or_else(|e| e.into_inner()).clone();
                (result, log, start, deadline, returned)
            });
            let one_ms = Duration::from_millis(1);
            let ended = log.iter().filter_map(|a| a.end).max().unwrap_or(start);

            // Returns at or before the deadline, and no attempt outlives it.
            prop_assert!(returned <= deadline + one_ms);
            prop_assert!(ended <= returned);
            // Route order: once a provider's turn ends, it is not contacted again.
            prop_assert!(log.windows(2).all(|w| w[0].provider <= w[1].provider));
            for attempt in &log {
                let end = attempt.end.unwrap_or(ended);
                // No attempt runs past its cap.
                prop_assert!(end - attempt.start <= attempt.cap + one_ms, "{attempt:?}");
            }
            for (k, attempt) in log.iter().enumerate() {
                match attempt.outcome {
                    // A 401 ends the node: nothing is contacted after it.
                    Outcome::Fail401 => {
                        prop_assert_eq!(k + 1, log.len());
                    }
                    // An exhausted quota gets exactly one request, and the
                    // next provider is called with no sleep.
                    Outcome::Quota429 => {
                        if let Some(next) = log.get(k + 1) {
                            prop_assert_eq!(next.provider, attempt.provider + 1);
                            prop_assert_eq!(Some(next.start), attempt.end);
                        }
                    }
                    _ => {}
                }
            }
            match (&result, log.last()) {
                (Ok(served), Some(last)) => {
                    prop_assert!(last.ok);
                    prop_assert_eq!(&served.served_by.provider, &names[last.provider]);
                    prop_assert_eq!(served.served_by.fallback, last.provider > 0);
                }
                (Err(_), Some(last)) => prop_assert!(!last.ok),
                (Ok(_), None) => prop_assert!(false, "Ok without an attempt"),
                (Err(_), None) => {}
            }
        }
    }
}
