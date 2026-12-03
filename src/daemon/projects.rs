//! Projects: creation and the Home list.
use crate::config::Config;
use crate::ipc::ProjectSummary;
use crate::store::{Role, Store, ThreadStatus};
use anyhow::{bail, Result};
use rusqlite::params;
use std::path::Path;

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Provisional name until the coordinator renames the project (M3):
/// the first four words of the message, lowercased, joined with `-`.
pub fn provisional_name(message: &str) -> String {
    let words: Vec<String> = message
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .take(4)
        .map(|w| w.to_lowercase())
        .collect();
    if words.is_empty() {
        "untitled".into()
    } else {
        words.join("-")
    }
}

const SUMMARY_SQL: &str = "
SELECT p.id, p.name, p.folder, p.last_active_at, p.finish_policy,
  (SELECT count(*) FROM threads t WHERE t.project_id = p.id AND t.status = ?1),
  (SELECT count(*) FROM threads t WHERE t.project_id = p.id AND t.status = ?2),
  (SELECT count(*) FROM messages m WHERE m.project_id = p.id AND m.scope = 'chat' AND m.role = 'thread'
     AND m.id > p.seen_message_id)
FROM projects p";

fn row_to_summary(r: &rusqlite::Row) -> rusqlite::Result<ProjectSummary> {
    Ok(ProjectSummary {
        id: r.get(0)?,
        name: r.get(1)?,
        folder: r.get::<_, String>(2)?.into(),
        last_active_at: r.get(3)?,
        finish_policy: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or(crate::config::FinishPolicy::Manual),
        working: r.get(5)?,
        needs_you: r.get(6)?,
        new_results: r.get(7)?,
    })
}

fn status_args() -> [&'static str; 2] {
    [ThreadStatus::Working.as_str(), ThreadStatus::NeedsYou.as_str()]
}

/// Most recently active first.
pub fn list(store: &Store) -> Result<Vec<ProjectSummary>> {
    let sql = format!("{SUMMARY_SQL} ORDER BY p.last_active_at DESC, p.id DESC");
    let mut st = store.conn.prepare(&sql)?;
    let rows = st.query_map(status_args(), row_to_summary)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn get(store: &Store, id: i64) -> Result<ProjectSummary> {
    let sql = format!("{SUMMARY_SQL} WHERE p.id = ?3");
    let [w, n] = status_args();
    Ok(store.conn.query_row(&sql, params![w, n, id], row_to_summary)?)
}

pub fn create(
    store: &Store,
    config: &Config,
    folder: &Path,
    first_message: &str,
    coordinator: Option<&str>,
    coordinator_model: Option<&str>,
    coordinator_effort: Option<&str>,
) -> Result<ProjectSummary> {
    let first_message = first_message.trim();
    if first_message.is_empty() {
        bail!("the first message is empty");
    }
    if !folder.is_absolute() || !folder.is_dir() {
        bail!("not a folder: {}", folder.display());
    }
    let Some(folder_str) = folder.to_str() else {
        bail!("folder path is not valid UTF-8: {}", folder.display());
    };
    let d = &config.defaults;
    let coord = match coordinator.map(str::trim).filter(|c| !c.is_empty()) {
        Some(id) => {
            if config.harness(id).is_some_and(|h| h.coordinator) {
                id.to_string()
            } else {
                bail!("{id} can't be a coordinator");
            }
        }
        None => config.resolve_default(&d.coordinator).to_string(),
    };
    let coord_model = coordinator_model.map(str::trim).filter(|m| !m.is_empty());
    let coord_effort = coordinator_effort.map(str::trim).filter(|e| !e.is_empty());
    let finish = serde_json::to_string(&d.finish_policy)?;
    let permission = serde_json::to_value(d.permission_policy)?.as_str().unwrap_or("auto").to_string();
    let t = now();
    let tx = store.conn.unchecked_transaction()?;
    tx.execute(
        "INSERT INTO projects(name, folder, coordinator, coordinator_model, coordinator_effort, finish_policy, permission_policy, created_at, last_active_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
        params![provisional_name(first_message), folder_str, coord, coord_model, coord_effort, finish, permission, t],
    )?;
    let id = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO messages(project_id, thread_id, role, body, created_at) VALUES (?1, NULL, ?2, ?3, ?4)",
        params![id, Role::User.as_str(), first_message, t],
    )?;
    tx.commit()?;
    get(store, id)
}

#[cfg(test)]
mod tests {
    use super::provisional_name;

    #[test]
    fn names() {
        assert_eq!(provisional_name("plan a birthday party"), "plan-a-birthday-party");
        assert_eq!(provisional_name("  Fix the FLAKY login tests, please!"), "fix-the-flaky-login");
        assert_eq!(provisional_name("¿Qué tal? café"), "qué-tal-café");
        assert_eq!(provisional_name("!!! ..."), "untitled");
    }
}

/// Change what happens to a project's thread changes when the threads are done.
pub fn set_finish_policy(store: &Store, id: i64, policy: &crate::config::FinishPolicy) -> Result<()> {
    let n = store.conn.execute(
        "UPDATE projects SET finish_policy = ?1 WHERE id = ?2",
        rusqlite::params![serde_json::to_string(policy)?, id],
    )?;
    if n == 0 {
        anyhow::bail!("no project {id}");
    }
    Ok(())
}

/// A project's finish policy (manual when unreadable).
pub fn finish_policy(store: &Store, id: i64) -> crate::config::FinishPolicy {
    store
        .conn
        .query_row("SELECT finish_policy FROM projects WHERE id = ?1", [id], |r| r.get::<_, String>(0))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(crate::config::FinishPolicy::Manual)
}

/// The user opened the project: everything in its chat so far counts as seen.
pub fn mark_seen(store: &Store, id: i64) -> Result<()> {
    store.conn.execute(
        "UPDATE projects SET seen_message_id = coalesce((SELECT max(id) FROM messages WHERE project_id = ?1), 0) WHERE id = ?1",
        [id],
    )?;
    Ok(())
}

/// A project's permission policy (auto when unreadable).
pub fn permission_policy(store: &Store, id: i64) -> crate::config::PermissionPolicy {
    store
        .conn
        .query_row("SELECT permission_policy FROM projects WHERE id = ?1", [id], |r| r.get::<_, String>(0))
        .ok()
        .filter(|s| s.trim_matches('"') == "ask")
        .map_or(crate::config::PermissionPolicy::Auto, |_| crate::config::PermissionPolicy::Ask)
}

/// Change whether a project's threads ask before acting ("ask") or not ("auto").
pub fn set_permission_policy(store: &Store, id: i64, policy: crate::config::PermissionPolicy) -> Result<()> {
    let n = store.conn.execute(
        "UPDATE projects SET permission_policy = ?1 WHERE id = ?2",
        rusqlite::params![if policy == crate::config::PermissionPolicy::Ask { "ask" } else { "auto" }, id],
    )?;
    if n == 0 {
        anyhow::bail!("no project {id}");
    }
    Ok(())
}
