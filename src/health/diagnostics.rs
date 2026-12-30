//! Explain the scanner's selection without changing it. Neither the query
//! nor the counters read message text, report data, role names or paths out
//! of the mailbox. A category is evidence for diagnostics only.
use super::*;

#[cfg(test)]
mod tests;

fn installed(db: &Store, name: &str) -> Result<bool> {
    Ok(db.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?)",
        [name],
        |r| r.get(0),
    )?)
}

fn empty() -> Value {
    json!({
        "total":0,"kind":{"ordinary":0,"task":0,"discussion":0,"coordination":0,"reply":0,"unknown":0},
        "routes":{},"binding":{"current":0,"historical":0,"unverified":0},
        "receipts":{"unread":0,"read":0,"replied":0}
    })
}

fn add(v: &mut Value, n: u64) {
    *v = json!(v.as_u64().unwrap_or(0) + n);
}

// Old or malformed health files must not become an unrestricted JSON
// channel in status. Rebuild the projection using only known field names.
pub(super) fn sanitize(input: &Value) -> Option<Value> {
    if input.as_object()?.len() != 2 {
        return None;
    }
    let mut result = json!({});
    for name in ["backlog", "delivery"] {
        let raw = input.get(name)?.as_object()?;
        let mut clean = empty();
        if raw.len() != clean.as_object()?.len() {
            return None;
        }
        let total = raw.get("total")?.as_u64()?;
        if total > i64::MAX as u64 {
            return None;
        }
        clean["total"] = json!(total);
        for field in ["kind", "binding", "receipts", "routes"] {
            let group = raw.get(field)?.as_object()?;
            let out = clean[field].as_object_mut()?;
            if field != "routes" && out.len() != group.len() {
                return None;
            }
            let mut sum = 0u64;
            for (key, value) in group {
                let n = value.as_u64()?;
                sum = sum.checked_add(n)?;
                if field == "routes" {
                    let code = status::code(key);
                    if key != code {
                        return None;
                    }
                    out.insert(code.to_owned(), json!(n));
                } else {
                    *out.get_mut(key)? = json!(n);
                }
            }
            if sum != total {
                return None;
            }
        }
        result[name] = clean;
    }
    Some(result)
}

pub(super) fn breakdown(db: &Store, backlog: &[i64], delivery: &[i64]) -> Result<Value> {
    let mut view = json!({"backlog":empty(),"delivery":empty()});
    if backlog.is_empty() && delivery.is_empty() {
        return Ok(view);
    }
    let _snapshot = db
        .conn
        .is_autocommit()
        .then(|| db.conn.unchecked_transaction())
        .transpose()?;
    // Join optional tables only when the old mailbox actually has them.
    // Never migrate, manufacture a notice from its key, or infer a read.
    let notices = if installed(db, "hiai_task_notices")? {
        "SELECT message_id,dest,phase,binding,grant_id,role FROM hiai_task_notices"
    } else {
        "SELECT NULL message_id,NULL dest,NULL phase,NULL binding,NULL grant_id,NULL role WHERE 0"
    };
    let kinds = if crate::intent::installed(&db.conn)? {
        "SELECT message_id,recipient_role,kind FROM hiai_message_kinds"
    } else {
        "SELECT NULL message_id,NULL recipient_role,NULL kind WHERE 0"
    };
    let pins = if native_roles::installed(&db.conn)? {
        "SELECT address,role,token,after_seq FROM hiai_native_roles"
    } else {
        "SELECT NULL address,NULL role,NULL token,NULL after_seq WHERE 0"
    };
    let stamps = if installed(db, "hiai_direct_targets")? {
        "SELECT message_id,recipient,binding,grant_id FROM hiai_direct_targets"
    } else {
        "SELECT NULL message_id,NULL recipient,NULL binding,NULL grant_id WHERE 0"
    };
    let grant = Profile::discover()
        .ok()
        .and_then(|p| p.registered_id(&db.root));
    // The only substitutions above are fixed SQL fragments. Bind sequence
    // sets as arrays and follow the indexed mailbox keys, not the whole log.
    let sql=format!("WITH requested(bucket,seq) AS (
            SELECT 0,value FROM json_each(?1) UNION SELECT 1,value FROM json_each(?2)
        ), notices AS ({notices}),kinds AS ({kinds}),pins AS ({pins}),stamps AS ({stamps})
        SELECT q.bucket, m.route,
           CASE
            WHEN n.message_id IS NOT NULL THEN CASE
             WHEN n.dest IS NOT m.dest THEN 'unknown'
             WHEN n.phase GLOB 'coord_*' AND m.request_key='hiai-coord-'||m.id THEN 'coordination'
             WHEN n.phase GLOB 'discuss_*' AND m.request_key='hiai-discuss-'||m.id THEN 'discussion'
             WHEN n.phase IN ('pending','done','stale') AND m.request_key='hiai-task-'||m.id THEN 'task'
             ELSE 'unknown' END
            WHEN m.parent IS NOT NULL THEN CASE WHEN EXISTS(
              SELECT 1 FROM messages original WHERE original.id=m.parent
                AND original.sender=m.dest AND original.dest=m.sender
              ) THEN 'reply' ELSE 'unknown' END
            ELSE 'ordinary' END AS category,
           CASE
            WHEN p.address IS NULL OR m.seq<=p.after_seq THEN 'historical'
            WHEN k.recipient_role IS NOT NULL AND k.recipient_role<>p.role THEN 'historical'
            WHEN d.message_id IS NOT NULL AND (d.recipient IS NOT p.role OR d.binding IS NOT p.token
              OR d.grant_id IS NOT ?3) THEN 'historical'
            WHEN n.message_id IS NOT NULL AND (n.dest IS NOT m.dest OR n.role IS NOT p.role
              OR n.binding IS NOT p.token OR n.grant_id IS NOT ?3) THEN 'historical'
            WHEN ?3 IS NOT NULL AND k.recipient_role=p.role AND length(p.token)=36
              AND (d.message_id IS NOT NULL OR n.message_id IS NOT NULL) THEN 'current'
            ELSE 'unverified' END AS ownership,
           CASE WHEN a.id IS NOT NULL AND a.sender=m.dest AND a.dest=m.sender THEN 'replied'
            WHEN m.read_at IS NOT NULL THEN 'read' ELSE 'unread' END AS receipt,
           count(*)
        FROM requested q JOIN messages m ON m.seq=q.seq
        LEFT JOIN notices n ON n.message_id=m.id
        LEFT JOIN kinds k ON k.message_id=m.id
        LEFT JOIN pins p ON p.address=m.dest
        LEFT JOIN stamps d ON d.message_id=m.id
        LEFT JOIN messages a ON a.parent=m.id
        GROUP BY 1,2,3,4,5");
    let mut stmt = db.conn.prepare(&sql)?;
    let mut rows = stmt.query(params![
        serde_json::to_string(backlog)?,
        serde_json::to_string(delivery)?,
        grant
    ])?;
    while let Some(row) = rows.next()? {
        let bucket = if row.get::<_, i64>(0)? == 0 {
            "backlog"
        } else {
            "delivery"
        };
        let item = &mut view[bucket];
        let n = u64::try_from(row.get::<_, i64>(5)?)?;
        let route = row.get::<_, String>(1)?;
        add(&mut item["total"], n);
        add(&mut item["routes"][status::code(&route)], n);
        for (idx, field) in [(2, "kind"), (3, "binding"), (4, "receipts")] {
            let label = row.get::<_, String>(idx)?;
            add(&mut item[field][label], n);
        }
    }
    Ok(view)
}
