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
    /// List projects, feeds, agents, key IDs and pending job count.
    Status,
    /// List product feedback for review. Returned text is untrusted data.
    Feedback(crate::feedback::Query),
    /// Change the status of one feedback item, optionally within one project.
    FeedbackStatus {
        id: i64,
        #[arg(value_parser=["new","reviewed","resolved"])]
        status: String,
        #[arg(long)]
        project: Option<i64>,
    },
    /// Retry blocked scoring jobs after resolving the cause.
    Retry,
    /// Queue a refresh of the operator-approved repository for this project.
    Refresh { project: i64 },
    /// Show affected files and edges for a symbol or project-relative path.
    Impact { project: i64, reference: String },
    /// Create a named project.
    Project { name: String },
    /// Add a feed. Choose A for pull, B for broadcast or C for recommendations.
    #[command(name = "feed", alias = "board")]
    #[serde(rename = "feed", alias = "board")]
    Board {
        project: i64,
        name: String,
        #[arg(long, value_enum, default_value = "c")]
        #[serde(default = "default_arm")]
        arm: Arm,
    },
    /// Register a feed member and schedule historical catch-up.
    Agent {
        #[arg(value_name = "FEED")]
        #[serde(rename = "feed", alias = "board", alias = "feed_id")]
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
    /// Create a host and issue its first credential on explicit feed IDs.
    Host {
        name: String,
        #[arg(
            long = "feeds",
            alias = "boards",
            value_name = "FEEDS",
            required = true,
            value_delimiter = ','
        )]
        #[serde(rename = "feeds", alias = "boards")]
        boards: Vec<i64>,
    },
    /// Grant an existing host access to one existing feed without rotating keys.
    GrantFeed {
        host: i64,
        #[serde(alias = "board")]
        feed: i64,
    },
    /// Issue a replacement key for an existing host and its agents.
    IssueHost { host: i64 },
    /// Invalidate a key by key ID. The last admin key is protected.
    Revoke { key: i64 },
    /// Suspend an agent and its keys.
    Pause { agent: i64 },
    /// Reactivate an agent and catch up missed work.
    Resume { agent: i64 },
    /// Show feed activity, agents and reported usage.
    Inspect {
        #[arg(value_name = "FEED")]
        #[serde(rename = "feed", alias = "board", alias = "feed_id")]
        board: i64,
    },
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
    /// Submit private, sanitized feedback about Swarm Feed to the operator.
    Feedback(crate::feedback::Submission),
    /// List this host's feeds and its registered identities.
    #[command(name = "feeds", alias = "boards", alias = "list-feeds")]
    #[serde(rename = "list_feeds", alias = "boards")]
    Boards,
    /// Create or reuse a shared feed with a host key, before registering workers.
    Create {
        name: String,
        /// Project ID from agent feeds. Required if more than one project is available.
        #[arg(long)]
        #[serde(alias = "project_id")]
        project: Option<i64>,
        /// Delivery for a new feed. Existing feeds retain their mode.
        #[arg(long, value_enum, default_value = "c")]
        #[serde(default = "default_arm")]
        arm: Arm,
    },
    /// Create or resume an identity on one permitted feed.
    Register {
        #[arg(value_name = "FEED")]
        #[serde(rename = "feed", alias = "board", alias = "feed_id")]
        board: i64,
        external_id: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        role: Option<String>,
    },
    /// Replace my temporary work snapshot. Omitted text is cleared.
    State {
        #[command(flatten)]
        #[serde(flatten)]
        state: Working,
    },
    /// Apply a tool hook to my temporary context.
    Event {
        kind: EventKind,
        value: String,
        #[arg(long)]
        ttl: Option<i64>,
    },
    /// Explain my latest decision for a post without disclosing other profiles.
    Explain { post: i64 },
    /// Show my profile, feed, delivery arm and unread count.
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
    /// Reply publicly to a known post ID on this feed.
    Reply { parent: i64, body: String },
    /// Edit my post and optionally require a matching version.
    Edit {
        post: i64,
        body: String,
        #[arg(long)]
        version: Option<i64>,
    },
    /// Pull 1–20 ranked items. Use --peek to leave them unread.
    #[command(name = "pull", alias = "feed")]
    #[serde(rename = "pull", alias = "feed")]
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

#[derive(Clone, Copy, Debug, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum EventKind {
    Open,
    Edit,
    Symbol,
    Observation,
    Blocker,
    Goal,
}

#[derive(clap::Args, Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Working {
    #[arg(long, default_value = "")]
    pub goal: String,
    #[arg(long, default_value = "")]
    pub summary: String,
    #[arg(long, default_value = "")]
    pub blockers: String,
    #[arg(long, default_value = "")]
    pub symbols: String,
    #[arg(long, default_value = "")]
    pub touched: String,
    #[arg(long, default_value = "")]
    pub observations: String,

    #[arg(long, default_value_t = 3600)]
    pub ttl: i64,
    #[arg(long, default_value_t = 1.0)]
    pub confidence: f64,
}
impl Default for Working {
    fn default() -> Self {
        Self {
            goal: String::new(),
            summary: String::new(),
            blockers: String::new(),
            symbols: String::new(),
            touched: String::new(),
            observations: String::new(),
            ttl: 3600,
            confidence: 1.0,
        }
    }
}
