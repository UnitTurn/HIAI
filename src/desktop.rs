use crate::{
    agy,
    identity::{Host, Peer},
    meter, process,
    store::{self, Entry, Outcome, Project, Store},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use uuid::Uuid;

pub fn bind(db: &Store, p: &Project, alias: &str, host: Host, id: Option<Uuid>) -> Result<Value> {
    let name = store::label(alias)?;
    let peer = match id {
        Some(v) => Peer::new(host, v)?,
        None => host.current()?,
    };
    let source = meter::path(p, peer).context("未核实桌面原会话，保持原绑定")?;
    let fid = crate::routing::unique_file(&source)?;
    let pos = i64::try_from(source.metadata()?.len())?;
    let n=db.conn.execute("INSERT INTO contacts(project,name,host,thread,bound,position,source) VALUES(?,?,?,?,?,?,?) ON CONFLICT DO NOTHING",
        params![p.id,name,host.as_str(),peer.id.to_string(),store::now(),pos,fid])?;
    ensure!(
        n == 1 || db.contact(p, name).ok() == Some(peer),
        "桌面地址或会话已绑定，原登记未修改"
    );
    if n == 1 {
        db.changed();
    }
    Ok(json!({"project":p.name,"name":name,"host":host,"id":peer.id,"created":n==1}))
}

fn origin(db: &Store, from: Option<Host>) -> Result<String> {
    let mut found = vec![];
    for host in [Host::Codex, Host::Agy] {
        if from.is_some_and(|h| h != host) {
            continue;
        }
        let Ok(p) = host.current() else { continue };
        if let Some(who)=db.conn.query_row("SELECT p.name||'/@'||c.name FROM contacts c JOIN projects p ON p.id=c.project WHERE host=? AND thread=?",
            params![host.as_str(),p.id.to_string()],|r|r.get::<_,String>(0)).optional()?{found.push(who)}
    }
    ensure!(
        from.is_none() || found.len() == 1,
        "指定宿主的当前会话没有绑定"
    );
    ensure!(
        found.len() <= 1,
        "两个宿主均已绑定，请用 --from codex 或 --from agy 指明当前会话"
    );
    Ok(found.pop().unwrap_or_else(|| "本机".into()))
}
pub fn send(
    db: &Store,
    scope: Option<&str>,
    to: &str,
    body: &str,
    from: Option<Host>,
    key: Option<Uuid>,
) -> Result<Value> {
    send_as(db, scope, to, body, &origin(db, from)?, key)
}
pub fn send_as(
    db: &Store,
    scope: Option<&str>,
    to: &str,
    body: &str,
    origin: &str,
    key: Option<Uuid>,
) -> Result<Value> {
    let (p, name) = if let Some((target, name)) = to.split_once('/') {
        (db.resolve(Some(store::label(target)?))?, name)
    } else {
        (db.resolve(scope)?, to)
    };
    let name = store::label(name)?;
    let peer = db.contact(&p, name)?;
    let e = Entry {
        id: key.unwrap_or_else(Uuid::new_v4),
        project: &p,
        host: peer.host,
        kind: "send",
        body,
        peer: name,
        origin,
        target: &peer.id.to_string(),
        model: None,
        cargo_cache: false,
    };
    let msg = format!("[HIAI · {origin} → {}/@{name} · {}]\n{body}", p.name, e.id);
    ensure!(
        msg.encode_utf16().count() < 12000,
        "整条桌面消息应短于 12000 个 UTF-16 字符，不拆分投递"
    );
    if let Some(old) = db.begin(&e)? {
        return Ok(old);
    }
    let out = match command(peer, &msg) {
        Err(e) => Outcome::failure(e),
        Ok(cmd) => match process::invoke(cmd, &[], 30).and_then(|o| {
            ensure!(
                o.status.success(),
                "桌面接口退出码 {}，请在原会话核实",
                o.status
            );
            receipt(peer, &o.stdout)
        }) {
            Ok(msg) => Outcome {
                result: msg,
                ..Default::default()
            },
            Err(e) => Outcome {
                uncertain: true,
                ..Outcome::failure(e)
            },
        },
    };
    db.finish(&e, &out)
}
fn command(to: Peer, msg: &str) -> Result<std::process::Command> {
    match to.host {
        Host::Agy => agy::command(to, msg),
        Host::Codex => {
            let mut cmd = process::cli(to.host)?;
            cmd.args(["queue", "--thread", &to.id.to_string(), "--message", msg]);
            Ok(cmd)
        }
    }
}
fn receipt(to: Peer, b: &[u8]) -> Result<String> {
    match to.host {
        Host::Codex => {
            let id = std::str::from_utf8(b)?
                .trim()
                .strip_prefix("Queued message ")
                .and_then(|s| s.strip_suffix(&format!(" for thread {}.", to.id)))
                .and_then(|s| s.parse::<Uuid>().ok())
                .filter(|s| !s.is_nil())
                .context("Codex 未返回与收件线程匹配的入队凭据")?;
            Ok(format!("Codex 已入队 · {id}，忙时等待下一轮，未确认已读"))
        }
        Host::Agy => {
            ensure!(
                agy::send_confirmed(b, to),
                "AGY 未返回与收件会话匹配的接收凭据"
            );
            Ok("AGY 桌面已接收，未确认已读".to_owned())
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_matching_receipt_counts() {
        let id = Uuid::new_v4();
        let mut p = Peer {
            host: Host::Codex,
            id,
        };
        let ack = format!("Queued message {} for thread {id}.", Uuid::new_v4());
        assert!(receipt(p, ack.as_bytes()).is_ok());
        assert!(receipt(p, b"done").is_err());
        assert!(
            receipt(
                Peer {
                    id: Uuid::new_v4(),
                    ..p
                },
                ack.as_bytes()
            )
            .is_err()
        );
        p.host = Host::Agy;
        let ack = json!({"response":{"sendMessage":{"recipientId":id,"accepted":true}}});
        assert!(receipt(p, ack.to_string().as_bytes()).is_ok());
        assert!(
            receipt(
                Peer {
                    id: Uuid::new_v4(),
                    ..p
                },
                ack.to_string().as_bytes()
            )
            .is_err()
        );
        assert!(
            receipt(
                p,
                serde_json::to_string(
                    &json!({"response":{"sendMessage":{"recipientId":id,"success":false}}})
                )
                .unwrap()
                .as_bytes()
            )
            .is_err()
        );
    }
}
