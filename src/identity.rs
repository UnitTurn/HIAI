use anyhow::{Context, Result, bail, ensure};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::{env, fmt, path::Path, str::FromStr};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Host {
    Codex,
    Agy,
    AgyCli,
    Operator,
}

impl Host {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Agy => "agy",
            Self::AgyCli => "agy-cli",
            Self::Operator => "operator",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        <Self as ValueEnum>::from_str(s, false).map_err(|e| anyhow::anyhow!(e))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Peer {
    pub host: Host,
    pub id: Uuid,
}

impl Peer {
    pub fn new(host: Host, id: &str) -> Result<Self> {
        let id = Uuid::parse_str(id).context("会话 ID 必须是 UUID")?;
        ensure!(!id.is_nil(), "不接受空 UUID");
        Ok(Self { host, id })
    }
    pub fn slug(&self) -> String {
        format!("{}-{}", self.host.as_str(), self.id.simple())
    }

    pub fn antigravity(id: &str, transcript: Option<&str>) -> Result<Self> {
        let mut peer = Self::new(Host::Agy, id)?;
        let cli = transcript.is_some_and(|s| {
            s.replace('\\', "/")
                .to_lowercase()
                .contains("/antigravity-cli/")
        });
        if cli
            || (transcript.is_none_or(|s| {
                !s.replace('\\', "/")
                    .to_lowercase()
                    .contains("/antigravity/")
            }) && env::var_os("USERPROFILE").is_some_and(|home| {
                Path::new(&home)
                    .join(".gemini/antigravity-cli/conversations")
                    .join(format!("{}.db", peer.id))
                    .is_file()
            }))
        {
            peer.host = Host::AgyCli
        }
        Ok(peer)
    }
}

impl fmt::Display for Peer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.host.as_str(), self.id)
    }
}
impl FromStr for Peer {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        let (host, id) = s
            .split_once(':')
            .context("请使用 codex:<UUID> 或 agy:<UUID>")?;
        Peer::new(Host::parse(host)?, id)
    }
}

/// Keep both observed identities until the caller has determined whether this
/// is an ordinary command or verified desktop mailbox access.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Origin {
    None,
    Native(Peer),
    Mixed { agy: Peer },
}

pub(crate) fn origin() -> Result<Origin> {
    let codex = ["CODEX_THREAD_ID", "CODEX_SESSION_ID"]
        .iter()
        .filter_map(|n| env::var(n).ok())
        .find(|s| !s.trim().is_empty())
        .map(|id| Peer::new(Host::Codex, &id))
        .transpose()?;
    let agy = [
        "ANTIGRAVITY_CONVERSATION_ID",
        "AGY_CONVERSATION_ID",
        "ANTIGRAVITY_SESSION_ID",
        "ANTIGRAVITY_AGENT_ID",
        "GEMINI_CONVERSATION_ID",
    ]
    .iter()
    .filter_map(|n| env::var(n).ok())
    .find_map(|s| Peer::antigravity(&s, None).ok());
    Ok(match (codex, agy) {
        (Some(_), Some(agy)) => Origin::Mixed { agy },
        (Some(p), None) | (None, Some(p)) => Origin::Native(p),
        (None, None) => Origin::None,
    })
}

pub(crate) const MIXED: &str = "检测到两个宿主的环境，拒绝猜测身份。请在原会话中使用 HIAI 通知里的完整命令。双宿主下仅支持已核实的 AGY 桌面原会话收信、回复，或向同项目其他已绑定的桌面原会话角色执行 send @角色名 或 ask @角色名。";

/// Only the desktop's primary conversation variable can corroborate a mixed
/// environment. An agent ID, a CLI transcript or a fallback alias cannot.
pub(crate) fn primary_desktop(peer: Peer) -> bool {
    let agrees = |s: &str| Peer::new(Host::Agy, s).ok() == Some(peer);
    peer.host == Host::Agy
        && env::var("ANTIGRAVITY_CONVERSATION_ID").is_ok_and(|s| agrees(&s))
        && ["AGY_CONVERSATION_ID", "ANTIGRAVITY_PARENT_CONVERSATION_ID"]
            .iter()
            .all(|name| {
                env::var_os(name).is_none_or(|s| s.is_empty() || s.to_str().is_some_and(agrees))
            })
}

/// Registration, management and all other callers stay strict.
pub fn detect(override_peer: Option<Peer>) -> Result<Option<Peer>> {
    let detected = match origin()? {
        Origin::Mixed { .. } => bail!("{MIXED}"),
        Origin::Native(peer) => Some(peer),
        Origin::None => None,
    };
    if let (Some(native), Some(requested)) = (detected, override_peer) {
        ensure!(native == requested, "会话身份与宿主不符");
    }
    Ok(detected.or(override_peer))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_identity() {
        let id = Uuid::new_v4();
        let p = Peer::new(Host::Codex, &id.to_string()).unwrap();
        assert_eq!(p.to_string().parse::<Peer>().unwrap(), p);
        assert!(Peer::new(Host::Agy, "../../bad").is_err());
        assert!(
            "codex:00000000-0000-0000-0000-000000000000"
                .parse::<Peer>()
                .is_err()
        );
        assert_eq!(
            Peer::antigravity(
                &id.to_string(),
                Some(r"C:\.gemini\antigravity-cli\brain\foo")
            )
            .unwrap()
            .host,
            Host::AgyCli
        );
    }
}
