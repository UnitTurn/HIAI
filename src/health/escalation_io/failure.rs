//! Only these codes can reach the health report. Never classify by matching
//! text: an OS error, input path or corrupt row can contain arbitrary data.
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reason {
    Busy,
    Invalid,
    Conflict,
    Unavailable,
    Unknown,
}

impl Reason {
    fn code(self) -> &'static str {
        match self {
            Self::Busy => "local_busy",
            Self::Invalid => "target_invalid",
            Self::Conflict => "ticket_conflict",
            Self::Unavailable => "local_unavailable",
            Self::Unknown => "outcome_unknown",
        }
    }

    // Keep the underlying cause for local classification, never in a
    // serializable error chain, debug string, or user-facing description.
    pub(super) fn wrap(self, error: anyhow::Error) -> anyhow::Error {
        let reason = if self == Self::Unknown {
            Self::Unknown
        } else {
            classify(&error).unwrap_or(self)
        };
        Failure {
            reason,
            _original: error,
        }
        .into()
    }
}

struct Failure {
    reason: Reason,
    _original: anyhow::Error,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.reason.code())
    }
}
impl fmt::Debug for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}
impl std::error::Error for Failure {}

fn classify(err: &anyhow::Error) -> Option<Reason> {
    if err.is::<crate::mailbox::EscalationCommitted>() {
        return Some(Reason::Unknown);
    }
    if let Some(f) = err.downcast_ref::<Failure>() {
        return Some(f.reason);
    }
    if crate::recovery::contended(err) {
        return Some(Reason::Busy);
    }
    if err.is::<std::io::Error>()
        || err.is::<rusqlite::Error>()
        || err.is::<serde_json::Error>()
        || err.is::<std::fs::TryLockError>()
    {
        return Some(Reason::Unavailable);
    }
    None
}

pub(in crate::health) fn cause(err: &anyhow::Error) -> &'static str {
    classify(err).unwrap_or(Reason::Unavailable).code()
}

// An explicit denial cancels a pending native retry. A transient inability
// to revalidate must leave it untouched and must not admit any host call.
pub(super) fn recheck<T>(check: anyhow::Result<T>) -> anyhow::Result<Option<T>> {
    match check {
        Ok(v) => Ok(Some(v)),
        Err(e) => match classify(&e) {
            // Preserve the recovery worker's existing lock backoff without
            // exposing the original error to the external dispatch path.
            Some(Reason::Busy) => {
                Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, e).into())
            }
            Some(Reason::Unavailable) => Err(e),
            _ => Ok(None),
        },
    }
}
