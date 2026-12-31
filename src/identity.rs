use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Host {
    Codex,
    Agy,
}
impl Host {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Agy => "agy",
        }
    }
    pub fn parse(s: &str) -> Result<Self> {
        <Self as ValueEnum>::from_str(s, false).map_err(anyhow::Error::msg)
    }
    pub fn current(self) -> Result<Peer> {
        let var = match self {
            Self::Codex => "CODEX_THREAD_ID",
            Self::Agy => "ANTIGRAVITY_CONVERSATION_ID",
        };
        let raw = std::env::var(var).with_context(|| {
            format!("当前环境没有 {var}，请从对应桌面会话运行，或显式填写目标会话 UUID")
        })?;
        Peer::new(self, raw.parse()?)
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Peer {
    pub host: Host,
    pub id: Uuid,
}
impl Peer {
    pub fn new(host: Host, id: Uuid) -> Result<Self> {
        ensure!(!id.is_nil(), "会话 ID 不能为空");
        Ok(Self { host, id })
    }
}
