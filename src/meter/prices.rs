//! Reference rates only. No subscription inference, conversion of credits
//! to currency, or mixing of units. All rates are per million tokens.
use super::{Host, Result, global, model_ok};
use anyhow::{Context, ensure};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
pub(super) enum Unit {
    #[serde(rename = "credits")]
    Credits,
    #[serde(rename = "USD")]
    Usd,
    #[serde(rename = "CNY")]
    Cny,
}
impl Unit {
    pub fn label(self) -> &'static str {
        match self {
            Self::Credits => "credits",
            Self::Usd => "USD",
            Self::Cny => "CNY",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rate {
    pub unit: Unit,
    pub input: f64,
    pub cached: f64,
    pub output: f64,
}
#[cfg(test)]
impl Rate {
    pub fn cost(self, input: u64, cached: u64, output: u64) -> f64 {
        (input as f64 * self.input + cached as f64 * self.cached + output as f64 * self.output)
            / 1_000_000.
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default = "enabled")]
    codex_standard: bool,
    #[serde(default)]
    rates: Vec<Entry>,
}
fn enabled() -> bool {
    true
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    host: Host,
    model: String,
    unit: Unit,
    input: f64,
    cached: f64,
    output: f64,
}
pub(super) struct Rates {
    codex_standard: bool,
    custom: BTreeMap<(String, String), Rate>,
}
impl Default for Rates {
    fn default() -> Self {
        Self {
            codex_standard: true,
            custom: BTreeMap::new(),
        }
    }
}
impl Rates {
    pub fn unpriced() -> Self {
        Self {
            codex_standard: false,
            custom: BTreeMap::new(),
        }
    }
    pub fn load() -> Result<Self> {
        let profile = global::Profile::discover()?;
        let file = profile.user_files().join("usage-rates.toml");
        global::check_existing(&file, false)?;
        if !file.try_exists()? {
            return Ok(Self::default());
        }
        let raw = global::small(&file, 128 * 1024).context("本机用量费率表无法读取或过大")?;
        Self::parse(&raw)
    }
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let config: Config = std::str::from_utf8(bytes)
            .ok()
            .and_then(|s| toml::from_str(s.trim_start_matches('\u{feff}')).ok())
            .context("usage-rates.toml 格式无效，请检查本机配置")?;
        let mut configured = Self {
            codex_standard: config.codex_standard,
            ..Default::default()
        };
        ensure!(config.rates.len() <= 512, "费率配置项目过多");
        for item in config.rates {
            ensure!(
                matches!(item.host, Host::Codex | Host::Agy)
                    && model_ok(&item.model)
                    && [item.input, item.cached, item.output]
                        .iter()
                        .all(|v| v.is_finite() && (0.0..=1_000_000_000.).contains(v)),
                "费率的宿主、模型或单价无效"
            );
            let key = (item.host.as_str().to_owned(), item.model);
            let rate = Rate {
                unit: item.unit,
                input: item.input,
                cached: item.cached,
                output: item.output,
            };
            ensure!(
                configured.custom.insert(key, rate).is_none(),
                "同一宿主和模型仅能配置一组费率"
            );
        }
        Ok(configured)
    }
    pub fn get(&self, host: Host, model: &str) -> Option<(Rate, &'static str)> {
        if host == Host::Codex && model == super::UNKNOWN_CODEX {
            return None;
        }
        if !self.custom.is_empty()
            && let Some(rate) = self
                .custom
                .get(&(host.as_str().to_owned(), model.to_owned()))
        {
            return Some((*rate, "local"));
        }
        if !(self.codex_standard && host == Host::Codex) {
            return None;
        }
        // https://learn.chatgpt.com/docs/pricing#token-rates
        // Standard-speed credit rate card, frozen 2026-12-29. No aliasing.
        let (input, cached, output) = match model {
            "gpt-6.3-astra" | "gpt-6.2-astra" => (200., 10., 1000.),
            "gpt-6-astra" => (250., 25., 1250.),
            "gpt-6.2-sol" | "gpt-6.1-sol" => (50., 2.5, 250.),
            "gpt-6.1-terra" => (25., 1.25, 125.),
            "gpt-6-sol" => (50., 5., 250.),
            "gpt-6-luna" => (2.5, 0.25, 12.5),
            "gpt-5.6-sol" => (125., 12.5, 750.),
            "gpt-5.6-terra" => (50., 5., 250.),
            "gpt-5.6-luna" => (5., 0.5, 30.),
            _ => return None,
        };
        Some((
            Rate {
                unit: Unit::Credits,
                input,
                cached,
                output,
            },
            "codex_standard",
        ))
    }
}
