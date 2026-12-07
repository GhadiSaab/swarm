//! `swarmy mcp-shim --project <id> [--thread <tid>]`: a stdio MCP server spawned by a
//! coordinator or worker thread. Every tool call is relayed to the daemon over its Unix
//! socket as `Request::Tool` and the daemon's JSON answer is returned.
//!
//! Coordinators receive all 9 orchestration tools (`Shim`), including `diff_thread`.
//! Worker threads receive peer & check-in tools (`ThreadShim`: `list_threads`, `read_thread`,
//! `message_thread`, `ask_coordinator`) so threads can inspect/talk to peers and check in with
//! the coordinator when genuinely blocked.
use crate::ipc::Request;
use crate::protocol::{OpenPr, StartThread, ToolCall, UpdateTask};
use anyhow::{bail, Context, Result};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::{tool, tool_router, ServiceExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Clone)]
struct Shim {
    project: i64,
    from_thread: Option<i64>,
    socket: PathBuf,
}

#[derive(Clone)]
struct ThreadShim(Shim);

#[derive(Serialize, Deserialize, JsonSchema)]
struct AddTask {
    /// short task title
    title: String,
    /// brief with any goal details, starting file or issue pointers, non-obvious user
    /// constraints, and what done means
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    /// task numbers that must be done first, e.g. [1, 2]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    depends_on: Option<Vec<i64>>,
    /// thread to assign it to: number or @name (omit to leave it for any teammate to claim)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    assignee: Option<Value>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct TaskRef {
    /// task number (T<n>)
    task_id: i64,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct ClaimTask {
    /// a specific task number; omit to claim the next ready one
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task_id: Option<i64>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct CompleteTask {
    /// task number (T<n>)
    task_id: i64,
    /// one line: what was done
    result: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct SendMessage {
    /// "@lead", "@<name>", "#N", or "@all" to broadcast to the whole team
    to: String,
    text: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct ApprovePlan {
    /// the thread number (#N) or @name
    thread_id: Value,
    /// optional guidance for the implementation
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct RejectPlan {
    /// the thread number (#N) or @name
    thread_id: Value,
    /// what to change in the plan
    feedback: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct MessageThread {
    /// the thread number (#N), or its name (@backend)
    thread_id: Value,
    /// what to tell or ask the thread
    text: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct ReadThreadRef {
    /// the thread number (#N) for your own threads, or "@owner#N" for a teammate's read-only thread in a shared project
    thread_id: Value,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct ThreadRef {
    /// the thread number (#N), or its name (@backend)
    thread_id: Value,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct Memory {
    /// the full new project memory (replaces the old one); a few short lines
    text: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct Rename {
    /// a short human name, 2-4 words
    name: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct NeedsYou {
    /// the thread number (#N)
    thread_id: i64,
    /// the question the user has to answer
    question: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct ArchiveRef {
    /// the thread number (#N), or "done" to archive every finished thread, or "stale" to also
    /// archive threads that stopped on an error or were interrupted
    thread_id: Value,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct DeleteRef {
    /// the thread number (#N)
    thread_id: i64,
    /// also throw away changes that were never applied (only when the user said so)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    force: Option<bool>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct SwitchThread {
    /// the thread number (#N)
    thread_id: i64,
    /// agent id to move it to (omit to keep its agent and change only the model)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    harness: Option<String>,
    /// model id for that agent (omit for the agent's default)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    /// one line on why (shown to the user and the new agent), e.g. "stuck retrying 529s"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct AskCoordinator {
    /// concise question, ambiguity, or tradeoff needing confirmation from the coordinator
    question: String,
}

impl Shim {
    async fn call(&self, name: &str, args: Value) -> Result<String, String> {
        let call = ToolCall::from_wire(name, args).map_err(|e| format!("{e:#}"))?;
        self.call_typed(call).await
    }

    async fn call_typed(&self, call: ToolCall) -> Result<String, String> {
        self.relay(call).await.map_err(|e| format!("{e:#}"))
    }

    async fn relay(&self, call: ToolCall) -> Result<String> {
        let req = Request::Tool { project: self.project, from_thread: self.from_thread, call };
        let mut s = tokio::net::UnixStream::connect(&self.socket)
            .await
            .with_context(|| format!("connecting to swarm at {}", self.socket.display()))?;
        let mut line = serde_json::to_string(&req)?;
        line.push('\n');
        s.write_all(line.as_bytes()).await?;
        let mut reply = String::new();
        BufReader::new(s).read_line(&mut reply).await?;
        let v: Value = serde_json::from_str(&reply).context("bad reply from swarm")?;
        if let Some(e) = v.get("error") {
            bail!("{}", e.as_str().unwrap_or("swarm error"));
        }
        Ok(v.get("tool_result").cloned().unwrap_or(Value::Null).to_string())
    }
}

fn to_value<T: Serialize>(t: &T) -> Value {
    serde_json::to_value(t).unwrap_or(Value::Null)
}

#[tool_router(server_handler)]
impl Shim {
    #[tool(description = "Start a new thread (a background AI agent) on a new subject. Point it to the relevant \
                          sources so it can investigate. Include a detailed interface contract only when splitting \
                          one coupled feature across parallel teammates. Returns {thread_id}. \
                          Its report comes back to you as a message when it finishes; do not wait or poll.")]
    async fn start_thread(&self, Parameters(a): Parameters<StartThread>) -> Result<String, String> {
        self.call_typed(ToolCall::StartThread(a)).await
    }

    #[tool(description = "Send more work or a question to an existing thread. Returns {queued}: true when \
                          it waits behind the thread's current work.")]
    async fn message_thread(&self, Parameters(a): Parameters<MessageThread>) -> Result<String, String> {
        self.call("message_thread", to_value(&a)).await
    }

    #[tool(
        description = "List this project's threads: [{id, title, harness, status}].",
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    async fn list_threads(&self) -> Result<String, String> {
        self.call("list_threads", Value::Object(Default::default())).await
    }

    #[tool(
        description = "A thread's status, changed files, and last report (pass integer N for your thread, or \"@owner#N\" for a teammate's read-only thread).",
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    async fn read_thread(&self, Parameters(a): Parameters<ReadThreadRef>) -> Result<String, String> {
        self.call("read_thread", to_value(&a)).await
    }

    #[tool(
        description = "Inspect a thread's actual unified git diff and changed files (size-capped) to review its work before signing off or asking for fixes.",
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    async fn diff_thread(&self, Parameters(a): Parameters<ThreadRef>) -> Result<String, String> {
        self.call("diff_thread", to_value(&a)).await
    }

    #[tool(description = "Stop a thread: cancels its work and drops messages waiting for it.")]
    async fn stop_thread(&self, Parameters(a): Parameters<ThreadRef>) -> Result<String, String> {
        self.call("stop_thread", to_value(&a)).await
    }

    #[tool(description = "Replace the project memory with the given text (keep it short). It is part of your \
                          instructions in later sessions.")]
    async fn update_memory(&self, Parameters(a): Parameters<Memory>) -> Result<String, String> {
        self.call("update_memory", to_value(&a)).await
    }

    #[tool(description = "Rename the project (a short human name, 2-4 words).")]
    async fn rename_project(&self, Parameters(a): Parameters<Rename>) -> Result<String, String> {
        self.call("rename_project", to_value(&a)).await
    }

    #[tool(description = "Mark a thread as waiting for the user and post the question in the project chat.")]
    async fn mark_needs_you(&self, Parameters(a): Parameters<NeedsYou>) -> Result<String, String> {
        self.call("mark_needs_you", to_value(&a)).await
    }

    #[tool(
        description = "Peek at what a thread is doing RIGHT NOW, mid-turn: state (thinking, running a tool, \
                       retrying provider errors, possibly stalled), current tool, seconds since its last output, \
                       recent output lines and latest text (its chosen direction), failed tools, provider retries, \
                       blocked calls, and queued messages. Use it to diagnose a slow or stuck thread instead of waiting.",
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    async fn inspect_thread(&self, Parameters(a): Parameters<ThreadRef>) -> Result<String, String> {
        self.call("inspect_thread", to_value(&a)).await
    }

    #[tool(description = "Move a thread to another model and/or agent IN PLACE: same thread number, branch, \
                          worktree, and history. A running or stuck thread is interrupted and continues on the new \
                          agent with an automatic handoff of its task and recent transcript. Use it when a thread \
                          stalls or keeps hitting provider errors, or when the user asks to switch it.")]
    async fn switch_thread(&self, Parameters(a): Parameters<SwitchThread>) -> Result<String, String> {
        self.call("switch_thread", to_value(&a)).await
    }

    #[tool(description = "Add a task to the project's shared task board. Teammates claim ready tasks \
                          (pending, dependencies done) automatically when they finish their current work; assign \
                          it to a thread (number or @name) to give it to that thread.")]
    async fn add_task(&self, Parameters(a): Parameters<AddTask>) -> Result<String, String> {
        self.call("add_task", to_value(&a)).await
    }

    #[tool(description = "Change a board task: status (pending, in_progress, blocked, done), title, detail, \
                          dependencies, assignee, or note.")]
    async fn update_task(&self, Parameters(a): Parameters<UpdateTask>) -> Result<String, String> {
        self.call_typed(ToolCall::UpdateTask(a)).await
    }

    #[tool(
        description = "The project's task board: every task with status, dependencies (and what it still waits \
                       for), assignee, and result.",
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    async fn list_tasks(&self) -> Result<String, String> {
        self.call("list_tasks", Value::Object(Default::default())).await
    }

    #[tool(description = "Remove a task from the board.")]
    async fn delete_task(&self, Parameters(a): Parameters<TaskRef>) -> Result<String, String> {
        self.call("delete_task", to_value(&a)).await
    }

    #[tool(description = "Message a teammate by name (@backend), number (#3), or broadcast to the whole team \
                          (@all). Direct messages wake their recipient; broadcasts reach working teammates now \
                          and idle ones at their next turn. Everything is shown in the project chat.")]
    async fn send_message(&self, Parameters(a): Parameters<SendMessage>) -> Result<String, String> {
        self.call("send_message", to_value(&a)).await
    }

    #[tool(
        description = "The team roster (names, threads, status) and recent team mailbox messages.",
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    async fn read_mailbox(&self) -> Result<String, String> {
        self.call("read_mailbox", Value::Object(Default::default())).await
    }

    #[tool(description = "PR-first finish: push a finished thread's commits to origin and open (or update) its \
                          pull/merge request instead of applying locally — only when the user wants PRs/MRs. \
                          Pass `branch` (e.g. `fix/issue-41`) to push updates back to an existing PR/MR branch \
                          (uses `--force-with-lease` when rebased or `force=true`) instead of creating a duplicate PR.")]
    async fn open_pr(&self, Parameters(a): Parameters<OpenPr>) -> Result<String, String> {
        self.call_typed(ToolCall::OpenPr(a)).await
    }

    #[tool(description = "Approve a plan-mode thread's proposed plan: it may edit files now and starts \
                          implementing it.")]
    async fn approve_plan(&self, Parameters(a): Parameters<ApprovePlan>) -> Result<String, String> {
        self.call("approve_plan", to_value(&a)).await
    }

    #[tool(description = "Send a plan-mode thread's plan back with feedback: it stays read-only and revises it.")]
    async fn reject_plan(&self, Parameters(a): Parameters<RejectPlan>) -> Result<String, String> {
        self.call("reject_plan", to_value(&a)).await
    }

    #[tool(description = "Archive a thread the user wants cleaned up: stops it if running and hides it from the \
                          sidebar and your thread list (transcript, branch, and worktree are kept; messaging it \
                          brings it back). Pass \"done\" to archive every finished thread, or \"stale\" to also \
                          archive threads that stopped on an error or were interrupted.")]
    async fn archive_thread(&self, Parameters(a): Parameters<ArchiveRef>) -> Result<String, String> {
        self.call("archive_thread", to_value(&a)).await
    }

    #[tool(description = "Delete a thread for good when the user asks: stops it, removes its worktree, branch, and \
                          transcript. Refuses threads with unapplied changes unless force=true (only if the user \
                          explicitly wants those changes thrown away).")]
    async fn delete_thread(&self, Parameters(a): Parameters<DeleteRef>) -> Result<String, String> {
        self.call("delete_thread", to_value(&a)).await
    }
}

#[tool_router(server_handler)]
impl ThreadShim {
    #[tool(
        description = "List all threads in this swarm project: [{id, title, harness, status}].",
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    async fn list_threads(&self) -> Result<String, String> {
        self.0.call("list_threads", Value::Object(Default::default())).await
    }

    #[tool(
        description = "Read another thread's status, changed files, and full last report (pass integer N for your own peer thread, or \"@owner#N\" for a teammate's read-only thread in a shared project).",
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    async fn read_thread(&self, Parameters(a): Parameters<ReadThreadRef>) -> Result<String, String> {
        self.0.call("read_thread", to_value(&a)).await
    }

    #[tool(
        description = "Send a question or message directly to another thread (#N) in this project. Returns {queued}. Use read_thread first if you only need its existing report.",
        annotations(read_only_hint = false, destructive_hint = false, open_world_hint = false)
    )]
    async fn message_thread(&self, Parameters(a): Parameters<MessageThread>) -> Result<String, String> {
        self.0.call("message_thread", to_value(&a)).await
    }

    #[tool(
        description = "Ask the coordinator for clarification or confirmation when genuinely blocked on an ambiguity, risky architectural tradeoff, or cross-thread decision you cannot resolve from the codebase. Do not use for routine steps or trivial choices. After calling this, stop your turn and wait to be resumed with the answer.",
        annotations(read_only_hint = false, destructive_hint = false, open_world_hint = false)
    )]
    async fn ask_coordinator(&self, Parameters(a): Parameters<AskCoordinator>) -> Result<String, String> {
        self.0.call("ask_coordinator", to_value(&a)).await
    }

    #[tool(
        description = "The project's shared task board: tasks with status, dependencies, assignee, and result.",
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    async fn list_tasks(&self) -> Result<String, String> {
        self.0.call("list_tasks", Value::Object(Default::default())).await
    }

    #[tool(description = "Claim a task from the board (the next ready one when task_id is omitted). Only \
                          pending tasks whose dependencies are done can be claimed; claims never collide.")]
    async fn claim_task(&self, Parameters(a): Parameters<ClaimTask>) -> Result<String, String> {
        self.0.call("claim_task", to_value(&a)).await
    }

    #[tool(description = "Mark your board task done with a one-line result.")]
    async fn complete_task(&self, Parameters(a): Parameters<CompleteTask>) -> Result<String, String> {
        self.0.call("complete_task", to_value(&a)).await
    }

    #[tool(description = "Update your own board task: status (e.g. \"blocked\"), note, or result.")]
    async fn update_task(&self, Parameters(a): Parameters<UpdateTask>) -> Result<String, String> {
        self.0.call_typed(ToolCall::UpdateTask(a)).await
    }

    #[tool(description = "Message the lead (@lead), a teammate by name (@backend) or number (#3), or broadcast to \
                          the whole team (@all). Shown in the project chat.")]
    async fn send_message(&self, Parameters(a): Parameters<SendMessage>) -> Result<String, String> {
        self.0.call("send_message", to_value(&a)).await
    }

    #[tool(
        description = "The team roster (names, threads, status) and recent mailbox messages to you or the team.",
        annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false)
    )]
    async fn read_mailbox(&self) -> Result<String, String> {
        self.0.call("read_mailbox", Value::Object(Default::default())).await
    }
}

pub fn run(project: i64, thread: Option<i64>, socket: Option<PathBuf>) -> Result<()> {
    let shim = Shim { project, from_thread: thread, socket: socket.unwrap_or_else(crate::paths::socket) };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async move {
        if thread.is_some() {
            let svc = ThreadShim(shim).serve(rmcp::transport::stdio()).await?;
            svc.waiting().await?;
        } else {
            let svc = shim.serve(rmcp::transport::stdio()).await?;
            svc.waiting().await?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Caller;
    use std::collections::BTreeSet;

    #[test]
    fn advertised_tools_match_dispatch_permissions() {
        let lead = Shim::tool_router().list_all();
        let worker = ThreadShim::tool_router().list_all();
        for (tools, caller) in [(lead, Caller::Lead), (worker, Caller::Worker)] {
            let names: BTreeSet<_> = tools.iter().map(|tool| tool.name.as_ref()).collect();
            assert_eq!(names, ToolCall::advertised(caller));
        }
    }

    #[test]
    fn typed_tool_calls_keep_the_socket_shape_and_validate_arguments() -> Result<()> {
        let request = serde_json::json!({
            "cmd": "tool", "project": 3, "from_thread": null, "name": "update_task",
            "args": {"task_id": "T2", "depends_on": ["T1", 3], "assignee": null, "status": "in_progress"}
        });
        let decoded: Request = serde_json::from_value(request)?;
        let Request::Tool { project: 3, from_thread: None, call: ToolCall::UpdateTask(ref task) } = decoded else {
            panic!("expected an update_task call");
        };
        assert_eq!(task.task_id.0, 2);
        assert_eq!(task.depends_on.as_ref().map(|deps| deps.0.as_slice()), Some(&[1, 3][..]));
        assert!(matches!(task.assignee, Some(None)));
        let encoded = serde_json::to_value(decoded)?;
        assert_eq!(encoded["name"], "update_task");
        assert_eq!(encoded["args"]["status"], "in_progress");
        assert!(encoded["args"].as_object().is_some_and(|args| args.contains_key("assignee")));
        let _: Request = serde_json::from_value(serde_json::json!({
            "cmd": "tool", "project": 3, "name": "list_tasks"
        }))?;
        assert!(serde_json::from_value::<Request>(serde_json::json!({
            "cmd": "tool", "project": 3, "name": "start_thread",
            "args": {"title": "a", "task": "b", "harness": "fake", "readonly": "true"}
        }))
        .is_err());
        Ok(())
    }
}
