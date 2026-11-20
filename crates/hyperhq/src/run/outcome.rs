//! How a finished run is classified. Only the stream's structured events and the exit status count.

use crate::stream::ResultEvent;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    Silence,
    MaxRuntime,
    User,
    Shutdown,
    RateLimited,
    /// The agent asked a person (question or approval); the run ends so it holds no slot.
    WaitingHuman,
    /// The remote host the run works on stopped answering; the run waits for it in the queue.
    HostLost,
}

#[derive(Debug, Clone, Default)]
pub struct RunReport {
    /// The last `result` event: the CLI can emit one and keep running while background tasks finish.
    pub result: Option<ResultEvent>,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub stop: Option<StopReason>,
    /// `Some(resets_at_ms)` once a rate limit was seen.
    pub rate_limit: Option<Option<i64>>,
    /// The last top-level `error` of an assistant event.
    pub api_error: Option<String>,
    pub stderr_tail: String,
    /// Budget tokens seen in streamed assistant messages: what an aborted or crashed run cost
    /// even when its `result` reports nothing.
    pub streamed_tokens: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Success,
    Error {
        subtype: String,
    },
    AuthFailure,
    Crashed,
    TimeoutSilence,
    TimeoutMaxRuntime,
    Stopped,
    Interrupted,
    RateLimited,
    WaitingHuman,
    /// The credential's API credit is used up (`billing_error`): the run moves to the next one.
    CreditExhausted,
}

pub fn decide(r: &RunReport) -> Outcome {
    if r.api_error.as_deref() == Some("authentication_failed") {
        return Outcome::AuthFailure;
    }
    if r.stop == Some(StopReason::WaitingHuman) {
        return Outcome::WaitingHuman;
    }
    // A deliberate stop (Stop button, reassign, close) wins over a `result` the CLI emitted
    // before it lingered: that text is not the agent's final word.
    if r.stop == Some(StopReason::User) {
        return Outcome::Stopped;
    }
    let success = r.result.as_ref().is_some_and(ResultEvent::is_success);
    // The CLI's synthetic message for "Credit balance is too low" (CLI 2.1.312 source).
    if r.api_error.as_deref() == Some("billing_error") && !success {
        return Outcome::CreditExhausted;
    }
    if let Some(stop) = r.stop
        && !success
    {
        return match stop {
            StopReason::Silence => Outcome::TimeoutSilence,
            StopReason::MaxRuntime => Outcome::TimeoutMaxRuntime,
            StopReason::User => Outcome::Stopped,
            StopReason::Shutdown | StopReason::HostLost => Outcome::Interrupted,
            StopReason::RateLimited => Outcome::RateLimited,
            StopReason::WaitingHuman => Outcome::WaitingHuman,
        };
    }
    if r.rate_limit.is_some() && !success {
        return Outcome::RateLimited;
    }
    match &r.result {
        Some(res) if res.is_success() => Outcome::Success,
        Some(res) => Outcome::Error {
            subtype: res.subtype.clone(),
        },
        None => Outcome::Crashed,
    }
}

impl RunReport {
    /// Tokens to charge: the result's figure, or what was streamed if that is more.
    pub fn charged_tokens(&self) -> i64 {
        self.result
            .as_ref()
            .map_or(0, ResultEvent::budget_tokens)
            .max(self.streamed_tokens)
    }
}

impl Outcome {
    /// Failures feed the retry policy. Stops, shutdowns and rate limits do not; auth failures
    /// block the task instead of retrying.
    pub fn counts_as_failure(&self) -> bool {
        matches!(
            self,
            Outcome::Error { .. } | Outcome::Crashed | Outcome::TimeoutSilence | Outcome::TimeoutMaxRuntime
        )
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Outcome::Success => "success",
            Outcome::Error { .. } => "error",
            Outcome::AuthFailure => "auth_failure",
            Outcome::Crashed => "crashed",
            Outcome::TimeoutSilence => "timeout_silence",
            Outcome::TimeoutMaxRuntime => "timeout_max_runtime",
            Outcome::Stopped => "stopped",
            Outcome::Interrupted => "interrupted",
            Outcome::RateLimited => "rate_limited",
            Outcome::WaitingHuman => "waiting_human",
            Outcome::CreditExhausted => "credit_exhausted",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn res(subtype: &str, is_error: bool) -> Option<ResultEvent> {
        Some(ResultEvent {
            subtype: subtype.into(),
            is_error,
            text: None,
            usage: None,
            total_cost_usd: None,
            session_id: None,
            model_usage: None,
        })
    }

    fn report(result: Option<ResultEvent>, exit: i32, stop: Option<StopReason>) -> RunReport {
        RunReport {
            result,
            exit_code: Some(exit),
            stop,
            ..Default::default()
        }
    }

    #[test]
    fn decide_table() {
        assert_eq!(decide(&report(res("success", false), 0, None)), Outcome::Success);
        // Paperclip counted this as adapter_failed (spec §18).
        assert_eq!(decide(&report(res("success", false), 143, None)), Outcome::Success);
        assert_eq!(
            decide(&report(res("success", false), 0, Some(StopReason::Silence))),
            Outcome::Success
        );
        assert_eq!(
            decide(&report(
                res("error_during_execution", true),
                0,
                Some(StopReason::Silence)
            )),
            Outcome::TimeoutSilence
        );
        assert_eq!(
            decide(&report(None, 143, Some(StopReason::MaxRuntime))),
            Outcome::TimeoutMaxRuntime
        );
        assert_eq!(decide(&report(None, 0, Some(StopReason::User))), Outcome::Stopped);
        assert_eq!(
            decide(&report(res("success", false), 0, Some(StopReason::User))),
            Outcome::Stopped
        );
        assert_eq!(
            decide(&report(None, 0, Some(StopReason::Shutdown))),
            Outcome::Interrupted
        );
        assert_eq!(
            decide(&report(None, 0, Some(StopReason::HostLost))),
            Outcome::Interrupted
        );
        assert_eq!(
            decide(&report(None, 0, Some(StopReason::RateLimited))),
            Outcome::RateLimited
        );
        assert_eq!(
            decide(&report(res("error_max_turns", true), 1, None)),
            Outcome::Error {
                subtype: "error_max_turns".into()
            }
        );
        assert_eq!(decide(&report(None, 134, None)), Outcome::Crashed);
        let auth = RunReport {
            api_error: Some("authentication_failed".into()),
            ..report(res("success", true), 1, None)
        };
        assert_eq!(decide(&auth), Outcome::AuthFailure);
        let rl = RunReport {
            rate_limit: Some(None),
            ..report(None, 0, None)
        };
        assert_eq!(decide(&rl), Outcome::RateLimited);
        let credit = RunReport {
            api_error: Some("billing_error".into()),
            ..report(res("success", true), 1, None)
        };
        assert_eq!(decide(&credit), Outcome::CreditExhausted);
        // A run that succeeded after a billing hiccup is a success.
        let fine = RunReport {
            api_error: Some("billing_error".into()),
            ..report(res("success", false), 0, None)
        };
        assert_eq!(decide(&fine), Outcome::Success);
    }

    #[test]
    fn failure_classes() {
        assert!(Outcome::Crashed.counts_as_failure());
        assert!(Outcome::TimeoutSilence.counts_as_failure());
        for o in [
            Outcome::Success,
            Outcome::Stopped,
            Outcome::Interrupted,
            Outcome::RateLimited,
            Outcome::AuthFailure,
            Outcome::CreditExhausted,
        ] {
            assert!(!o.counts_as_failure(), "{o:?}");
        }
    }
}
