//! Named teammates and the team mailbox. Every thread has a short role name (`@backend`,
//! `@researcher`) next to its number; the lead is `@lead` and `@all` is everyone. Messages between
//! them are stored in the `mail` table and shown in the project chat, so coordination stays
//! transparent. Direct messages wake their recipient; broadcasts reach working teammates now and
//! idle ones at the start of their next turn.
use super::{coordinator, threads, State};
use crate::ipc::Event;
use crate::store::{Role, Thread, ThreadStatus};
use anyhow::{anyhow, bail, Result};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;

/// Names that always mean something else.
const RESERVED: &[&str] = &["lead", "all", "team", "everyone", "user", "you", "coordinator", "me"];

/// One mailbox message as shown to people and agents.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mail {
    pub id: i64,
    pub project_id: i64,
    /// canonical sender: `@lead`, `@user`, or `#N`
    pub from: String,
    /// canonical recipient: `@lead`, `@all`, or `#N`
    pub to: String,
    /// "#2 @api" / "@lead" / "you"
    pub from_label: String,
    pub to_label: String,
    pub body: String,
    pub created_at: i64,
}

/// Who sends a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sender {
    Lead,
    User,
    /// internal thread id
    Thread(i64),
}

/// Who a reference names.
#[derive(Debug, Clone)]
pub enum Target {
    Lead,
    All,
    Thread(Thread),
}

/// `"#3 @backend"` (or `"#3"` without a role).
pub fn label(t: &Thread) -> String {
    match &t.role {
        Some(r) => format!("#{} @{r}", t.number),
        None => format!("#{}", t.number),
    }
}

/// Clean a requested role name: lowercase letters, digits and dashes, at most 24 chars.
pub fn normalize_role(raw: &str) -> Option<String> {
    let s: String = raw
        .trim()
        .trim_start_matches('@')
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let s = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    let s: String = s.chars().take(24).collect::<String>().trim_end_matches('-').to_string();
    (!s.is_empty() && !RESERVED.contains(&s.as_str()) && !s.chars().all(|c| c.is_ascii_digit())).then_some(s)
}

/// A default role from a thread title: its first two meaningful words ("Fix login bug" → "fix-login").
pub fn default_role(title: &str) -> String {
    const SKIP: &[&str] = &["the", "a", "an", "and", "of", "to", "for", "in", "on", "with"];
    let words: Vec<String> = title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && !SKIP.contains(&w.to_lowercase().as_str()))
        .take(2)
        .map(str::to_lowercase)
        .collect();
    normalize_role(&words.join("-")).unwrap_or_else(|| "teammate".to_string())
}

/// `base`, or `base-2`, `base-3`, … so no other visible thread of the project has it.
pub fn unique_role(st: &State, project: i64, base: &str, exclude: Option<i64>) -> String {
    let taken: Vec<String> = st
        .db()
        .threads(project)
        .unwrap_or_default()
        .into_iter()
        .filter(|t| Some(t.id) != exclude)
        .filter_map(|t| t.role)
        .collect();
    if !taken.iter().any(|r| r == base) {
        return base.to_string();
    }
    (2..).map(|i| format!("{base}-{i}")).find(|c| !taken.contains(c)).unwrap_or_else(|| base.to_string())
}

/// Give thread `id` the role `raw` (made unique). Returns the role it got.
pub fn set_role(st: &State, id: i64, raw: &str) -> Result<String> {
    let t = st.db().thread(id).map_err(|_| anyhow!("no thread {id}"))?;
    let base = normalize_role(raw).ok_or_else(|| anyhow!("`{raw}` can't be a teammate name (use letters, digits, dashes)"))?;
    let role = unique_role(st, t.project_id, &base, Some(id));
    st.db().conn.execute("UPDATE threads SET role = ?1 WHERE id = ?2", params![role, id])?;
    threads::changed_pub(st, id);
    Ok(role)
}

/// Resolve `@lead`, `@all`, `#3`, `3`, `@backend`, or `backend` within the project.
pub fn resolve(st: &State, project: i64, raw: &str) -> Result<Target> {
    let r = raw.trim();
    if let Some((owner, num)) = crate::share::parse_peer_ref(r) {
        bail!("@{owner}#{num} is teammate {owner}'s read-only thread — you can read it, not message it");
    }
    let low = r.trim_start_matches('@').to_lowercase();
    match low.as_str() {
        "lead" | "coordinator" => return Ok(Target::Lead),
        "all" | "team" | "everyone" | "*" => return Ok(Target::All),
        _ => {}
    }
    if let Ok(n) = r.trim_start_matches('#').parse::<i64>() {
        return threads::get(st, project, n).map(Target::Thread);
    }
    let found = st.db().threads(project)?.into_iter().find(|t| t.role.as_deref() == Some(low.as_str()));
    match found {
        Some(t) => Ok(Target::Thread(t)),
        None => {
            let names: Vec<String> = st
                .db()
                .threads(project)?
                .iter()
                .filter_map(|t| t.role.as_ref().map(|r| format!("@{r}")))
                .collect();
            bail!(
                "no teammate named {r} (team: @lead{}{})",
                if names.is_empty() { "" } else { ", " },
                names.join(", ")
            )
        }
    }
}

/// The thread number a tool argument names (`3`, `"#3"`, `"@backend"`).
pub fn thread_number(st: &State, project: i64, v: &Value) -> Result<i64> {
    match v {
        Value::Number(n) => n.as_i64().ok_or_else(|| anyhow!("thread must be a whole number")),
        Value::String(s) => match resolve(st, project, s)? {
            Target::Thread(t) => Ok(t.number),
            Target::Lead => bail!("@lead is the lead, not a thread"),
            Target::All => bail!("@all is the whole team, not one thread"),
        },
        _ => bail!("missing thread (a number like 3, or a name like @backend)"),
    }
}

fn sender_parts(st: &State, from: Sender) -> Result<(String, String)> {
    Ok(match from {
        Sender::Lead => ("@lead".into(), "@lead".into()),
        Sender::User => ("@user".into(), "you".into()),
        Sender::Thread(id) => {
            let t = st.db().thread(id)?;
            (format!("#{}", t.number), label(&t))
        }
    })
}

fn row_to_mail(st: &State, project: i64, r: (i64, String, String, String, i64)) -> Mail {
    let (id, from, to, body, created_at) = r;
    let label_of = |canon: &str| -> String {
        match canon {
            "@lead" => "@lead".into(),
            "@all" => "@all".into(),
            "@user" => "you".into(),
            c => c
                .trim_start_matches('#')
                .parse::<i64>()
                .ok()
                .and_then(|n| st.db().thread_by_number(project, n).ok())
                .map(|t| label(&t))
                .unwrap_or_else(|| c.to_string()),
        }
    };
    Mail { id, project_id: project, from_label: label_of(&from), to_label: label_of(&to), from, to, body, created_at }
}

fn store(st: &State, project: i64, from: &str, to: &str, body: &str) -> Result<Mail> {
    let t = super::projects::now();
    let id = {
        let db = st.db();
        db.conn.execute(
            "INSERT INTO mail(project_id, from_ref, to_ref, body, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![project, from, to, body, t],
        )?;
        db.conn.last_insert_rowid()
    };
    let m = row_to_mail(st, project, (id, from.into(), to.into(), body.into(), t));
    let _ = st.bus.send(Event::Mail(m.clone()));
    Ok(m)
}

fn short(s: &str, n: usize) -> String {
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > n {
        format!("{}…", one.chars().take(n).collect::<String>())
    } else {
        one
    }
}

/// Send `body` from `from` to `to` (`@name`, `#N`, `@lead`, or `@all`).
pub async fn send(st: &Arc<State>, project: i64, from: Sender, to: &str, body: &str) -> Result<Value> {
    let body = body.trim();
    if body.is_empty() {
        bail!("the message is empty");
    }
    st.db().project(project).map_err(|_| anyhow!("no project {project}"))?;
    let target = resolve(st, project, to)?;
    let (from_canon, from_label) = sender_parts(st, from)?;
    if let Sender::Thread(src) = from {
        threads::consume_peer_hop(st, src)?;
    }
    match target {
        Target::Lead => {
            match from {
                Sender::Lead => bail!("the lead can't message itself"),
                Sender::User => {
                    coordinator::send(st, project, body)?;
                    store(st, project, &from_canon, "@lead", body)?;
                    return Ok(json!({ "sent": true, "to": "@lead" }));
                }
                Sender::Thread(_) => {}
            }
            let m = store(st, project, &from_canon, "@lead", body)?;
            if let Some(chat) =
                coordinator::post(st, project, None, Role::System, &format!("✉ {from_label} → @lead: {}", short(body, 240)))
            {
                coordinator::deliver_report(
                    st,
                    project,
                    chat.id,
                    format!(
                        "[Message from {from_label} via the team mailbox]\n{body}\n\n(Reply with send_message(\"{}\", …) if it needs an answer.)",
                        from_canon
                    ),
                );
            }
            Ok(json!({ "sent": true, "to": "@lead", "mail_id": m.id }))
        }
        Target::Thread(t) => {
            if from == Sender::Thread(t.id) {
                bail!("a thread can't message itself");
            }
            let m = store(st, project, &from_canon, &format!("#{}", t.number), body)?;
            coordinator::post(st, project, Some(t.id), Role::System, &format!("✉ {from_label} → {}: {}", label(&t), short(body, 240)));
            let text = match from {
                Sender::User => body.to_string(),
                _ => format!(
                    "✉ From {from_label}:\n{body}\n\n(Reply with send_message(\"{from_canon}\", …) if they asked something.)"
                ),
            };
            let role = if from == Sender::User { Role::User } else { Role::Coordinator };
            let d = threads::deliver_mail(st, project, t.id, text, role).await;
            Ok(json!({ "sent": true, "to": label(&t), "delivery": format!("{d:?}").to_lowercase(), "mail_id": m.id }))
        }
        Target::All => {
            let m = store(st, project, &from_canon, "@all", body)?;
            let chat =
                coordinator::post(st, project, None, Role::System, &format!("📣 {from_label} → @all: {}", short(body, 240)));
            let text = format!("📣 Broadcast from {from_label}:\n{body}");
            let mut now_count = 0;
            let mut later = 0;
            let members = st.db().threads(project)?;
            for t in members {
                if from == Sender::Thread(t.id) {
                    continue;
                }
                if t.status == ThreadStatus::Done && !threads::is_busy(st, t.id) {
                    // idle teammates read it at the start of their next turn (no tokens spent now)
                    threads::queue_mail(st, t.id, &text);
                    later += 1;
                } else {
                    threads::deliver_mail(st, project, t.id, text.clone(), Role::Coordinator).await;
                    now_count += 1;
                }
            }
            if let (Sender::Thread(_), Some(chat)) = (from, chat) {
                coordinator::deliver_report(st, project, chat.id, format!("[Broadcast from {from_label} to the team]\n{body}"));
            }
            Ok(json!({ "sent": true, "to": "@all", "delivered_now": now_count, "queued_for_idle": later, "mail_id": m.id }))
        }
    }
}

/// Recent mailbox messages that involve `who` (to them, to everyone, or from them); all of
/// them for the lead and the user.
pub fn mailbox(st: &State, project: i64, who: Sender, limit: usize) -> Result<Vec<Mail>> {
    let rows: Vec<(i64, String, String, String, i64)> = {
        let db = st.db();
        let mut stmt = db.conn.prepare(
            "SELECT id, from_ref, to_ref, body, created_at FROM mail WHERE project_id = ?1 ORDER BY id DESC LIMIT 500",
        )?;
        let r = stmt.query_map([project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;
        r.collect::<rusqlite::Result<_>>()?
    };
    let me = match who {
        Sender::Thread(id) => Some(format!("#{}", st.db().thread(id)?.number)),
        _ => None,
    };
    let mut out: Vec<Mail> = rows
        .into_iter()
        .filter(|(_, from, to, _, _)| match &me {
            None => true,
            Some(me) => to == me || from == me || to == "@all",
        })
        .take(limit)
        .map(|r| row_to_mail(st, project, r))
        .collect();
    out.reverse();
    Ok(out)
}

/// The team roster for prompts and tools: `@lead` plus every visible thread with its state.
pub fn roster(st: &State, project: i64) -> Vec<Value> {
    let mut v = vec![json!({ "name": "@lead", "what": "the project lead (coordinator)" })];
    let members = st.db().threads(project).unwrap_or_default();
    for t in members {
        v.push(json!({
            "name": t.role.as_ref().map(|r| format!("@{r}")),
            "thread": t.number,
            "title": t.title,
            "harness": t.harness,
            "status": t.status,
        }));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_are_clean_and_not_reserved() {
        assert_eq!(normalize_role("@Backend"), Some("backend".into()));
        assert_eq!(normalize_role("API team!"), Some("api-team".into()));
        assert_eq!(normalize_role("lead"), None);
        assert_eq!(normalize_role("@all"), None);
        assert_eq!(normalize_role("42"), None);
        assert_eq!(normalize_role("   "), None);
        assert_eq!(default_role("Fix the login bug on mobile"), "fix-login");
        assert_eq!(default_role("Research"), "research");
        assert_eq!(default_role("!!!"), "teammate");
    }
}
