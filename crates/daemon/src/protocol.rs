//! The local API: JSON text messages over a WebSocket on the loopback interface.
//!
//! A client sends `Request`s and gets one `Message::Reply` or `Message::Error` for each.
//! The first must be `Hello`. After `Subscribe`, `Message::Event`s arrive in between.

use crate::settings::Settings;
use chrono::{DateTime, Utc};
use hl_core::{
    Author, Body, ChangeKind, Claim, Digest, Event, Hunk, Loop, LoopAction, LoopId, Machine,
    MachineId, PlanItem, Post, PostId, Presence, RequestId, Role, SessionId, Tool, ToolKind,
    ToolStatus, Warning, WorktreeId,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use uuid::Uuid;

/// Raised to 9 for removals from a loop that name what was seen. Machines that fold a loop by
/// different rules would disagree about who is in it.
pub const VERSION: u32 = 9;

/// Written to a file only the current user can read. Knowing the token proves that a client
/// runs as that user; other users, and web pages, can also reach a loopback port.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Endpoint {
    pub address: SocketAddr,
    pub token: String,
    pub pid: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(flatten)]
    pub call: Call,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Call {
    /// Replies with `Greeting`. The client decides whether it can use that version.
    Hello {
        token: String,
    },
    /// Offers a second connection through an SSH tunnel. The recipient becomes
    /// the client on that connection and must still authenticate.
    Reverse {
        token: String,
    },
    /// Sent instead of `Hello` by a machine that was given an invitation. Replies with
    /// `Paired`, after which the connection ends.
    Pair {
        code: String,
        machine: Machine,
        /// What the inviting machine presents when it connects back.
        token: String,
        /// Where it can do that on a private network, best first.
        addresses: Vec<SocketAddr>,
    },

    // Everything below up to `Subscribe` may also be asked by a paired machine, which gets
    // only what it may see. All other calls are for this machine's own user.
    /// Replies with `Status`.
    Status,
    /// Replies with `Vec<Thread>`, most recently active first.
    Threads,
    /// Replies with `Vec<Worktree>`.
    Worktrees,
    /// Replies with `Vec<Event>`, all of them changes, with the best attribution known now.
    Changes(ChangeQuery),
    /// Replies with `Diff`.
    Diff {
        machine: Option<MachineId>,
        worktree: WorktreeId,
        base: Base,
    },
    /// The file a change produced. Replies with `Revision`.
    File {
        machine: Option<MachineId>,
        change: u64,
    },
    /// A thread's conversation. Another machine only gets it while the thread's owner keeps
    /// the chat open. Replies with `Chat`.
    Chat {
        machine: Option<MachineId>,
        thread: SessionId,
        /// The `version` the caller already has.
        known: Option<String>,
        /// How many of the newest log entries to read.
        limit: u32,
    },
    /// Sends a message to a thread's agent. From another machine it first waits for the
    /// thread's owner to approve it.
    Say {
        machine: Option<MachineId>,
        thread: SessionId,
        text: String,
    },
    /// Starts a thread. From another machine it first waits for that machine's owner, unless
    /// the owner let the caller in. Replies with `Beginning`.
    Begin {
        machine: Option<MachineId>,
        thread: NewThread,
    },
    /// How a thread the caller asked for is doing. Replies with `Beginning`.
    Begun {
        machine: Option<MachineId>,
        id: String,
    },
    /// The caller's loops as this machine changed them, including changes from before the
    /// caller joined. Replies with `Vec<LoopOp>`, oldest first.
    LoopOps,
    /// Replies with `Subscribed`, then sends events as they are logged.
    Subscribe {
        /// The last event already seen. Without it, only new events are sent.
        after: Option<Cursor>,
    },

    /// Replies with `Settings`.
    Settings,
    SaveSettings(Settings),
    Stop,

    /// Messages from other people that wait to be sent to an agent here. Replies with
    /// `Vec<GuestMessage>`.
    Waiting,
    /// Sends a waiting message to the agent, or drops it.
    Admit {
        message: String,
        approve: bool,
    },
    /// Threads that other people want to start here. Replies with `Vec<ThreadRequest>`.
    Requests,
    /// Starts a thread that waits, or refuses it.
    AnswerRequest {
        id: String,
        approve: bool,
    },
    /// This machine, then every paired one. Replies with `Vec<Machine>`.
    Machines,
    /// Creates a one-time code for pairing. Replies with `Invitation`.
    Invite,
    /// Accepts an invitation from another machine. Replies with `Machine`.
    Join {
        address: String,
        code: String,
    },
    /// Forgets a paired machine. Its token stops working at once.
    Unpair {
        machine: MachineId,
    },
    /// Packages a thread so that another tool can continue it. Replies with `Forked`.
    Fork {
        thread: SessionId,
    },

    /// Replies with `Vec<LoopView>`.
    Loops,
    /// Current filtered digests by recipient. Only available to the local owner.
    SentDigests {
        loop_id: LoopId,
    },
    /// Changes a loop. `Create` uses `loop_id` as the new loop's ID.
    Act {
        request: RequestId,
        loop_id: LoopId,
        action: LoopAction,
    },
    /// Takes part in a loop that another machine created. Until then the loop shares nothing
    /// from this machine, whatever its worktrees are set to, and agents here do not hear of it.
    JoinLoop {
        loop_id: LoopId,
    },
    /// Posts from other people's agents that wait for approval. Replies with `Vec<Pending>`.
    Inbox,
    /// The first answer counts. Replies with whether this one did.
    Decide {
        post: PostId,
        approve: bool,
    },
    /// Whether posts from other people's agents in this loop skip the approval queue.
    Trust {
        loop_id: LoopId,
        trusted: bool,
    },
    /// Stores the key for `AgentCall::Search`. An empty key removes it.
    SetSearchKey {
        key: String,
    },

    /// A call made for an agent, by the MCP server or a hook. Replies with `AgentReply`.
    Agent {
        caller: Caller,
        call: AgentCall,
    },

    /// Replies with `Option<HubStatus>`.
    Hub,
    /// Connects to a hub with an invitation link. Replies with `HubStatus`.
    JoinHub {
        link: String,
    },
    LeaveHub,
    ManageHub {
        request: hl_hub::client::Management,
    },

    /// Starts the server behind the app if needed. Replies with an address that signs this
    /// user in to it once.
    OpenWorkspace,
    /// The same for a window that was signed in before, given its cookies. Replies with `None`
    /// if the server doesn't know them anymore.
    ResumeWorkspace {
        cookies: String,
    },
    /// The IDs that agents gave their sessions which the server behind the app runs. `Threads`
    /// has these too, and the interface has them as threads of its own. Replies with `Vec<String>`.
    OwnSessions,
    /// Replies with `Links`.
    Links,
    /// Makes a link that connects another device to this one. Replies with `DeviceInvite`.
    InviteDevice {
        access: Access,
        /// See `LinkedDevice::ai`.
        #[serde(default)]
        ai: Vec<String>,
        /// The projects that they see from now on.
        #[serde(default)]
        projects: Vec<String>,
        /// Also what is in those projects already.
        #[serde(default)]
        past: bool,
    },
    WithdrawInvite {
        id: Uuid,
    },
    /// Reads an invitation without using it. Replies with `Offer`.
    ReadInvite {
        link: String,
    },
    /// Links this device with the one that made the invitation. Replies with `Links`.
    AcceptInvite {
        link: String,
        /// What the other device may do here.
        gives: Access,
        /// See `LinkedDevice::ai`.
        #[serde(default)]
        ai: Vec<String>,
    },
    /// Replies with an address that signs this user in to a linked device's server once.
    SignIn {
        device: String,
    },
    Unlink {
        device: String,
    },
    /// Chooses what guests see of a project, by its ID in this machine's server.
    ShareProject {
        devices: Vec<String>,
        project: String,
        sees: Sees,
    },
    /// Shows one thread to these devices, or hides it from them, whatever `Sees` says.
    ShareThread {
        devices: Vec<String>,
        project: String,
        thread: String,
        on: bool,
    },
    /// Replaces which agents here these devices may run. Changes all of them, or none.
    ShareAi {
        devices: Vec<String>,
        ai: Vec<String>,
    },
    /// What other people call this user.
    Introduce {
        name: String,
    },
    /// Chooses the picture that others see of this user, or removes it.
    SetPicture {
        /// A small PNG, JPEG or WebP file in Base64.
        picture: Option<String>,
    },
    /// Someone's picture, by a hash from `Links`. Replies with a `data:` address, or `None` if it
    /// isn't here any more.
    Picture {
        hash: String,
    },
    /// Shuts other people out for now. The user's own devices stay connected.
    Pause {
        paused: bool,
    },
    /// Other apps that open inside this one. Replies with `Apps`.
    Apps,
    /// Keeps an app, given its ID or a web address. Replies with its ID.
    AddApp {
        app: String,
    },
    RemoveApp {
        id: String,
    },
    /// Replies with the address that opens it, which may sign in.
    OpenApp {
        id: String,
    },
    /// Ends what was started for it.
    QuitApp {
        id: String,
    },
    /// The conversations with other people. Replies with `Talks`, and with `seen` only once there
    /// is a newer version than that, or after a while.
    Talks {
        #[serde(default)]
        seen: Option<u64>,
    },
    /// Replies with `Talk`: the newest messages and their replies, or only those of one thread.
    Talk {
        person: Uuid,
        #[serde(default)]
        thread: Option<Uuid>,
        limit: u32,
    },
    /// Sends someone a message. It waits here until one of their devices is online.
    Tell {
        person: Uuid,
        /// Chosen by the client, so that trying again doesn't send it twice.
        id: Uuid,
        text: String,
        #[serde(default)]
        reply_to: Option<Uuid>,
    },
    /// The user has read these messages.
    Heard {
        messages: Vec<Uuid>,
    },
    /// Deletes a conversation on this device.
    EndTalk {
        person: Uuid,
    },
}

/// What a linked device may do on another one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    None,
    /// Someone else: the shared projects, and agents that ask before they do more than edit.
    Guest,
    /// The same person: everything.
    Owner,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Person {
    pub id: Uuid,
    pub name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Links {
    /// This user and this device, as others see them.
    pub person: Person,
    pub name: String,
    pub paused: bool,
    /// The hash of this user's picture. `Picture` replies with the picture itself.
    #[serde(default)]
    pub picture: Option<String>,
    /// The same for everyone linked who has one, by their ID.
    #[serde(default)]
    pub pictures: BTreeMap<Uuid, String>,
    pub devices: Vec<LinkedDevice>,
    pub invites: Vec<DeviceInvite>,
}

/// How much of a project someone else sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sees {
    Nothing,
    /// Threads from now on.
    New,
    All,
}

/// What of one project someone else sees. `seesThread` in the interface's contracts reads it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Share {
    /// Threads from before this stay hidden, unless `past` or `show` says otherwise.
    pub since: DateTime<Utc>,
    pub past: bool,
    #[serde(default)]
    pub show: BTreeSet<String>,
    #[serde(default)]
    pub hide: BTreeSet<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LinkedDevice {
    pub id: String,
    pub person: Person,
    pub name: String,
    /// What it may do here.
    pub gives: Access,
    /// What this device may do there.
    pub gets: Access,
    /// The agents here that a guest may run, by their IDs in this machine's server. They use
    /// this user's subscriptions, so a guest has none until this user chooses them. The user's
    /// own devices may run them all, and list none.
    #[serde(default)]
    pub ai: Vec<String>,
    /// What a guest sees here, by project.
    #[serde(default)]
    pub shares: BTreeMap<String, Share>,
    pub online: bool,
    /// Where its server answers on this machine.
    pub origin: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeviceInvite {
    pub id: Uuid,
    pub access: Access,
    pub expires_at: DateTime<Utc>,
    /// Only known when it is made.
    pub link: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Offer {
    pub person: String,
    pub device: String,
    pub access: Access,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Apps {
    pub mine: Vec<App>,
    /// Those that the user can add.
    pub more: Vec<App>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct App {
    pub id: String,
    pub name: String,
    /// The site that it is on. A program on this computer has none.
    pub site: Option<String>,
    /// A program can only be opened once it is on this computer.
    pub installed: bool,
    /// Where to get it, if it isn't installed and there is such a place.
    pub get: Option<String>,
    /// Its program is started here for it. `QuitApp` ends that, with every agent in it.
    pub serves: bool,
    /// Its program is open now.
    pub running: bool,
    /// It shows its own window, not a web page.
    pub window: bool,
    /// Opens in a separate terminal that stays under the user's control.
    #[serde(default)]
    pub terminal: bool,
    /// It can be asked for a new thread, and not only be opened.
    #[serde(default)]
    pub starts: bool,
    /// It can be asked for one of its threads, by the ID that `Threads` gives as `native_id`.
    #[serde(default)]
    pub threads: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TalkMessage {
    pub id: Uuid,
    /// This user wrote it, on one of their devices.
    pub mine: bool,
    /// Markdown.
    pub text: String,
    pub at: DateTime<Utc>,
    /// The message that started the thread this one is in.
    pub reply_to: Option<Uuid>,
    pub read: bool,
    /// One of their devices has it.
    pub delivered: bool,
}

/// The messages with one person.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TalkSummary {
    pub person: Person,
    /// Whether a message can be sent.
    pub connected: bool,
    pub last: Option<TalkMessage>,
    pub unread: u32,
    /// The newest unread messages, latest first.
    pub fresh: Vec<TalkMessage>,
}

/// Latest first.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Talks {
    pub version: u64,
    pub talks: Vec<TalkSummary>,
}

/// Oldest first, with the replies right after their message.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Talk {
    pub messages: Vec<TalkMessage>,
    /// There are older ones.
    pub more: bool,
}

/// Identifies the thread an agent call is made for.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Caller {
    /// The tool's own session ID, when the caller knows it. Hooks do; MCP servers do not.
    pub native_id: Option<String>,
    pub cwd: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case")]
pub enum AgentCall {
    Context {
        path: Option<String>,
    },
    Claim {
        request: RequestId,
        globs: Vec<String>,
        note: String,
    },
    Post {
        request: RequestId,
        text: String,
        /// Names of people or thread titles. Empty means everyone.
        to: Vec<String>,
    },
    Search {
        query: String,
    },
    /// Asked by a hook just before a write.
    CheckWrite {
        paths: Vec<PathBuf>,
        /// Whether the agent sees the reply even when the write goes ahead. If not, approved
        /// messages wait for its next `Context` call.
        #[serde(default)]
        can_pass_text: bool,
    },
    /// Stores the agent's own summary of its work.
    Summarize {
        request: RequestId,
        summary: String,
    },
}

/// Text for the agent, already capped in size and labeled as data from other people.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentReply {
    pub text: String,
    /// The write runs into someone else's work, so the agent should think again first.
    pub warn: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Paired {
    pub machine: Machine,
    /// What the joining machine presents from now on.
    pub token: String,
    /// Where it can reach this one on a private network, best first.
    pub addresses: Vec<SocketAddr>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Invitation {
    pub code: String,
    /// Where the other machine can reach this one, best first.
    pub addresses: Vec<String>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Forked {
    /// A handoff package. The folder it is in also holds the briefing for the next agent.
    pub package: PathBuf,
    /// What the package leaves out, such as binary files and hidden lines.
    pub missing: Vec<String>,
    /// Restores the thread into a new worktree and says how to start a tool there.
    pub command: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LoopView {
    #[serde(flatten)]
    pub info: Loop,
    /// This machine's role. `None` once it has been removed.
    pub role: Option<Role>,
    /// Whether this machine created the loop or answered `JoinLoop`.
    pub joined: bool,
    pub trusted: bool,
    pub claims: Vec<Claim>,
    pub digests: Vec<Digest>,
    pub posts: Vec<Post>,
    pub presence: Vec<Presence>,
    pub warnings: Vec<Warning>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Pending {
    pub loop_id: LoopId,
    pub post: Post,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HubStatus {
    pub address: String,
    pub organization: String,
    pub connected: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Message {
    Reply {
        id: u64,
        result: serde_json::Value,
    },
    Error {
        id: u64,
        message: String,
    },
    Event(Event),
    /// Events after the subscriber's position were dropped to save space. The subscription
    /// continues from this position, and state built from earlier events must be reloaded.
    Reset(Cursor),
    /// Something happened on a paired machine. Not replayed: reload after reconnecting.
    PeerEvent {
        machine: MachineId,
        event: Event,
    },
    /// A machine was paired, connected, or went away.
    Machine(Machine),
    /// A machine was unpaired.
    Forgotten(MachineId),
    /// The state, warnings, or inbox of a loop changed. Ask for `Loops` again.
    LoopChanged(LoopId),
    /// All messages from other people that now wait for approval.
    Waiting(Vec<GuestMessage>),
    /// All threads that other people now want to start here. Also sent when one started,
    /// which changes the settings.
    Requests(Vec<ThreadRequest>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Greeting {
    pub protocol: u32,
}

/// A position in one machine's event log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub log: String,
    pub seq: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Status {
    pub machine: Machine,
    pub version: String,
    pub pid: u32,
    pub paused: bool,
    /// Files that are never recorded, whatever the settings say.
    pub built_in_deny: Vec<String>,
    pub cursor: Cursor,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Subscribed {
    pub cursor: Cursor,
    /// The requested position no longer exists, so state must be reloaded.
    pub reset: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ChangeQuery {
    /// `None` means the machine that is asked.
    pub machine: Option<MachineId>,
    /// Only changes in this thread's worktrees since it started, whoever made them.
    pub around: Option<SessionId>,
    pub after: u64,
    /// Newest first when set, oldest first otherwise.
    pub newest: bool,
    pub limit: usize,
    /// Leaves out the changed lines, for a client that only needs to know what happened.
    pub brief: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Base {
    Head,
    /// Where the branch left the main line. Only the daemon's owner may ask for it.
    Branch,
    /// How the worktree was when the thread started, or when the daemon first saw it.
    Thread(SessionId),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Diff {
    pub files: Vec<FileDiff>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileDiff {
    pub path: String,
    pub kind: ChangeKind,
    pub body: Body,
    /// Everyone who wrote a part of it. Empty if it changed before it was watched.
    pub authors: Vec<Author>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Chat {
    pub version: String,
    /// Sent together with `items`. Empty for tools whose logs don't say when things happened.
    #[serde(default)]
    pub turns: Vec<Turn>,
    /// `None` when the caller already has this version.
    pub items: Option<Vec<ChatItem>>,
    /// The log has older entries than `limit` allowed.
    pub earlier: bool,
    /// Whether others may read and write in it.
    pub open: bool,
    /// The other people who have it on screen.
    pub viewers: Vec<String>,
    /// Messages that wait for the owner. A guest only sees their own.
    pub waiting: Vec<GuestMessage>,
    pub reach: Reach,
    /// The agent is answering a message that was sent from here.
    pub sending: bool,
    /// Why the last message sent from here failed.
    pub problem: Option<String>,
}

/// A message from a person and the work it started.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Turn {
    /// The message's place in the session log.
    pub seq: u64,
    pub at: String,
    /// When the log last grew because of it.
    pub until: String,
    pub model: Option<String>,
}

/// What happens to a message the caller writes in a chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reach {
    /// T3 Code passes it on, after the agent's current turn.
    T3Code,
    /// The tool continues its session for one turn.
    Resume,
    /// It waits for the owner of the thread.
    Approval,
    /// This tool takes no messages from outside.
    None,
}

/// `seq` is the item's place in the session log.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatItem {
    User {
        seq: u64,
        text: String,
    },
    /// Markdown.
    Text {
        seq: u64,
        text: String,
    },
    Thought {
        seq: u64,
        text: String,
    },
    Tool {
        seq: u64,
        #[serde(rename = "tool")]
        kind: ToolKind,
        status: ToolStatus,
        /// The tool's own name for it.
        name: String,
        /// Its main argument, such as a command or a path.
        about: String,
        /// Never sent to other machines.
        output: String,
        files: Vec<ToolFile>,
    },
    Plan {
        seq: u64,
        steps: Vec<PlanItem>,
    },
    /// The agent asked a person something.
    Question {
        seq: u64,
        text: String,
        detail: String,
    },
    Note {
        seq: u64,
        text: String,
        failed: bool,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolFile {
    pub path: String,
    pub added: usize,
    pub removed: usize,
    /// Never sent to other machines, which ask for the diff instead.
    pub hunks: Vec<Hunk>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewThread {
    /// Chosen by whoever asks, so that asking twice doesn't start two.
    pub id: String,
    pub worktree: WorktreeId,
    pub agent: Tool,
    /// `None` for whatever the agent uses by itself.
    pub model: Option<String>,
    pub freedom: Freedom,
    /// Whether others may join its chat. Always so when another machine asks.
    pub open: bool,
    pub text: String,
}

/// What an agent may do without asking, since nobody sits at its terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Freedom {
    Read,
    /// Also change files in the project.
    Edit,
    /// Anything its user can do. Never given to people on other machines.
    Full,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ThreadRequest {
    pub machine: MachineId,
    pub name: String,
    pub at: DateTime<Utc>,
    pub thread: NewThread,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Beginning {
    /// The owner of the machine has not answered yet.
    Waiting,
    Starting,
    Started {
        thread: SessionId,
    },
    Declined,
    Failed {
        problem: String,
    },
}

/// A message to an agent from someone who doesn't own its thread.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GuestMessage {
    pub id: String,
    pub thread: SessionId,
    pub machine: MachineId,
    pub name: String,
    pub text: String,
    pub at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Revision {
    /// `None` when the file did not exist, or when it has no text.
    pub before: Option<String>,
    pub after: Option<String>,
    pub authors: Vec<Author>,
    /// For each line of `after`, who wrote it, as an index into `authors`. `None` means the
    /// line is older than the log.
    pub lines: Vec<Option<u32>>,
}
