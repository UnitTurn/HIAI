use super::*;
use crate::{identity::Host, native_roles, team_registry};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Pin {
    pub role: String,
    pub address: String,
    pub binding: String,
    pub managed: bool,
}

impl Pin {
    pub fn operator(&self) -> bool {
        self.role == "operator"
    }
}

#[derive(PartialEq, Eq)]
struct Seat {
    pin: Pin,
    title: String,
    host: &'static str,
    eligible: bool,
}

#[derive(PartialEq, Eq)]
pub(super) struct Roster {
    pub operator: Pin,
    seats: Vec<Seat>,
}

impl Roster {
    pub fn load(db: &Store) -> Result<Self> {
        let (spec, revision) = team::require_active(db)?;
        let op = team::operator_id(db)?.context("缺少本项目操作员")?;
        let operator = Pin {
            role: "operator".into(),
            address: op.to_string(),
            binding: op.id.to_string(),
            managed: false,
        };
        let pins = native_roles::pins(&db.conn)?;
        let bindings = team_registry::bindings(&db.conn)?;
        let mut seats = Vec::new();
        for role in spec.members {
            let (peer, binding, managed, eligible) = if let Some(pin) =
                native_roles::matching(&pins, &role)
            {
                let eligible = matches!(pin.peer.host, Host::Codex|Host::Agy)
                    && pin.bound > 0 && pin.bound <= now()
                    && Uuid::parse_str(&pin.token).is_ok_and(|u| !u.is_nil())
                    && db.conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM peers WHERE address=? AND host=? AND source='hook')",
                        params![pin.peer.to_string(),pin.peer.host.as_str()], |r| r.get::<_,bool>(0)
                    )?
                    && native_roles::validate_bound(&db.root,&db.conn,&role,pin.peer).is_ok();
                (pin.peer, pin.token.clone(), false, eligible)
            } else {
                let assigned = bindings
                    .iter()
                    .find(|b| b.active && b.member == role)
                    .context("角色尚未正式发布")?;
                let peer = assigned.peer;
                let eligible = matches!(peer.host,Host::Codex|Host::AgyCli)
                    && assigned.verified_ms > 0
                    && Uuid::parse_str(&revision).is_ok_and(|u| !u.is_nil())
                    && db.conn.query_row("SELECT EXISTS(SELECT 1 FROM peers WHERE address=? AND host=? AND source='team'
                        AND lifecycle IN ('active','idle','present'))",
                        params![peer.to_string(),peer.host.as_str()],|r|r.get::<_,bool>(0))?;
                (peer, revision.clone(), true, eligible)
            };
            let pin = Pin {
                role: role.role,
                address: peer.to_string(),
                binding,
                managed,
            };
            seats.push(Seat {
                pin,
                title: role.title,
                host: peer.host.as_str(),
                eligible,
            });
        }
        Ok(Self { operator, seats })
    }

    pub fn actor(
        &self,
        db: &Store,
        actor: Option<Peer>,
        managed_revision: Option<&str>,
    ) -> Result<Pin> {
        let Some(peer) = actor else {
            ensure!(managed_revision.is_none(), "托管调用需要当前角色身份");
            return Ok(self.operator.clone());
        };
        let address = peer.to_string();
        let seat = self
            .seats
            .iter()
            .find(|s| s.pin.address == address && s.eligible)
            .context("当前会话没有可用的团队角色绑定")?;
        if let Some(rev) = managed_revision {
            ensure!(
                seat.pin.managed
                    && seat.pin.binding == rev
                    && team::checked(db, peer)?
                        .is_some_and(|(b, r)| b.member.role == seat.pin.role && r == rev),
                "托管角色或发布代次已变化"
            );
        } else {
            ensure!(!seat.pin.managed, "不能以原会话入口使用托管身份");
            ensure!(
                peer.host != Host::Agy || db.active_agy_hook(peer)?,
                "AGY 需要当前原会话的有效调用钩子"
            );
        }
        Ok(seat.pin.clone())
    }

    pub fn target(&self, v: &Value) -> Result<Pin> {
        let name = input::text(v, "to", 65, true)?
            .strip_prefix('@')
            .context("请用 @角色代号 指定目标")?;
        self.seats
            .iter()
            .find(|s| s.pin.role == name && s.eligible)
            .map(|s| s.pin.clone())
            .context("目标不是当前已发布且可行动的 @角色代号")
    }

    pub fn valid(&self, who: &Pin) -> bool {
        *who == self.operator || self.seats.iter().any(|s| s.eligible && s.pin == *who)
    }

    pub fn eligible(&self) -> impl Iterator<Item = &Pin> {
        self.seats.iter().filter(|s| s.eligible).map(|s| &s.pin)
    }

    pub fn members(&self) -> Vec<Value> {
        self.seats
            .iter()
            .map(|s| {
                json!({
                    "role":s.pin.role,"title":s.title,"host":s.host,
                    "mode":if s.pin.managed {"managed"} else {"native"}, "eligible":s.eligible
                })
            })
            .collect()
    }
}
