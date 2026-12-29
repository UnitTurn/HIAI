//! Read message metadata once for both windows. Only per-role counters
//! leave this module. No addresses, relationship lists or message IDs.
use super::{MAX_SAFE, Member};
use anyhow::{Result, ensure};
use rusqlite::{Connection, params_from_iter, types::Value as Sql};
use serde_json::{Value, json};
use std::collections::HashSet;

#[derive(Clone, Copy)]
pub(super) struct Span {
    pub from: i64,
    pub common: i64,
    pub to: i64,
}

impl Span {
    pub fn new(after: Option<i64>, to: i64, roster: &[Member]) -> Self {
        let bindings = roster
            .iter()
            .map(|m| m.bound)
            .filter(|t| (1..=to).contains(t));
        let from = after.unwrap_or_else(|| bindings.clone().min().unwrap_or(to));
        let common = from.max(bindings.max().unwrap_or(from));
        Self { from, common, to }
    }
}

#[derive(Default)]
struct Role {
    sent: u64,
    received: u64,
    requests_sent: u64,
    requests_received: u64,
    partners: HashSet<usize>,
}

pub(super) struct Communication {
    roles: Vec<Role>,
    messages: u64,
    lead: Option<usize>,
    lead_messages: u64,
}

impl Communication {
    fn new(members: &[Member]) -> Self {
        Self {
            roles: members.iter().map(|_| Role::default()).collect(),
            messages: 0,
            lead: members.iter().position(|m| m.role == "lead"),
            lead_messages: 0,
        }
    }

    fn add(&mut self, src: usize, dst: usize, n: u64, requests: u64) -> Result<()> {
        if n == 0 {
            return Ok(());
        }
        ensure!(
            src != dst
                && src < self.roles.len()
                && dst < self.roles.len()
                && requests <= n
                && n <= MAX_SAFE - self.messages,
            "无效的角色通信计数"
        );
        self.messages += n;
        if self.lead == Some(src) || self.lead == Some(dst) {
            self.lead_messages += n;
        }
        let from = &mut self.roles[src];
        from.sent += n;
        from.requests_sent += requests;
        from.partners.insert(dst);
        let to = &mut self.roles[dst];
        to.received += n;
        to.requests_received += requests;
        to.partners.insert(src);
        Ok(())
    }
}

/// The caller holds the read snapshot used to verify this roster. Traverse
/// only chains rooted inside *both* assignment boundaries. A reply can be
/// inside the selected period while its valid parent predates that period.
/// Sequence numbers increase strictly, and each message has a single parent.
pub(super) fn read(db: &Connection, members: &[Member], span: Span) -> Result<[Communication; 2]> {
    let mut result = [Communication::new(members), Communication::new(members)];
    let mut args: Vec<Sql> = Vec::with_capacity(members.len() * 4 + 5);
    for (index, member) in members.iter().enumerate() {
        ensure!(
            (1..=span.to).contains(&member.bound)
                && (0..=MAX_SAFE as i64).contains(&member.after_seq),
            "角色绑定边界无效"
        );
        args.extend([
            member.peer.to_string().into(),
            (index as i64).into(),
            member.after_seq.into(),
            member.bound.into(),
        ]);
    }
    if members.len() < 2 {
        return Ok(result);
    }
    let (kinds, ordinary) = if crate::intent::installed(db)? {
        (
            "LEFT JOIN hiai_message_kinds k ON k.message_id=m.id",
            "AND coalesce(k.silent,0)=0",
        )
    } else {
        ("", "")
    };
    let values = vec!["(?,?,?,?)"; members.len()].join(",");
    args.extend([span.to, span.to, span.common, span.common, span.from].map(Sql::from));
    // The sender/sequence and parent indexes limit the walk to the current
    // assignments. Project identities are parameters, never SQL text.
    let sql = format!(
        "WITH RECURSIVE
         visible(address,idx,cutoff,since) AS (VALUES {values}),
         chain(id,seq,created,sender,dest,src,dst,since,request) AS (
           SELECT m.id,m.seq,m.created,m.sender,m.dest,a.idx,b.idx,
                  max(a.since,b.since),m.route<>'silent' {ordinary}
           FROM visible a JOIN messages m ON m.sender=a.address AND m.seq>a.cutoff
             JOIN visible b ON m.dest=b.address AND m.seq>b.cutoff {kinds}
           WHERE m.parent IS NULL AND a.idx<>b.idx AND m.sender<>m.dest
             AND m.created BETWEEN max(a.since,b.since) AND ?
           UNION ALL
           SELECT r.id,r.seq,r.created,r.sender,r.dest,c.dst,c.src,c.since,0
           FROM chain c JOIN messages r ON r.parent=c.id AND r.seq>c.seq
           WHERE r.sender=c.dest AND r.dest=c.sender AND r.created BETWEEN c.since AND ?
         )
         SELECT src,dst,count(*),sum(request),
                count(*) FILTER(WHERE created>=?),
                count(*) FILTER(WHERE created>=? AND request)
         FROM chain WHERE created>=? GROUP BY src,dst"
    );
    let mut stmt = db.prepare(&sql)?;
    let mut pairs = stmt.query(params_from_iter(args))?;
    while let Some(row) = pairs.next()? {
        let src = usize::try_from(row.get::<_, i64>(0)?)?;
        let dst = usize::try_from(row.get::<_, i64>(1)?)?;
        let count = |i: usize| -> Result<u64> { Ok(u64::try_from(row.get::<_, i64>(i)?)?) };
        result[0].add(src, dst, count(2)?, count(3)?)?;
        result[1].add(src, dst, count(4)?, count(5)?)?;
    }
    Ok(result)
}

pub(super) fn window(
    from: i64,
    to: i64,
    metrics: &[Value],
    communication: Option<&Communication>,
) -> Value {
    let roles: Vec<_> = metrics.iter().enumerate().map(|(index, m)| {
        let c = communication.map(|v| &v.roles[index]);
        json!({
            "role":m["role"],"title":m["title"],"host":m["host"],"bound_ms":m["bound_ms"],
            "first_ms":m["first_ms"],"last_ms":m["last_ms"],"status":m["status"],
            "coverage":m["coverage"],"partial":c.is_none() || m["partial"] == true,
            "calls":m["calls"],"input_tokens":m["input_tokens"],"cached_tokens":m["cached_tokens"],
            "output_tokens":m["output_tokens"],"total_tokens":m["total_tokens"],
            "observed_turns":m["observed_turns"],"active_hours":m["active_hours"],
            "sent":c.map(|v| v.sent),"received":c.map(|v| v.received),
            "requests_sent":c.map(|v| v.requests_sent),"requests_received":c.map(|v| v.requests_received),
            "partners":c.map(|v| v.partners.len())
        })
    }).collect();
    let lead = communication.filter(|c| c.lead.is_some());
    json!({
        "from_ms":from,"to_ms":to,"roles":roles,
        "messages":communication.map(|c| c.messages),
        "lead_messages":lead.map(|c| c.lead_messages),
        "lateral_messages":lead.map(|c| c.messages - c.lead_messages),
        "partial":communication.is_none() || roles.iter().any(|role| role["partial"] == true)
    })
}
