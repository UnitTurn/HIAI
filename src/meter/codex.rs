//! Desktop Codex emits a token_usage_record for an individual response.
//! Its per-response usage already includes cached input and reasoning output.
use super::{Reading, Sample, utc_ms};
use crate::{
    codex_presence,
    identity::{Host, Peer},
};
use anyhow::{Result, ensure};
use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor, value::MapAccessDeserializer},
};
use std::{
    fmt,
    marker::PhantomData,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub(super) fn path(root: &Path, peer: Peer) -> Result<PathBuf> {
    let file = codex_presence::meter_path(root, peer)?;
    single_link(&file)?;
    Ok(file)
}

// A filename matching the thread is not sufficient if it is another link
// to an unrelated file. Do not request any data access during discovery.
fn single_link(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, GetFileInformationByHandle,
        };
        let file = std::fs::File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the borrowed metadata handle and output remain live for the call.
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
        ensure!(
            ok != 0
                && info.nNumberOfLinks == 1
                && info.dwFileAttributes
                    & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
                    == 0,
            "unverified Codex rollout"
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = path.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.nlink() == 1,
            "unverified Codex rollout"
        );
    }
    Ok(())
}

// A derived struct normally also accepts a positional JSON array. Require
// named objects at both nested boundaries, without buffering a JSON tree.
fn object<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<T, D::Error> {
    struct Object<T>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Object<T> {
        type Value = T;

        fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
            out.write_str("a JSON object")
        }

        fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<T, M::Error> {
            T::deserialize(MapAccessDeserializer::new(map))
        }
    }
    d.deserialize_map(Object::<T>(PhantomData))
}

// First read only the envelope discriminator, regardless of field order.
// Derived visitors consume every other field as IgnoredAny. Only a matching
// record gets a second pass, borrowing the few identity and usage fields.
#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(borrow, rename = "type")]
    kind: Option<&'a str>,
}

#[derive(Deserialize)]
struct Record<'a> {
    timestamp: &'a str,
    #[serde(borrow, deserialize_with = "object")]
    payload: Payload<'a>,
}

#[derive(Deserialize)]
struct Payload<'a> {
    thread_id: &'a str,
    #[serde(borrow)]
    turn_id: Option<&'a str>,
    response_id: &'a str,
    model: &'a str,
    #[serde(deserialize_with = "object")]
    usage: Usage,
}

#[derive(Deserialize)]
struct Usage {
    input_tokens: u64,
    cached_input_tokens: Option<u64>,
    cache_write_input_tokens: Option<u64>,
    output_tokens: u64,
    reasoning_output_tokens: Option<u64>,
    total_tokens: Option<u64>,
}

impl Usage {
    fn valid(&self) -> bool {
        const MAX_SAFE: u64 = 9_007_199_254_740_991;
        self.input_tokens
            .checked_add(self.output_tokens)
            .is_some_and(|sum| sum <= MAX_SAFE && self.total_tokens.is_none_or(|n| n == sum))
            && self
                .cached_input_tokens
                .is_none_or(|n| n <= self.input_tokens)
            && self
                .cache_write_input_tokens
                .is_none_or(|n| n <= self.input_tokens)
            && self
                .reasoning_output_tokens
                .is_none_or(|n| n <= self.output_tokens)
    }
}

// Never pass arbitrary transcript strings through to labels or pricing.
fn known_model(model: &str) -> bool {
    matches!(
        model,
        "gpt-6.3-astra"
            | "gpt-6.2-astra"
            | "gpt-6.2-sol"
            | "gpt-6.1-sol"
            | "gpt-6.1-terra"
            | "gpt-6-astra"
            | "gpt-6-sol"
            | "gpt-6-luna"
            | "gpt-5.6-sol"
            | "gpt-5.6-luna"
            | "gpt-5.6-terra"
            | "gpt-6.3"
            | "gpt-6.2"
            | "gpt-6"
            | "gpt-5.5"
            | "gpt-5.4"
            | "gpt-5.4-mini"
            | "gpt-5.3-codex"
            | "gpt-5.3-codex-spark"
            | "gpt-5.2"
            | "gpt-5.2-codex"
            | "gpt-5.1"
            | "gpt-5.1-codex"
            | "gpt-5.1-codex-max"
            | "gpt-5.1-codex-mini"
            | "gpt-5"
            | "gpt-5-codex"
            | "gpt-5-mini"
            | "codex-mini-latest"
            | "o3"
            | "o4-mini"
    )
}

fn identifier(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id.bytes().any(|b| b.is_ascii_alphanumeric())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn uuid(value: &str) -> Option<Uuid> {
    if value.len() != 36 {
        return None;
    }
    Uuid::parse_str(value).ok().filter(|id| !id.is_nil())
}

pub(super) fn parse(peer: Peer, line: &[u8]) -> Reading {
    if peer.host != Host::Codex || peer.id.is_nil() {
        return Reading::Invalid;
    }
    let Ok(text) = std::str::from_utf8(line) else {
        return Reading::Invalid;
    };
    // Most lines (including very large tool results) need no JSON decoder.
    // A matching byte string alone never establishes the event type.
    if !text.contains(r#""token_usage_record""#) {
        return Reading::Skip;
    }
    if !line.trim_ascii_start().starts_with(b"{") {
        return Reading::Invalid;
    }
    let Ok(envelope) = serde_json::from_str::<Envelope<'_>>(text) else {
        return Reading::Invalid;
    };
    if envelope.kind != Some("token_usage_record") {
        return Reading::Skip;
    }
    let Ok(record) = serde_json::from_str::<Record<'_>>(text) else {
        return Reading::Invalid;
    };
    let Some(at_ms) = utc_ms(record.timestamp) else {
        return Reading::Invalid;
    };
    let p = record.payload;
    if uuid(p.thread_id) != Some(peer.id) || !identifier(p.response_id) || !p.usage.valid() {
        return Reading::Invalid;
    }
    let model = if known_model(p.model) {
        p.model
    } else if super::model_ok(p.model)
        && (p
            .model
            .strip_prefix("gpt-")
            .or_else(|| p.model.strip_prefix('o'))
            .is_some_and(|s| s.starts_with(|ch: char| ch.is_ascii_digit()))
            || p.model.starts_with("codex-") && p.model != "codex-auto-review")
    {
        // Keep independently verified counters for a future model, but never
        // pass an unrecognized string to the UI or silently alias its tariff.
        super::UNKNOWN_CODEX
    } else {
        return Reading::Invalid;
    };
    Reading::Sample(Sample {
        key: p.response_id.to_owned(),
        at_ms,
        model: model.to_owned(),
        input: p.usage.input_tokens,
        cached: p.usage.cached_input_tokens,
        output: p.usage.output_tokens,
        reasoning: p.usage.reasoning_output_tokens,
        turn: p.turn_id.and_then(uuid).map(|id| id.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn peer() -> Peer {
        Peer {
            host: Host::Codex,
            id: Uuid::new_v4(),
        }
    }

    fn fixture(p: Peer) -> Value {
        json!({
            "timestamp":"2025-01-02T03:04:05.123Z",
            "ordinal":7,
            "type":"token_usage_record",
            "payload":{
                "thread_id":p.id.to_string(),
                "turn_id":Uuid::new_v4().to_string(),
                "root_turn_id":Uuid::new_v4().to_string(),
                "session_id":Uuid::new_v4().to_string(),
                "response_id":"x".repeat(55),
                "model":"gpt-6.3-astra",
                "usage":{
                    "input_tokens":120, "cached_input_tokens":85,
                    "cache_write_input_tokens":0, "output_tokens":24,
                    "reasoning_output_tokens":6, "total_tokens":144
                },
                "turn_token_usage":{"input_tokens":8888,"output_tokens":234},
                "thread_token_usage":{"input_tokens":9999,"output_tokens":567}
            }
        })
    }

    fn read(p: Peer, record: &Value) -> Reading {
        parse(p, &serde_json::to_vec(record).unwrap())
    }

    fn sample(p: Peer, record: &Value) -> Sample {
        let Reading::Sample(s) = read(p, record) else {
            panic!("expected one response");
        };
        s
    }

    #[test]
    fn only_the_response_identifies_a_call_and_only_its_usage_counts() {
        let p = peer();
        let mut record = fixture(p);
        let s = sample(p, &record);
        assert_eq!(s.key, "x".repeat(55));
        assert_eq!(s.model, "gpt-6.3-astra");
        assert_eq!(s.at_ms, 1_735_787_045_123);
        assert_eq!(s.turn.as_deref(), record["payload"]["turn_id"].as_str());
        assert_eq!((s.input, s.cached), (120, Some(85)));
        assert_eq!((s.output, s.reasoning), (24, Some(6)));
        record["ordinal"] = json!(42);
        record["timestamp"] = json!("2025-01-02T03:04:06.123Z");
        assert_eq!(sample(p, &record).key, s.key);
        record["payload"]["response_id"] = json!("other.1-test_id");
        assert_ne!(sample(p, &record).key, s.key);
        record["payload"]
            .as_object_mut()
            .unwrap()
            .remove("response_id");
        assert!(matches!(read(p, &record), Reading::Invalid));
    }

    #[test]
    fn unknown_parts_stay_unknown_and_no_turn_is_inferred() {
        let p = peer();
        let mut record = fixture(p);
        let payload = &mut record["payload"];
        payload.as_object_mut().unwrap().remove("turn_id");
        payload["usage"] = json!({"input_tokens":20,"output_tokens":2});
        let s = sample(p, &record);
        assert_eq!((s.turn, s.cached, s.reasoning), (None, None, None));
        record["payload"]["turn_id"] = json!("not-a-uuid");
        record["payload"]["usage"]["cached_input_tokens"] = json!(0);
        record["payload"]["usage"]["reasoning_output_tokens"] = json!(0);
        let s = sample(p, &record);
        assert_eq!((s.turn, s.cached, s.reasoning), (None, Some(0), Some(0)));
    }

    #[test]
    fn unrelated_events_and_nested_records_never_count() {
        let p = peer();
        let mut record = fixture(p);
        let large = json!({"type":"event_msg","payload":{"padding":"x".repeat(256 * 1024)}});
        assert!(matches!(read(p, &large), Reading::Skip));
        record["payload"]["type"] = json!("token_usage_record");
        for kind in [
            "token_count",
            "event_msg",
            "raw_response_completed",
            "auto_approval",
        ] {
            record["type"] = json!(kind);
            assert!(matches!(read(p, &record), Reading::Skip));
        }
        let nested = json!({"payload":fixture(p)});
        assert!(matches!(read(p, &nested), Reading::Skip));
        let duplicate =
            fixture(p)
                .to_string()
                .replacen("\"type\":", "\"type\":\"event_msg\",\"type\":", 1);
        assert!(matches!(parse(p, duplicate.as_bytes()), Reading::Invalid));
    }

    #[test]
    fn future_codex_models_keep_counters_without_passing_through_unknown_text() {
        let p = peer();
        let mut data = fixture(p);
        data["payload"]["model"] = json!("gpt-123-new-variant");
        let observed = sample(p, &data);
        assert_eq!(observed.model, crate::meter::UNKNOWN_CODEX);
        assert_eq!(
            observed.input,
            data["payload"]["usage"]["input_tokens"].as_u64().unwrap()
        );
        let duplicate = sample(p, &data);
        assert_eq!(observed.key, duplicate.key);
    }

    #[test]
    fn reject_cross_thread_records_untrusted_labels_and_bad_identifiers() {
        let p = peer();
        let record = fixture(p);
        assert!(matches!(read(peer(), &record), Reading::Invalid));
        assert!(matches!(
            read(
                Peer {
                    host: Host::Agy,
                    ..p
                },
                &record
            ),
            Reading::Invalid
        ));
        for (name, value) in [
            ("thread_id", json!(Uuid::nil().to_string())),
            ("model", json!("gpt-6.3/invalid")),
            ("model", json!("codex-auto-review")),
            ("model", json!("arbitrary")),
            ("response_id", json!("")),
            ("response_id", json!("x".repeat(129))),
            ("response_id", json!("invalid/input")),
            ("response_id", json!("bad\nvalue")),
        ] {
            let mut changed = record.clone();
            changed["payload"][name] = value;
            assert!(matches!(read(p, &changed), Reading::Invalid), "{name}");
        }
        let mut invalid_time = record;
        invalid_time["timestamp"] = json!("invalid");
        assert!(matches!(read(p, &invalid_time), Reading::Invalid));
    }

    #[test]
    fn reject_incomplete_ambiguous_or_inconsistent_usage() {
        let p = peer();
        for usage in [
            Value::Null,
            json!([120, 85, 0, 24, 6, 144]),
            json!({"input_tokens":20}),
            json!({"output_tokens":2}),
            json!({"input_tokens":-1,"output_tokens":2}),
            json!({"input_tokens":"20","output_tokens":2}),
            json!({"input_tokens":20,"output_tokens":2.5}),
            json!({"input_tokens":20,"output_tokens":2,"total_tokens":23}),
            json!({"input_tokens":20,"output_tokens":2,"cached_input_tokens":21}),
            json!({"input_tokens":20,"output_tokens":2,"reasoning_output_tokens":3}),
            json!({"input_tokens":20,"output_tokens":2,"cache_write_input_tokens":21}),
            json!({"input_tokens":u64::MAX,"output_tokens":1}),
            json!({"input_tokens":9_007_199_254_740_991u64,"output_tokens":1}),
        ] {
            let mut record = fixture(p);
            record["payload"]["usage"] = usage;
            assert!(matches!(read(p, &record), Reading::Invalid));
        }
        let mut record = fixture(p);
        record["payload"].as_object_mut().unwrap().remove("usage");
        assert!(matches!(read(p, &record), Reading::Invalid));
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn rollout_must_not_be_a_second_link() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let original = dir.path().join("source");
        let alias = dir.path().join("alias");
        std::fs::write(&original, b"fixture")?;
        single_link(&original)?;
        std::fs::hard_link(&original, &alias)?;
        assert!(single_link(&alias).is_err());
        Ok(())
    }
}
