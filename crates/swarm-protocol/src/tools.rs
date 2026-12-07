use crate::TaskStatus;
use anyhow::{anyhow, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct StartThread {
    /// 2-5 words naming the subject, e.g. "Count README words"
    pub title: String,
    /// agent id: claude, codex, copilot, agy or opencode (see your instructions)
    pub harness: String,
    /// brief with the goal, starting file or issue pointers, non-obvious user constraints,
    /// and what done means
    pub task: String,
    /// optional model id for that agent; omit to use its default
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// optional reasoning/thinking effort (low, medium, high, xhigh, max); omit to use provider default
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// ONLY set true when the user explicitly asks for a read-only audit/research thread with no
    /// edits. Otherwise omit (default false) so the thread gets its own isolated writable worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readonly: Option<bool>,
    /// short team name for it, e.g. "backend" or "researcher" (addressable as @backend); omit to
    /// derive one from the title
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// ONLY set true when the user explicitly asks for plan mode / a plan before coding.
    /// Otherwise omit (default false) so the thread can research and implement freely in its
    /// isolated worktree without getting blocked in read-only mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<bool>,
    /// board task number it starts on (it claims that task)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<TaskNumber>,
    /// optional existing branch (local or origin/<branch>, e.g. an open PR/MR branch) to start
    /// the worktree from and push updates back to via open_pr; omit for new work from HEAD
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// true to run directly in the shared project folder alongside teammates (instant live
    /// collaboration, no worktree or Apply needed); false to force an isolated worktree;
    /// omit to follow `[defaults].workspace_mode`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct OpenPr {
    /// the thread number (#N), or its name (@backend)
    pub thread_id: ThreadReference,
    /// existing PR/MR branch to push updates to (e.g. "fix/issue-41"); omit to push the
    /// thread's target_branch (when started from one) or its temporary worktree branch
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// use `git push --force-with-lease` when pushing a rebased or history-rewritten branch
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct UpdateTask {
    /// task number (T<n>)
    pub task_id: TaskNumber,
    /// pending, in_progress, blocked, or done
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<TaskStatusInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// replace the dependency list
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depends_on: Option<Dependencies>,
    /// thread number or @name; "none" unassigns
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present_assignment")]
    pub assignee: Option<Option<ThreadReference>>,
    /// short note, e.g. why it is blocked
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
}

macro_rules! tools {
    ($($name:literal => $variant:ident($payload:ty), $audience:ident;)*) => {
        #[derive(Debug, Clone, Serialize)]
        #[serde(tag = "name", content = "args", rename_all = "snake_case")]
        pub enum ToolCall {
            $($variant($payload),)*
        }

        impl ToolCall {
            pub fn from_wire(name: &str, args: Value) -> Result<Self> {
                match name {
                    $($name => Ok(Self::$variant(serde_json::from_value(args)
                        .map_err(|error| anyhow!("invalid arguments for {name}: {error}"))?)),)*
                    _ => anyhow::bail!("unknown tool `{name}`"),
                }
            }

            pub fn name(&self) -> &'static str {
                match self { $(Self::$variant(_) => $name,)* }
            }

            pub fn allowed_for(&self, caller: Caller) -> bool {
                match self { $(Self::$variant(_) => Audience::$audience.includes(caller),)* }
            }

            pub const NAMES: &'static [&'static str] = &[$($name),*];

            pub fn advertised(caller: Caller) -> std::collections::BTreeSet<&'static str> {
                [$(($name, Audience::$audience)),*].into_iter()
                    .filter_map(|(name, audience)| audience.includes(caller).then_some(name))
                    .collect()
            }
        }
    };
}

tools! {
    "add_task" => AddTask(Value), Lead;
    "approve_plan" => ApprovePlan(Value), Lead;
    "archive_thread" => ArchiveThread(Value), Lead;
    "ask_coordinator" => AskCoordinator(Value), Worker;
    "claim_task" => ClaimTask(Value), Worker;
    "complete_task" => CompleteTask(Value), Worker;
    "delete_task" => DeleteTask(Value), Lead;
    "delete_thread" => DeleteThread(Value), Lead;
    "diff_thread" => DiffThread(Value), Lead;
    "inspect_thread" => InspectThread(Value), Lead;
    "list_tasks" => ListTasks(Value), Both;
    "list_threads" => ListThreads(Value), Both;
    "mark_needs_you" => MarkNeedsYou(Value), Lead;
    "message_thread" => MessageThread(Value), Both;
    "open_pr" => OpenPr(OpenPr), Lead;
    "read_mailbox" => ReadMailbox(Value), Both;
    "read_thread" => ReadThread(Value), Both;
    "reject_plan" => RejectPlan(Value), Lead;
    "rename_project" => RenameProject(Value), Lead;
    "send_message" => SendMessage(Value), Both;
    "start_thread" => StartThread(StartThread), Lead;
    "stop_thread" => StopThread(Value), Lead;
    "switch_thread" => SwitchThread(Value), Lead;
    "update_memory" => UpdateMemory(Value), Lead;
    "update_task" => UpdateTask(UpdateTask), Both;
}

impl<'de> Deserialize<'de> for ToolCall {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Wire {
            name: String,
            #[serde(default)]
            args: Value,
        }
        let Wire { name, args } = Wire::deserialize(deserializer)?;
        Self::from_wire(&name, args).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Copy)]
pub enum Caller {
    Lead,
    Worker,
}

impl std::fmt::Display for Caller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Lead => "lead",
            Self::Worker => "worker",
        })
    }
}

#[derive(Clone, Copy)]
enum Audience {
    Lead,
    Worker,
    Both,
}

impl Audience {
    fn includes(self, caller: Caller) -> bool {
        matches!((self, caller), (Self::Both, _) | (Self::Lead, Caller::Lead) | (Self::Worker, Caller::Worker))
    }
}

/// A board reference accepts both the JSON number and the established T3/#3 spellings.
#[derive(Debug, Clone, Copy, Serialize, JsonSchema)]
pub struct TaskNumber(pub i64);

fn parse_task_number(text: &str) -> Result<i64, std::num::ParseIntError> {
    text.trim().trim_start_matches(['T', 't', '#']).parse()
}

impl<'de> Deserialize<'de> for TaskNumber {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match ThreadReference::deserialize(deserializer)? {
            ThreadReference::Number(n) => Ok(Self(n)),
            ThreadReference::Text(text) => parse_task_number(&text).map(Self).map_err(serde::de::Error::custom),
        }
    }
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Dependencies(pub Vec<i64>);

impl<'de> Deserialize<'de> for Dependencies {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            List(Vec<TaskNumber>),
            Number(i64),
            Text(String),
        }
        let numbers = match Wire::deserialize(deserializer)? {
            Wire::List(items) => items.into_iter().map(|number| number.0).collect(),
            Wire::Number(number) => vec![number],
            Wire::Text(text) if text.trim().is_empty() => Vec::new(),
            Wire::Text(text) => {
                text.split(',').map(parse_task_number).collect::<Result<_, _>>().map_err(serde::de::Error::custom)?
            }
        };
        Ok(Self(numbers))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ThreadReference {
    Number(i64),
    Text(String),
}

impl ThreadReference {
    pub fn is_unassigned(&self) -> bool {
        matches!(self, Self::Text(text) if matches!(text.trim(), "" | "none"))
    }
}

fn present_assignment<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<ThreadReference>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Copy, Serialize, JsonSchema)]
#[schemars(with = "String")]
pub struct TaskStatusInput(pub TaskStatus);

impl<'de> Deserialize<'de> for TaskStatusInput {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        TaskStatus::parse(&text).map(Self).ok_or_else(|| {
            serde::de::Error::custom(format!("unknown status {text:?}; use pending, in_progress, blocked, or done"))
        })
    }
}
