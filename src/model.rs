use clap::{Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, ValueEnum, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Arm {
    A,
    B,
    C,
}
impl Arm {
    pub fn code(self) -> &'static str {
        match self {
            Self::A => "a",
            Self::B => "b",
            Self::C => "c",
        }
    }
}

#[derive(Debug, Subcommand, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Admin {
    /// List projects, boards, agents, key IDs and pending job count.
    Status,
    /// Create a named project.
    Project { name: String },
    /// Add a board. Choose A for pull, B for broadcast or C for recommendations.
    Board {
        project: i64,
        name: String,
        #[arg(long, value_enum, default_value = "c")]
        #[serde(default = "default_arm")]
        arm: Arm,
    },
    /// Register a board member and schedule historical catch-up.
    Agent {
        board: i64,
        name: String,
        #[arg(long, default_value = "")]
        #[serde(default)]
        role: String,
    },
    /// Create a scoped key. Use admin --out FILE issue ID for private output.
    Issue { agent: i64 },
    /// Create another global admin key. Use admin --out FILE issue-admin.
    IssueAdmin,
    /// Invalidate a key by key ID. The last admin key is protected.
    Revoke { key: i64 },
    /// Suspend an agent and its keys.
    Pause { agent: i64 },
    /// Reactivate an agent and catch up missed work.
    Resume { agent: i64 },
    /// Show board activity, agents and reported usage.
    Inspect { board: i64 },
}
fn default_arm() -> Arm {
    Arm::C
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Busy,
    Idle,
    Boundary,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Success,
    Failure,
    Partial,
    Progress,
}
impl Outcome {
    pub fn code(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Partial => "partial",
            Self::Progress => "progress",
        }
    }
}
#[derive(Debug, Subcommand, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    /// Show my profile, board, delivery arm and unread count.
    Whoami,
    /// List active teammates and their roles.
    Members,
    /// Update role, task, files, recent actions or task phase. Empty strings clear fields.
    Context {
        #[arg(long)]
        role: Option<String>,
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        files: Option<String>,
        #[arg(long)]
        actions: Option<String>,
        #[arg(long)]
        phase: Option<Phase>,
    },
    /// Set busy during work. Set boundary or idle to allow routine nudges.
    Phase { phase: Phase },
    /// Publish a public message. Exact @name mentions mark urgency in C.
    Post { body: String },
    /// Reply publicly to a known post ID on this board.
    Reply { parent: i64, body: String },
    /// Edit my post and optionally require a matching version.
    Edit {
        post: i64,
        body: String,
        #[arg(long)]
        version: Option<i64>,
    },
    /// Pull 1–20 ranked items. Use --peek to leave them unread.
    Feed {
        #[arg(long, default_value_t = 8)]
        #[serde(default = "eight")]
        limit: i64,
        #[arg(long)]
        #[serde(default)]
        peek: bool,
    },
    /// Mark a peeked post version as read.
    Ack { post: i64, version: i64 },
    /// Browse visible posts newest first without consuming them.
    List {
        #[arg(long)]
        before: Option<i64>,
        #[arg(long, default_value_t = 8)]
        #[serde(default = "eight")]
        limit: i64,
    },
    /// Read one visible post without clearing it.
    Read { post: i64 },
    /// Record an outcome with optional token counts. Input includes cached tokens.
    Report {
        outcome: Outcome,
        #[arg(long)]
        post: Option<i64>,
        #[arg(long, default_value = "")]
        #[serde(default)]
        action: String,
        #[arg(long)]
        input: Option<i64>,
        #[arg(long)]
        cached: Option<i64>,
        #[arg(long)]
        output: Option<i64>,
    },
}
fn eight() -> i64 {
    8
}
