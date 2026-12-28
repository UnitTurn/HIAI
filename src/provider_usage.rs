//! Optional, scoped diagnostics. Retain counts and short correlation IDs only.
//! No account queries, transcript reads or changes to the provider protocol.
use crate::identity::Peer;
use serde::Serialize;
use serde_json::Value;
use std::{
    cell::RefCell,
    collections::HashMap,
    sync::{Arc, Mutex},
};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct Usage {
    pub submitted: bool,
    pub model_calls: Option<u64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
}

type Sink = Arc<Mutex<Usage>>;
thread_local! {
    static CURRENT: RefCell<Option<Sink>> = const { RefCell::new(None) };
}

struct Restore(Option<Sink>);
impl Drop for Restore {
    fn drop(&mut self) {
        CURRENT.set(self.0.take());
    }
}

/// Measure one exchange. Nested uses get independent scopes, including on
/// unwind. An I/O worker keeps only its own Arc if the outer call times out.
pub fn measure<R>(op: impl FnOnce() -> R) -> (R, Usage) {
    let sink = Arc::new(Mutex::new(Usage::default()));
    let _guard = Restore(CURRENT.replace(Some(sink.clone())));
    let result = op();
    let usage = sink.lock().map(|v| *v).unwrap_or_default();
    (result, usage)
}

pub(super) fn capture() -> Option<Collector> {
    CURRENT.with_borrow(|current| {
        current.as_ref().map(|sink| Collector {
            sink: sink.clone(),
            ..Collector::default()
        })
    })
}

const MAX_SAFE: u64 = 9_007_199_254_740_991;
const CODEX: [&str; 4] = [
    "inputTokens",
    "outputTokens",
    "cachedInputTokens",
    "reasoningOutputTokens",
];
const AGY: [&str; 4] = [
    "input_tokens",
    "output_tokens",
    "cache_read_tokens",
    "thinking_tokens",
];

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
struct Counts([Option<u64>; 4]);

impl Counts {
    fn read(value: &Value, names: [&str; 4]) -> Self {
        let mut fields = names.map(|name| value[name].as_u64().filter(|&n| n <= MAX_SAFE));
        let total = if names == CODEX {
            "totalTokens"
        } else {
            "total_tokens"
        };
        if let (Some(a), Some(b), Some(reported)) = (
            fields[0],
            fields[1],
            value.get(total).filter(|n| !n.is_null()),
        ) && reported.as_u64() != Some(a + b)
        {
            return Self::default();
        }
        // Codex includes cached input in inputTokens. AGY can report cache
        // reads separately from net input and they can exceed input_tokens.
        for (part, whole) in [(2, 0), (3, 1)] {
            if names == AGY && part == 2 {
                continue;
            }
            if fields[part].zip(fields[whole]).is_some_and(|(x, y)| x > y) {
                fields[part] = None;
            }
        }
        Self(fields)
    }

    fn add(self, other: Self) -> Self {
        Self(std::array::from_fn(|i| {
            self.0[i]?
                .checked_add(other.0[i]?)
                .filter(|&n| n <= MAX_SAFE)
        }))
    }

    fn compatible(self, other: Self) -> bool {
        self.0
            .into_iter()
            .zip(other.0)
            .all(|(a, b)| a.zip(b).is_none_or(|(a, b)| a == b))
    }
}

// AGY's result.usage spans the conversation. In a resumed conversation,
// only DONE steps following the current user_input belong to this exchange.
// See https://antigravity.google/docs/cli/headless/#read-the-results
struct AgyTurn {
    conversation: Uuid,
    boundary: u64,
    steps: HashMap<u64, Counts>,
    ambiguous: bool,
}

impl AgyTurn {
    fn finish(self, peer: Peer, cumulative: Counts) -> Counts {
        if self.conversation != peer.id || self.ambiguous {
            return Counts::default();
        }
        let mut counts = self
            .steps
            .into_values()
            .reduce(Counts::add)
            .unwrap_or_default();
        // The terminal session counters are only a sanity bound here. They
        // cannot fill a missing step or serve as a second source of tokens.
        for (value, cap) in counts.0.iter_mut().zip(cumulative.0) {
            if (*value).zip(cap).is_some_and(|(n, bound)| n > bound) {
                *value = None;
            }
        }
        counts
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Sample {
    last: Counts,
    total: Counts,
}

enum Reading {
    Tokens(Sample),
    Completion(String, Counts),
}

#[derive(Default)]
pub(super) struct Collector {
    sink: Sink,
    sent: bool,
    thread: String,
    turn: Option<String>,
    previous_turn: Option<String>,
    baseline: Option<Counts>,
    last: Option<Sample>,
    sum: Option<Counts>,
    early: Vec<(String, Reading)>,
    responses: HashMap<String, Counts>,
    raw_sum: Option<Counts>,
    raw_invalid: bool,
    ambiguous: bool,
    agy: Option<AgyTurn>,
}

fn identity(v: &Value) -> Option<&str> {
    v.as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
}

impl Collector {
    pub(super) fn submitted(&mut self) {
        self.sent = true;
        if let Ok(mut value) = self.sink.lock() {
            value.submitted = true;
        }
    }

    fn publish(&self, counts: Counts, model_calls: Option<u64>) {
        if let Ok(mut current) = self.sink.lock() {
            let [input_tokens, output_tokens, cached_tokens, reasoning_tokens] = counts.0;
            *current = Usage {
                submitted: self.sent,
                model_calls,
                input_tokens,
                output_tokens,
                cached_tokens,
                reasoning_tokens,
            };
        }
    }

    pub(super) fn agy_step(&mut self, expected: Option<Peer>, frame: &Value) {
        let step = &frame["step_update"];
        if !self.sent || step["state"] != "DONE" {
            return;
        }
        let Some(conversation) = step["conversation_id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .filter(|u| !u.is_nil())
        else {
            return;
        };
        if expected.is_some_and(|peer| peer.id != conversation)
            || frame
                .get("conversation_id")
                .is_some_and(|v| !v.is_null() && *v != step["conversation_id"])
        {
            return;
        }
        let Some(index) = step["step_index"].as_u64().filter(|&i| i <= MAX_SAFE) else {
            return;
        };
        if step["step_type"] == "user_input" {
            // A repeated boundary must not erase already observed steps.
            if self.agy.as_ref().is_none_or(|turn| {
                (conversation == turn.conversation && index > turn.boundary)
                    || (conversation != turn.conversation && expected.is_some())
            }) {
                self.agy = Some(AgyTurn {
                    conversation,
                    boundary: index,
                    steps: HashMap::new(),
                    ambiguous: false,
                });
            }
            return;
        }
        let Some(turn) = self.agy.as_mut() else {
            return;
        };
        if turn.ambiguous
            || conversation != turn.conversation
            || index <= turn.boundary
            || !step["usage"].is_object()
            || identity(&step["step_type"]).is_none()
        {
            return;
        }
        let counts = Counts::read(&step["usage"], AGY);
        if let Some(prior) = turn.steps.get(&index) {
            turn.ambiguous = *prior != counts;
        } else if turn.steps.len() >= 1024 {
            turn.ambiguous = true;
        } else {
            turn.steps.insert(index, counts);
        }
    }

    /// Neither a user-turn index nor the number of emitted steps counts
    /// upstream requests. A first-turn result can be used directly once.
    pub(super) fn agy_result(mut self, peer: Peer, frame: &Value) {
        if self.sent
            && frame
                .get("conversation_id")
                .is_none_or(|v| v.is_null() || v.as_str().is_some_and(|s| s == peer.id.to_string()))
        {
            let result = &frame["result"];
            let cumulative = Counts::read(&result["usage"], AGY);
            let counts = match result["num_turns"].as_u64() {
                Some(1) if cumulative != Counts::default() => cumulative,
                Some(0) => Counts::default(),
                _ => self
                    .agy
                    .take()
                    .map(|turn| turn.finish(peer, cumulative))
                    .unwrap_or_default(),
            };
            self.publish(counts, None);
        }
    }

    pub(super) fn target(&mut self, peer: Peer) {
        self.thread = peer.id.to_string();
    }

    pub(super) fn resuming(&mut self, peer: Peer, previous: Option<&str>) {
        self.target(peer);
        self.previous_turn = previous
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .map(str::to_owned);
    }

    pub(super) fn turn(&mut self, id: &str) {
        self.turn = Some(id.to_owned());
        for (turn, data) in std::mem::take(&mut self.early) {
            if turn == id {
                self.record(data)
            }
        }
    }

    pub(super) fn observe(&mut self, frame: &Value) {
        if self.thread.is_empty() || frame.get("id").is_some() || self.ambiguous {
            return;
        }
        let p = &frame["params"];
        if p["threadId"] != self.thread {
            return;
        }
        let Some(turn) = identity(&p["turnId"]) else {
            return;
        };
        // The local server may replay the preceding terminal turn on resume.
        // This total can validate a delta, never contribute to the measured sum.
        if self.turn.is_none()
            && self.previous_turn.as_deref() == Some(turn)
            && frame["method"] == "thread/tokenUsage/updated"
        {
            self.baseline = Some(Counts::read(&p["tokenUsage"]["total"], CODEX));
            return;
        }
        if !self.sent || self.turn.as_deref().is_some_and(|id| id != turn) {
            return;
        }
        let data = match frame["method"].as_str() {
            Some("thread/tokenUsage/updated") => Reading::Tokens(Sample {
                last: Counts::read(&p["tokenUsage"]["last"], CODEX),
                total: Counts::read(&p["tokenUsage"]["total"], CODEX),
            }),
            // No raw-event opt-in. A server that independently supplies an
            // explicit upstream completion ID can prove that individual call.
            Some("rawResponse/completed") => Reading::Completion(
                identity(&p["responseId"]).unwrap_or_default().to_owned(),
                Counts::read(&p["usage"], CODEX),
            ),
            _ => return,
        };
        if self.turn.is_some() {
            self.record(data);
        } else if self.early.len() < 16 {
            // A notification can precede the turn/start acknowledgement.
            self.early.push((turn.to_owned(), data));
        } else {
            self.ambiguous = true;
        }
    }

    fn record(&mut self, data: Reading) {
        if self.ambiguous {
            return;
        }
        match data {
            Reading::Tokens(sample) => {
                if self.last == Some(sample) {
                    return;
                }
                let previous = self.last.map(|x| x.total).or(self.baseline);
                let verified = Counts(std::array::from_fn(|i| {
                    let count = sample.last.0[i]?;
                    match (previous.and_then(|c| c.0[i]), sample.total.0[i]) {
                        (Some(before), Some(after)) if after.checked_sub(before) == Some(count) => {
                            Some(count)
                        }
                        (Some(_), Some(_)) => None,
                        _ if self.last.is_some() => None,
                        (_, Some(total)) if total < count => None,
                        _ => Some(count),
                    }
                }));
                self.sum = Some(self.sum.map_or(verified, |sum| sum.add(verified)));
                self.last = Some(sample);
            }
            Reading::Completion(id, counts) => {
                if self.raw_invalid {
                    return;
                }
                if id.is_empty() {
                    self.raw_invalid = true;
                } else if let Some(previous) = self.responses.get(&id) {
                    if previous == &counts {
                        return;
                    }
                    self.raw_invalid = true;
                } else if self.responses.len() >= 1024 {
                    self.raw_invalid = true;
                } else {
                    self.responses.insert(id, counts);
                    self.raw_sum = Some(self.raw_sum.map_or(counts, |total| total.add(counts)));
                }
            }
        }
        if self.raw_invalid {
            self.raw_sum = None
        }
        let (counts, calls) = match (self.sum, self.raw_sum) {
            (Some(visible), Some(raw)) if !visible.compatible(raw) => (Counts::default(), None),
            (visible, Some(raw)) if !self.ambiguous => {
                let tokens = Counts(std::array::from_fn(|i| {
                    raw.0[i].or_else(|| visible.and_then(|v| v.0[i]))
                }));
                (tokens, Some(self.responses.len() as u64))
            }
            (visible, _) => (visible.unwrap_or_default(), None),
        };
        self.publish(counts, calls);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Host;
    use serde_json::json;

    const THREAD: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    fn readings(frames: &[Value]) -> Usage {
        measure(|| {
            let mut meter = capture().unwrap();
            meter.target(Peer::new(Host::Codex, THREAD).unwrap());
            meter.submitted();
            meter.turn("turn");
            for v in frames {
                meter.observe(v)
            }
        })
        .1
    }

    #[test]
    fn usage_distinct_upstream_response_ids_only() {
        let raw = |response: &str, turn: &str, count: u64| {
            json!({
            "method":"rawResponse/completed","params":{"threadId":THREAD,"turnId":turn,
                "responseId":response,"usage":{"inputTokens":count,"outputTokens":4},
                "usageMetadata":{"metadata":"private"}}})
        };
        let first = raw("a", "turn", 7);
        let second = raw("b", "turn", 9);
        let value = readings(&[
            first.clone(),
            raw("a", "other", 123),
            first.clone(),
            second.clone(),
        ]);
        assert_eq!(
            value,
            Usage {
                submitted: true,
                model_calls: Some(2),
                input_tokens: Some(16),
                output_tokens: Some(8),
                ..Default::default()
            }
        );
        assert!(!serde_json::to_string(&value).unwrap().contains("private"));
        assert_eq!(readings(&[first, raw("a", "turn", 8)]).model_calls, None);
        assert_eq!(readings(&[second, raw("", "turn", 3)]).model_calls, None);
    }

    #[test]
    fn usage_missing_inconsistent_or_overflowing_samples_remain_unknown() {
        let notice = |last: Value, total: Value| {
            json!({"method":"thread/tokenUsage/updated",
            "params":{"threadId":THREAD,"turnId":"turn","tokenUsage":{"last":last,"total":total}}})
        };
        let without = json!({"inputTokens":0,"cachedInputTokens":0,"reasoningOutputTokens":-1});
        let single = readings(&[notice(without, Value::Null)]);
        assert_eq!(single.input_tokens, Some(0));
        assert_eq!(single.cached_tokens, Some(0));
        assert_eq!(single.output_tokens, None);
        assert_eq!(single.reasoning_tokens, None);
        let first = notice(json!({"inputTokens":9}), json!({"inputTokens":109}));
        let gap = notice(json!({"inputTokens":2}), json!({"inputTokens":110}));
        assert_eq!(readings(&[first, gap]).input_tokens, None);
        let malformed = notice(
            json!({"inputTokens":"private","outputTokens":u64::MAX}),
            json!({"inputTokens":999}),
        );
        assert_eq!(
            readings(&[malformed]),
            Usage {
                submitted: true,
                ..Default::default()
            }
        );
        assert_eq!(
            Counts::read(
                &json!({"input_tokens":4,"output_tokens":2,"total_tokens":1}),
                AGY
            ),
            Counts::default()
        );
        assert_eq!(
            Counts::read(&json!({"input_tokens":2,"cache_read_tokens":5}), AGY).0[2],
            Some(5)
        );
        assert_eq!(
            Counts::read(&json!({"inputTokens":2,"cachedInputTokens":5}), CODEX).0[2],
            None
        );
        let huge = Counts([Some(MAX_SAFE); 4]);
        assert_eq!(huge.add(huge), Counts::default());
    }
}
