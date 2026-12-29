//! Desktop role, model and time are separate views of one stream.
//! Only measured rows and independently priced subsets are ever added.
use super::{
    Host, MAX_SAFE, Member, Result,
    ledger::{Loaded, Row},
    prices::{Rates, Unit},
};
use anyhow::ensure;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;

#[derive(Default)]
struct Total {
    records: u64,
    input: u64,
    cached: u64,
    output: u64,
    total: u64,
    reasoning: u64,
    reported_cache: u64,
    reported_reasoning: u64,
    reported_input: u64,
    reported_total: u64,
    priced: u64,
    partial: bool,
    available: bool,
    costs: BTreeMap<Unit, [f64; 3]>,
}

fn add(n: &mut u64, value: u64) -> Result<()> {
    ensure!(
        value <= MAX_SAFE && *n <= MAX_SAFE - value,
        "计量结果超出可表示范围"
    );
    *n += value;
    Ok(())
}

impl Total {
    fn record(&mut self, host: Host, event: &Row, rates: &Rates) -> Result<()> {
        self.available = true;
        add(&mut self.records, 1)?;
        // A Codex hit is already inside input_tokens. In the AGY planner
        // log cache_read_tokens is its own counter and can exceed input.
        let fresh = if host == Host::Codex {
            event.cached.and_then(|c| event.input.checked_sub(c))
        } else {
            Some(event.input)
        };
        let all_in = if host == Host::Codex {
            Some(event.input)
        } else {
            event.cached.and_then(|c| event.input.checked_add(c))
        };
        if let Some(v) = fresh {
            add(&mut self.input, v)?;
            self.reported_input += 1
        }
        if let Some(v) = event.cached {
            add(&mut self.cached, v)?;
            self.reported_cache += 1
        }
        add(&mut self.output, event.output)?;
        if let Some(v) = event.reasoning {
            add(&mut self.reasoning, v)?;
            self.reported_reasoning += 1
        }
        if let Some(v) = all_in {
            add(&mut self.total, v)?;
            add(&mut self.total, event.output)?;
            self.reported_total += 1;
        }
        if let (Some(i), Some(c), Some((rate, _))) =
            (fresh, event.cached, rates.get(host, &event.model))
        {
            let amounts = self.costs.entry(rate.unit).or_default();
            amounts[0] += i as f64 * rate.input;
            amounts[1] += c as f64 * rate.cached;
            amounts[2] += event.output as f64 * rate.output;
            self.priced += 1;
        }
        Ok(())
    }
    fn value(&self) -> Value {
        let measured = |n: u64, coverage: u64| {
            (self.available && (coverage > 0 || (self.records == 0 && !self.partial))).then_some(n)
        };
        let costs = self
            .costs
            .iter()
            .map(|(unit, [input, cache, output])| {
                json!({
                    "unit":unit.label(),"amount":(input+cache+output)/1_000_000.,
                    "input_amount":input/1_000_000.,"cached_amount":cache/1_000_000.,
                    "output_amount":output/1_000_000.
                })
            })
            .collect::<Vec<_>>();
        let cache_share = if self.reported_cache == self.records && self.input + self.cached > 0 {
            Some(self.cached as f64 / (self.input + self.cached) as f64)
        } else {
            None
        };
        json!({
            "calls":measured(self.records,self.records),
            "input_tokens":measured(self.input,self.reported_input),
            "output_tokens":measured(self.output,self.records),
            "cached_tokens":measured(self.cached,self.reported_cache),
            "total_tokens":measured(self.total,self.reported_total),
            "reasoning_tokens":measured(self.reasoning,self.reported_reasoning),
            "cache_share":cache_share,
            "reported_total":self.reported_total,"reported_reasoning":self.reported_reasoning,
            "priced_calls":self.priced, "costs":costs,
            "partial":self.partial || self.reported_cache<self.records
        })
    }
}

pub(super) struct Report<'a> {
    pub after: i64,
    clock: i64,
    hours: Option<u64>,
    rates: &'a Rates,
    width: i64,
    totals: Total,
    roles: Vec<Value>,
    models: BTreeMap<(&'static str, String), Total>,
    trend: BTreeMap<i64, Total>,
}
impl<'a> Report<'a> {
    pub fn new(at: i64, hours: Option<u64>, rates: &'a Rates) -> Self {
        let after = hours.map_or(0, |n| at.saturating_sub(n as i64 * HOUR));
        let width = match hours {
            Some(1..=48) => HOUR,
            Some(49..=168) => HOUR * 6,
            Some(169..=1440) | None => DAY,
            _ => 7 * DAY,
        };
        Self {
            clock: at,
            after,
            hours,
            rates,
            width,
            totals: Total::default(),
            roles: Vec::new(),
            models: BTreeMap::new(),
            trend: BTreeMap::new(),
        }
    }
    pub fn member(&mut self, m: &Member, loaded: Option<Loaded>) -> Result<()> {
        let mut counts = Total::default();
        let mut turns = HashSet::new();
        let mut since = None;
        let mut last = None;
        let status = if let Some(data) = loaded {
            counts.available = data.has_evidence || !data.rows.is_empty();
            self.totals.available |= counts.available;
            counts.partial = data.partial;
            self.totals.partial |= data.partial || !counts.available;
            for r in &data.rows {
                if r.at < self.after.max(m.bound) || r.at > self.clock {
                    continue;
                }
                counts.record(m.peer.host, r, self.rates)?;
                self.totals.record(m.peer.host, r, self.rates)?;
                let group = self
                    .models
                    .entry((m.peer.host.as_str(), r.model.clone()))
                    .or_default();
                group.record(m.peer.host, r, self.rates)?;
                group.partial |= data.partial;
                let bucket = r.at.div_euclid(self.width) * self.width;
                self.trend
                    .entry(bucket)
                    .or_default()
                    .record(m.peer.host, r, self.rates)?;
                if let Some(t) = &r.turn {
                    turns.insert(t.clone());
                }
                since = Some(r.at.min(since.unwrap_or(r.at)));
                last = Some(r.at.max(last.unwrap_or(r.at)));
            }
            if data.partial || counts.reported_cache < counts.records {
                "partial"
            } else if counts.records == 0 {
                "empty"
            } else {
                "ok"
            }
        } else {
            self.totals.partial = true;
            counts.partial = true;
            "unavailable"
        };
        let mut row = counts.value();
        row["role"] = json!(m.role);
        row["title"] = json!(m.title);
        row["host"] = json!(m.peer.host.as_str());
        row["status"] = json!(status);
        row["first_ms"] = json!(since);
        row["last_ms"] = json!(last);
        row["observed_turns"] = json!((!turns.is_empty()).then_some(turns.len()));
        self.roles.push(row);
        Ok(())
    }
    pub fn finish(self) -> Result<Value> {
        let mut models = Vec::with_capacity(self.models.len());
        for ((host, model), stats) in self.models {
            let mut info = stats.value();
            info["host"] = json!(host);
            info["model"] = json!(model);
            if let Some((rate, source)) = self.rates.get(Host::parse(host)?, &model) {
                info["rate"] = json!({"source":source,"per_tokens":1000000,"unit":rate.unit.label(),
                    "input":rate.input,"cached":rate.cached,"output":rate.output});
            }
            models.push(info);
        }
        let mut trend = Vec::new();
        let first = self.trend.keys().next().copied();
        if let Some(start) = self
            .hours
            .map(|_| self.after.div_euclid(self.width) * self.width)
            .or(first)
        {
            let mut ms = start;
            while ms <= self.clock {
                let mut value = match self.trend.get(&ms) {
                    Some(known) => known.value(),
                    None => Total {
                        available: self.totals.available,
                        partial: self.totals.partial,
                        ..Default::default()
                    }
                    .value(),
                };
                value["start_ms"] = json!(ms);
                if self.totals.partial {
                    value["partial"] = json!(true)
                }
                trend.push(value);
                ms += self.width;
            }
        }
        Ok(
            json!({"version":1,"as_of_ms":self.clock,"hours":self.hours,"bucket_ms":self.width,
            "roles":self.roles,"totals":self.totals.value(),"models":models,"trend":trend,
            "pricing_basis":"reference","standard_rates_date":"2026-12-29"}),
        )
    }
}
