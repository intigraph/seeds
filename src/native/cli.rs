//! The `sd` command line. Flags follow br, so what agents already type parses.

use clap::{Args, Parser, Subcommand};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerPin {
    pub store_id: String,
    pub log_epoch: String,
    pub local_tx: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum At {
    Legacy(u64),
    OwnerHead,
    Owner(OwnerPin),
}

impl std::str::FromStr for At {
    type Err = String;
    fn from_str(input: &str) -> Result<Self, String> {
        match input {
            "owner-head" => Ok(Self::OwnerHead),
            s if s.starts_with('{') => serde_json::from_str(s)
                .map(Self::Owner)
                .map_err(|_| "expected {store_id, log_epoch, local_tx} JSON".into()),
            s => s
                .parse()
                .map(Self::Legacy)
                .map_err(|_| "expected a transaction, owner-head or owner coordinate JSON".into()),
        }
    }
}

impl Cli {
    pub fn legacy_tx(&self) -> Option<u64> {
        match self.at {
            Some(At::Legacy(tx)) => Some(tx),
            _ => None,
        }
    }

    pub fn owner_read(&self) -> bool {
        matches!(self.at, Some(At::OwnerHead | At::Owner(_)))
    }
}

/// `sd`: seed work items as facts in a quipu graph.
#[derive(Debug, Parser)]
#[command(
    name = "sd",
    // "(seeds)": chmln/sd also answers `sd --version` with "sd <ver>", so
    // tools that must tell the two apart look for it (aegis-1i5h1j).
    version = concat!(env!("CARGO_PKG_VERSION"), " (seeds)"),
    about = "Seed work items as facts in a quipu graph",
    long_about = "seeds is the work-item tracker for the quipu stack, with \
                  fact-level versioning of work items. Each work item is a set of facts in a quipu knowledge \
                  graph; every write is one quipu transaction, and --at <tx> reads any \
                  seed as it stood at that transaction.\n\n\
                  Where the graph lives comes from --store/--quipu, then SEEDS_QUIPU_STORE/\
                  SEEDS_QUIPU_URL, then .seeds/config.toml (found by walking up from the \
                  current directory), then ~/.config/seeds/config.toml, then the default: \
                  a local store at .seeds/seeds.db, created on first write."
)]
pub struct Cli {
    /// Stable result envelope on stdout, including failures; implies --json.
    #[arg(long, global = true)]
    pub result_json: bool,
    /// Check named-credential destination policy without executing the command or reading a token.
    #[arg(long, global = true)]
    pub credential_admission: bool,
    /// Report configured remote authentication without executing the command or reading credentials.
    #[arg(long, global = true, conflicts_with = "credential_admission")]
    pub authentication_admission: bool,

    /// Output as JSON, in bd's output shape (--robot is br's alias for it)
    #[arg(long, global = true, visible_alias = "robot")]
    pub json: bool,

    /// Output format: text, json (json is --json) or csv (list and search). br's toon is not supported.
    #[arg(long, global = true, value_name = "FORMAT")]
    pub format: Option<String>,

    /// Actor name recorded on writes and used by --claim (default: $USER)
    #[arg(long, global = true, env = "SEEDS_ACTOR")]
    pub actor: Option<String>,

    /// Local quipu store file to use (overrides config)
    #[arg(long, global = true, value_name = "PATH", conflicts_with = "quipu")]
    pub store: Option<String>,

    /// Explicit mini-Quipu file; all local results are proposals.
    #[arg(long, global = true, value_name = "PATH", conflicts_with_all = ["store", "quipu"])]
    pub mini: Option<std::path::PathBuf>,

    /// Validate a v1 registration descriptor against --mini; owner is an unverified label.
    #[arg(long, global = true, value_name = "FILE", requires = "mini")]
    pub mini_descriptor: Option<std::path::PathBuf>,

    /// Live mode: actionable writes go first to this local home store (the mini's registered home)
    #[arg(long, global = true, value_name = "PATH", requires_all = ["mini", "mini_descriptor"])]
    pub mini_home: Option<std::path::PathBuf>,

    /// quipu executable live mode runs for `quipu mini status|merge|receipt` (default: quipu on PATH)
    #[arg(long, global = true, value_name = "PATH", requires = "mini_home")]
    pub mini_quipu: Option<std::path::PathBuf>,

    /// URL of a shared quipu server to use (overrides config)
    #[arg(long, global = true, value_name = "URL")]
    pub quipu: Option<String>,

    /// Named graph (project) IRI to read and write (overrides config)
    #[arg(long, global = true, value_name = "IRI")]
    pub graph: Option<String>,

    /// Read at a legacy transaction, owner-head or routed {store_id,log_epoch,local_tx} JSON.
    #[arg(long, global = true, value_name = "TX")]
    pub at: Option<At>,

    /// Claimed agent name for this write (self-asserted, recorded as declared) [env: SEEDS_AGENT_NAME, BR_AGENT_NAME]
    #[arg(long, global = true, value_name = "NAME")]
    pub agent_name: Option<String>,

    /// Claimed harness for this write (self-asserted, recorded as declared) [env: SEEDS_HARNESS, BR_HARNESS]
    #[arg(long, global = true)]
    pub harness: Option<String>,

    /// Claimed model for this write (self-asserted, recorded as declared) [env: SEEDS_MODEL, BR_MODEL]
    #[arg(long, global = true)]
    pub model: Option<String>,

    /// Claimed session for this write (self-asserted, recorded as declared; not the attested signing session of a signed write; br's --session) [env: SEEDS_SESSION]
    #[arg(long, global = true)]
    pub session: Option<String>,

    /// Quiet: print nothing on success (the exit code is the answer); errors still print
    #[arg(short, long, global = true)]
    pub quiet: bool,

    #[command(subcommand)]
    pub command: Command,
}

/// The verbs.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Settle one signed Ask through an explicitly admitted native port (default OFF)
    #[cfg(unix)]
    AskSettle(super::ask_native::Args),
    /// Serve an operator-admitted push-fed read view on a private local socket
    #[cfg(unix)]
    ReadStream {
        #[arg(long)]
        config: std::path::PathBuf,
        /// Validate the pinned input packet without network or socket activity
        #[arg(long)]
        check: bool,
        /// Show the serving reader's restart image and write failures over local IPC
        #[arg(long, conflicts_with_all = ["check", "write_snapshot", "check_snapshot"])]
        status: bool,
        /// Replay the pinned cut once, write its restart image to this staged
        /// path (never the packet's active `snapshot`), verify it resumes, then
        /// exit: no network, socket, stream or credential read
        #[arg(long, value_name = "STAGED_IMAGE", conflicts_with = "check")]
        write_snapshot: Option<std::path::PathBuf>,
        /// Pre-install gate for a staged image: resume it offline under the
        /// pin, read the live head from the serving reader, and refuse when
        /// the image lags it by more than --max-lag-tx. Installs nothing
        #[arg(
            long,
            value_name = "STAGED_IMAGE",
            conflicts_with_all = ["check", "write_snapshot"],
            requires = "max_lag_tx"
        )]
        check_snapshot: Option<std::path::PathBuf>,
        /// Most source transactions a staged image may lag the live head
        #[arg(long, value_name = "TX", requires = "check_snapshot")]
        max_lag_tx: Option<u64>,
        /// Handover: load and follow the stream beside the reader that owns
        /// the socket, then serve as soon as it ends. Without this a second
        /// reader is refused at once. Ends with an error, and changes nothing,
        /// when it has not taken over this many seconds after its start
        #[arg(
            long,
            value_name = "SECONDS",
            value_parser = clap::value_parser!(u64).range(1..=86_400),
            conflicts_with_all = ["check", "status", "write_snapshot", "check_snapshot"]
        )]
        take_over_within: Option<u64>,
    },
    /// Execute a bounded SELECT/ASK from JSON stdin on the admitted push projection
    #[cfg(unix)]
    ReadStreamQuery,
    /// Agent primer plus a bounded read-only board summary
    Prime(super::prime::PrimeArgs),
    /// Resolve the actor from an enrolled key and the server protected registry.
    Identity,
    /// Create a seed
    #[command(
        before_help = "Common: sd create 'Title' -a OWNER -l LABEL --parent EPIC --deps BLOCKER\nBulk: sd create -f tasks.md (one transaction; Parent/Dependencies may use @1, @2, ...)\nUse --parent for epic children; --deps means this item waits for the named blocker."
    )]
    Create(CreateArgs),
    /// Atomically replace a consolidated spec and record its quote/provenance
    Rescope {
        id: String,
        #[arg(long)]
        spec_file: String,
        #[arg(long)]
        quote: String,
        /// Who requested the change (defaults to the acting principal)
        #[arg(long)]
        requester: Option<String>,
        #[arg(long)]
        summary: String,
        /// Reserve immediate notification for P0 work
        #[arg(long)]
        urgent: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// Acknowledge the exact spec generation just observed by its assignee
    Ack {
        id: String,
        #[arg(long)]
        version: u64,
    },
    /// Plan a missing-due backfill, or apply a reviewed JSON plan atomically
    DueBackfill {
        /// Write the read-only plan to this file (also prints JSON)
        #[arg(long, conflicts_with = "apply_plan")]
        plan_output: Option<String>,
        /// Apply exactly this reviewed plan; changed rows refuse as a batch
        #[arg(long)]
        apply_plan: Option<String>,
    },
    /// Read persistent pending spec notification intents
    SpecEvents,
    /// All unacknowledged spec changes, including delivered notifications
    SpecChanges,
    /// Emit the validated portable stored-query definition for spec awareness
    SpecQueryDefinition,
    /// Read current specification generation and owner acknowledgement
    SpecState { id: String },
    /// Read an exact spec generation's delivery receipt
    SpecReceipt { id: String, version: u64 },
    /// Confirm a verified notification receipt (separate from owner ack)
    SpecReceiptAck {
        id: String,
        version: u64,
        #[arg(long)]
        receipt: String,
    },
    /// Show one or more seeds, with dependencies and comments
    Show(ShowArgs),
    /// List seeds (open ones by default; 50 at a time, --limit 0 for all)
    List(ListArgs),
    /// Find titles containing the text (--full also searches ids, descriptions and comments)
    /// (closed ones are hidden and counted unless --all)
    Search(SearchArgs),
    /// List open seeds with no open blockers. Never truncated unless you pass
    /// --limit, and then it says so.
    Ready(ReadyArgs),
    /// List seeds that are not closed and have an open blocker (50 at a time,
    /// --limit 0 for all; the output says when it was cut short)
    Blocked(BlockedArgs),
    /// List seeds not updated for --days days (default 30), oldest first
    Stale(StaleArgs),
    /// Summary counts (by status, ready, lead time) with optional breakdowns
    #[command(visible_alias = "status")]
    Stats(StatsArgs),
    /// Quick capture: create a seed and print only its id
    Q(QArgs),
    /// Saved queries live in quipu (stored queries), not in sd
    Query(MappedArgs),
    /// sd is installed and upgraded by tambo
    Upgrade(MappedArgs),
    /// Workflow gates live in shuttle
    Gate(MappedArgs),
    /// Ranking ready work for a swarm lives in shuttle
    Scheduler(MappedArgs),
    /// Provenance lives in quipu: every sd write is a transaction with its actor
    Audit(MappedArgs),
    /// The automation docs are the book and `sd <verb> --help`
    RobotDocs(MappedArgs),
    /// What a seed unblocks (or, with --dependencies, what it waits on)
    Graph(GraphArgs),
    /// A seed's transaction history: every version, with the tx that wrote it
    /// and what changed (quipu's fact history, not br's backup files)
    History {
        /// The seed
        id: String,
        /// Read bounded retained MAIN facts, not a continuous version-history proof
        #[arg(long)]
        retained_facts: bool,
        /// Operator-supplied trusted source lineage; never learned from this response
        #[arg(long, requires = "retained_facts")]
        source_store_id: Option<String>,
        /// Select one known comment subject; does not prove comment-family closure
        #[arg(long, requires = "retained_facts", value_parser = clap::value_parser!(u64).range(1..))]
        comment: Option<u64>,
    },
    /// Closed seeds since a date, tag or commit, grouped by type
    Changelog(ChangelogArgs),
    /// Seeds whose description lacks their type's template sections
    Lint(LintArgs),
    /// Open or in-progress seeds that a git commit mentions (work that may be done)
    Orphans {
        /// Include the full commit hash and message body
        #[arg(long)]
        details: bool,
        /// Ask, seed by seed on stdin, whether to close each one: y closes
        /// it ("Implemented (detected by orphans scan)"); anything else, or
        /// no input at all, skips it. Prompts go to stderr. br's --fix
        #[arg(long)]
        fix: bool,
    },
    /// Count seeds (open ones by default)
    Count(CountArgs),
    /// Update fields on one or more seeds
    Update(UpdateArgs),
    /// Close one or more seeds
    Close(CloseArgs),
    /// Delete seeds (tombstone: hidden everywhere, kept in history)
    Delete(DeleteArgs),
    /// Reopen closed seeds
    Reopen(ReopenArgs),
    /// Defer seeds: status deferred, hidden from ready until a date
    Defer(DeferArgs),
    /// Undefer seeds: back to open, defer date cleared
    Undefer(UndeferArgs),
    /// Epic progress and closing
    Epic {
        #[command(subcommand)]
        command: EpicCommand,
    },
    /// List open duplicate hints for grooming, or resolve one
    Dupes {
        #[command(subcommand)]
        command: Option<DupesCommand>,
    },
    /// Group work for one repository and one context window
    Haul {
        #[command(subcommand)]
        command: HaulCommand,
    },
    /// Manage dependencies
    Dep {
        #[command(subcommand)]
        command: DepCommand,
    },
    /// Reconcile external prerequisites and read or acknowledge unlock intents
    Blockers {
        #[command(subcommand)]
        command: BlockersCommand,
    },
    /// Typed waits: the CI run an in-review seed waits on, and its settlement
    Waits {
        #[command(subcommand)]
        command: WaitsCommand,
    },
    /// Manage comments
    Comments {
        #[command(subcommand)]
        command: CommentsCommand,
    },
    /// Crew mail in per-week message graphs, outside the board
    Msg {
        #[command(subcommand)]
        command: MsgCommand,
    },
    /// Manage labels
    Label {
        #[command(subcommand)]
        command: LabelCommand,
    },
    /// Print a shell completion script (bash, zsh, fish, powershell, elvish)
    Completions(CompletionsArgs),
    /// Print the version (and how this build was made)
    Version(VersionArgs),
    /// Show where the ledger lives: store file or server, graph, prefix, pendant
    Where,
    /// Show the ledger's location, mode and size
    Info(InfoArgs),
    /// Check the ledger and configuration (read-only; exit 1 if any check fails)
    Doctor(DoctorArgs),
    /// The key that signs your writes to a quipu server (no bearer on the wire)
    Key {
        #[command(subcommand)]
        command: KeyCommand,
    },
    /// sd's machine-readable contract: commands (read or write), global flags,
    /// exit codes, environment, safety guarantees
    Capabilities {
        /// Detail for one command path, e.g. "create" or "comments add"
        #[arg(long = "command", visible_alias = "for", value_name = "COMMAND_PATH")]
        command_path: Option<String>,
    },
    /// JSON Schemas for sd's --json output, generated from the same tables the
    /// contract tests pin
    Schema {
        /// all, issue, issue-with-counts, issue-details, ready-issue,
        /// stale-issue, blocked-issue, comment, statistics, error or commands
        #[arg(default_value = "all")]
        target: String,
    },
    /// Show the resolved configuration (list, get, path)
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Make the current directory a seeds project (.seeds/ with config,
    /// project id and .gitignore)
    Init(InitArgs),
    /// Migrate a sealed local legacy ledger into Quipu's project graph (no remote writes)
    #[command(name = "migrate-project")]
    MigrateProject,
    /// Write the ledger as a pendant (quipu's share files) to a directory
    Export(ExportArgs),

    /// Lossless legacy JSONL import, export, verification and three-way cutover sync
    Cutover(CutoverArgs),
    /// Move closed seeds older than a cutoff, with their comments, into the board
    /// archive graph (a plan unless --execute)
    Archive(ArchiveArgs),
    /// Move archived seeds back into the live board graph (a plan unless --execute)
    Unarchive(UnarchiveArgs),
    /// Read a pendant into the configured store; conflicts are reported, never
    /// resolved silently
    Import(ImportArgs),
    /// Three-way sync between the local store and the [sync] remote
    Sync(SyncArgs),
    /// Git merge driver for a pendant's export.nt: a field-level three-way
    /// merge of the ledgers. Register it with
    /// `git config merge.seeds.driver "sd merge-driver %O %A %B"`
    MergeDriver(MergeDriverArgs),
}

/// `sd merge-driver`.
#[derive(Debug, Args)]
pub struct MergeDriverArgs {
    /// The common ancestor's export.nt (git's %O)
    pub base: String,
    /// Ours (git's %A); the merge result is written here
    pub ours: String,
    /// Theirs (git's %B)
    pub theirs: String,
}

/// `sd completions`.
#[derive(Debug, Args)]
pub struct CompletionsArgs {
    /// The shell to generate completions for
    pub shell: clap_complete::Shell,
    /// Write `<dir>/<file>` for the shell instead of printing to stdout
    #[arg(short, long, value_name = "DIR")]
    pub output: Option<String>,
}

/// `sd key ...`.
#[derive(Debug, Subcommand)]
pub enum KeyCommand {
    /// Generate a signing key (owner-only file, never overwritten) and print
    /// the config lines and the one-time `quipu attest register` command
    Init {
        /// The session to register the key under (default seeds-<host>-<user>)
        #[arg(long)]
        session: Option<String>,
        /// Who registers it on the quipu host: your lead or a human, never you
        /// (required)
        #[arg(long)]
        introducer: Option<String>,
        /// The agent the server records as the writer (default: the session)
        #[arg(long)]
        agent: Option<String>,
    },
    /// Show the configured key: public key, key_id and the register command
    Show,
}

/// `sd config ...`.
#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Every resolved setting (a token is shown as set/unset, never its value)
    List {
        /// Only what the project file (.seeds/config.toml) itself sets
        #[arg(long, conflicts_with = "user")]
        project: bool,
        /// Only what the user file (~/.config/seeds/config.toml) itself sets
        #[arg(long)]
        user: bool,
    },
    /// One resolved setting
    Get {
        /// The key, e.g. project.prefix
        key: String,
    },
    /// The project and user config files, and whether each exists
    Path,
    /// Not built: edit the file `sd config path` names
    Set {
        /// The key
        key: String,
        /// The value
        value: String,
    },
    /// Not built: edit the file `sd config path` names
    #[command(visible_alias = "unset")]
    Delete {
        /// The key
        key: String,
    },
    /// Not built: open the file `sd config path` names in your editor
    Edit,
}

/// `sd version`.
#[derive(Debug, Args)]
pub struct VersionArgs {
    /// Print only the version number (for scripts)
    #[arg(short, long)]
    pub short: bool,
    /// Check whether a newer release is published: exit 0 up to date, 1 an
    /// update is available, 7 when it cannot tell (offline, or an answer it
    /// cannot read). Asks GitHub's latest release of scbrown/seeds, or
    /// SEEDS_RELEASES_URL. br's --check
    #[arg(short, long)]
    pub check: bool,
}

/// `sd info`.
#[derive(Debug, Args)]
pub struct InfoArgs {
    /// ADMIN: compute the exact comment count (takes both shared read slots).
    /// Measured cold cost exceeds 400 MB on a 30k-item board; not for automation.
    #[arg(long, conflicts_with_all = ["whats_new", "thanks"])]
    pub exact_comments: bool,
    /// Include the schema: the shapes' digest and target classes, and the
    /// vocabularies (sd schema prints the --json schemas). br's --schema
    #[arg(long)]
    pub schema: bool,
    /// Show this build's latest changelog section and exit (needs no store)
    #[arg(long, conflicts_with = "thanks")]
    pub whats_new: bool,
    /// Show acknowledgements and exit (needs no store)
    #[arg(long)]
    pub thanks: bool,
}

/// `sd init`.
#[derive(Debug, Args)]
pub struct InitArgs {
    /// Id prefix for new seeds (default: $SEEDS_PREFIX, else "sd")
    #[arg(long)]
    pub prefix: Option<String>,
    /// Restore missing files in an existing project. Never changes its id or prefix.
    #[arg(long)]
    pub force: bool,
}

/// `sd archive`: move closed seeds past a cutoff out of the live board graph.
#[derive(Debug, Args)]
pub struct ArchiveArgs {
    /// Move only the explicit closed ops IDs into the operations-log graph
    #[arg(long, requires = "ids")]
    pub operations_log: bool,
    /// Exact reviewed IDs for --operations-log (never a board-wide selection)
    #[arg(long = "id", requires = "operations_log")]
    pub ids: Vec<String>,
    /// Archive seeds closed and last modified before this RFC 3339 UTC instant
    #[arg(long)]
    pub closed_before: String,
    /// Operator protect file (JSON: items[].id, protected_labels,
    /// protected_label_prefixes); required, so no run forgets it
    #[arg(long)]
    pub protect: std::path::PathBuf,
    /// Seeds per update (each with its comments)
    #[arg(long, default_value_t = 100)]
    pub batch: usize,
    /// Consider at most this many candidates (a sample run); 0 = all
    #[arg(long, default_value_t = 0)]
    pub limit: usize,
    /// Move them; without it, print the plan and move nothing
    #[arg(long)]
    pub execute: bool,
    /// Append an intent line before each batch and a result line after it
    /// (required with --execute); `sd unarchive --from-log` reverses them
    #[arg(long)]
    pub log: Option<std::path::PathBuf>,
}

/// `sd unarchive`: move archived seeds back into the live board graph.
#[derive(Debug, Args)]
pub struct UnarchiveArgs {
    /// Restore from the operations log rather than the board archive
    #[arg(long)]
    pub operations_log: bool,
    /// Seed ids to restore
    pub ids: Vec<String>,
    /// Restore every seed a `sd archive --log` file recorded
    #[arg(long)]
    pub from_log: Option<std::path::PathBuf>,
    /// Seeds per update
    #[arg(long, default_value_t = 100)]
    pub batch: usize,
    /// Move them; without it, print the plan and move nothing
    #[arg(long)]
    pub execute: bool,
}

/// A cutover operation on an explicit local store and a copied JSONL board.
#[derive(Debug, Args)]
pub struct CutoverArgs {
    /// Operation; verify imports into an isolated in-memory store
    #[arg(value_parser = ["import", "export", "verify", "sync"])]
    pub operation: String,
    /// JSONL input (import/verify/sync) or output (export)
    #[arg(long)]
    pub file: String,
    /// Sync cursor file, bound to this store, graph and JSONL path
    #[arg(long)]
    pub base: Option<String>,
    /// Permit record removals proven against the common cursor
    #[arg(long)]
    pub allow_deletes: bool,
    /// Report would-change IDs and fields without changing any file or store
    #[arg(long)]
    pub dry_run: bool,
}

/// `sd export`.
#[derive(Debug, Args)]
pub struct ExportArgs {
    /// Pendant directory (default: configured dir), or github for GitHub Issues.
    #[arg(long, value_name = "DESTINATION")]
    pub to: Option<String>,
    #[command(flatten)]
    pub transfer: super::transfer::Args,
}

/// `sd import`.
#[derive(Debug, Args)]
pub struct ImportArgs {
    /// The pendant directory to read
    #[arg(required_unless_present = "from")]
    pub dir: Option<String>,
    /// External task manager (pendant import is unchanged when omitted).
    #[arg(long, value_enum)]
    pub from: Option<super::transfer::Provider>,
    #[command(flatten)]
    pub transfer: super::transfer::Args,
    /// Where the two disagree, take this side: pendant or store
    #[arg(long, value_parser = ["pendant", "store"])]
    pub prefer: Option<String>,
    /// Make the store exactly the pendant (removes seeds the pendant lacks)
    #[arg(long, conflicts_with = "prefer")]
    pub replace: bool,
}

/// `sd doctor`.
#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// Run only the cheap checks: skip validating the whole ledger against
    /// its shapes (reported as skipped, never as passed). br's --quick
    #[arg(long)]
    pub quick: bool,
    /// Run every check on a remote ledger too, which reads all of it from the
    /// server. Without it a remote doctor makes only existence checks and
    /// reports the rest as skipped. A local store is always read in full
    #[arg(long, conflicts_with = "quick")]
    pub full: bool,
    /// Print one JSON triage envelope for an agent (sd.doctor.triage.v1:
    /// summary, findings with a recommended command, counts). sd doctor
    /// never repairs, so it plans no actions. br's --robot-triage
    #[arg(long)]
    pub robot_triage: bool,
}

/// `sd sync`.
#[derive(Debug, Args)]
pub struct SyncArgs {
    /// Push only items changed locally since the last successful sync. Read
    /// those remote items for conflicts, without pulling remote-only changes.
    #[arg(long)]
    pub push_only: bool,
    /// The remote to sync with (default: [sync] remote)
    #[arg(long, value_name = "URL")]
    pub remote: Option<String>,
    /// Apply removals: seeds the last sync with this remote saw that one side
    /// no longer has. Refused by default, because it usually means the other
    /// side was reset or is a different store.
    #[arg(long)]
    pub allow_remote_deletes: bool,
    /// Show what a sync would do, and write nothing: no remote or local
    /// commit, no new sync base. Exits as the sync would (a conflict or a
    /// refused removal fails here too). br's --dry-run
    #[arg(long, conflicts_with = "status")]
    pub dry_run: bool,
    /// Show whether the local store and the remote agree (in-sync,
    /// local-ahead, remote-ahead, diverged or conflicted), and write nothing.
    /// Reports conflicts and refused removals instead of failing. br's --status
    #[arg(long)]
    pub status: bool,
}

/// `sd create`.
#[derive(Debug, Args, serde::Serialize)]
pub struct CreateArgs {
    /// Explicitly reject a near-duplicate candidate (repeat for each candidate)
    #[arg(long, requires = "because")]
    pub new_despite: Vec<String>,
    /// Why a new seed is distinct; recorded atomically with the candidate IDs
    #[arg(long, requires = "new_despite")]
    pub because: Option<String>,
    /// Refuse the create when a possible duplicate is found or the
    /// duplicate check is UNKNOWN (default: warn, record the hint, create)
    #[arg(long)]
    pub strict: bool,
    /// Record quipu:distinctFrom this seed, so the pair never re-hints (repeatable)
    #[arg(long = "distinct-from")]
    pub distinct_from: Vec<String>,

    /// Create every `## Title` item of a markdown file, in one transaction
    /// (br's bulk import; sections: Description, Notes, Design, Acceptance
    /// Criteria, Priority, Type, Assignee, Labels, Parent, Dependencies). br's --file
    #[arg(short = 'f', long = "file", value_name = "FILE", conflicts_with_all = [
        "title", "title_flag", "issue_type", "priority", "description", "status", "defer",
        "description_file", "reason", "assignee", "owner", "labels", "parent", "deps", "workflow_run",
        "step", "visit", "acceptance_criteria", "external_ref", "due", "estimate", "slug",
        "agent_context", "ephemeral", "unblocks", "default", "expires_at", "new_despite", "because",
    ])]
    pub file: Option<String>,
    /// Title (positional form)
    pub title: Option<String>,
    /// Title (flag form)
    #[arg(long = "title", value_name = "TITLE")]
    pub title_flag: Option<String>,
    /// task, bug, feature, epic, chore, docs, question, ask or ops (default task)
    #[arg(short = 't', long = "type")]
    pub issue_type: Option<String>,
    /// Item or epic this Ask unblocks
    #[arg(long)]
    pub unblocks: Option<String>,
    /// Declared fallback if the Ask is unanswered
    #[arg(long)]
    pub default: Option<String>,
    /// Ask expiry: RFC 3339 instant (or relative time)
    #[arg(long)]
    pub expires_at: Option<String>,
    /// 0-4 or P0-P4 (default 2)
    #[arg(short, long)]
    pub priority: Option<String>,
    /// Description
    #[arg(short, long, visible_alias = "body")]
    pub description: Option<String>,
    /// Initial status (open, in_progress, blocked, deferred or closed; default open)
    #[arg(short, long)]
    pub status: Option<String>,
    /// Close reason (required with --status closed)
    #[arg(long)]
    pub reason: Option<String>,
    /// Defer until: +1d, tomorrow, YYYY-MM-DD, RFC 3339 (status deferred)
    #[arg(long)]
    pub defer: Option<String>,
    /// Read the description from a file
    #[arg(long, value_name = "PATH")]
    pub description_file: Option<String>,
    /// Assignee
    #[arg(short, long)]
    pub assignee: Option<String>,
    /// Owner (usually an email)
    #[arg(long)]
    pub owner: Option<String>,
    /// Acceptance criteria. br's --acceptance-criteria
    #[arg(long, visible_alias = "acceptance", allow_hyphen_values = true)]
    pub acceptance_criteria: Option<String>,
    /// A reference to the same work elsewhere (a ticket, a URL)
    #[arg(long)]
    pub external_ref: Option<String>,
    /// Due date: +1d, tomorrow, YYYY-MM-DD or an RFC 3339 instant
    #[arg(long)]
    pub due: Option<String>,
    /// Time estimate in minutes
    #[arg(short = 'e', long)]
    pub estimate: Option<String>,
    /// Comma-separated labels
    #[arg(short, long)]
    pub labels: Option<String>,
    /// Parent seed; the new seed is minted as <parent>.<n>
    #[arg(long)]
    pub parent: Option<String>,
    /// Keep the seed out of the shared ledger: visible to every read here,
    /// never synced, exported or ready. br's --ephemeral. A shared seed
    /// cannot depend on an ephemeral one
    #[arg(long)]
    pub ephemeral: bool,
    /// Governing instructions for an agent working this seed: inline JSON,
    /// @path to a JSON file, or @path.yaml/.yml (normalized to JSON). "" leaves
    /// it unset. br's --agent-context
    #[arg(long, value_name = "JSON")]
    pub agent_context: Option<String>,
    /// Human-readable slug embedded in the id: <prefix>-<slug>-<hash>.
    /// Normalized to lowercase ASCII letters, digits and single hyphens,
    /// at most 48 characters; ignored with --parent
    #[arg(long)]
    pub slug: Option<String>,
    /// Comma-separated dependencies: <id> (blocks) or <type>:<id>
    #[arg(long)]
    pub deps: Option<String>,
    /// The shuttle workflow run that creates or drives this seed: a run IRI or
    /// a bare run id (becomes urn:shuttle:run:<id>)
    #[arg(long = "workflow-run", value_name = "RUN")]
    pub workflow_run: Option<String>,
    /// The workflow step creating this seed (needs --workflow-run). The id is
    /// derived from run, step and visit, so repeating the create returns the
    /// same seed instead of a duplicate
    #[arg(long, value_name = "STEP")]
    pub step: Option<String>,
    /// Which entry into --step this is, counting from 1 (default 1). A step the
    /// run enters again gets a new seed
    #[arg(long, value_name = "N")]
    pub visit: Option<u32>,
    /// Print what would be created without writing it
    #[arg(long)]
    pub dry_run: bool,
    /// Print only the new id
    #[arg(long)]
    pub silent: bool,
}

/// `sd show`.
#[derive(Debug, Args, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShowArgs {
    /// Read one exact ID and its comments from this remote project's operations log
    #[arg(long)]
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub operations_log: bool,
    /// Seed id(s)
    #[arg(required = true)]
    pub ids: Vec<String>,
    /// Recent comments to display (text and JSON default to 5).
    /// An explicit zero hides all comments, including in JSON.
    #[arg(long, conflicts_with = "all_comments")]
    #[serde(default)]
    pub comments_limit: Option<usize>,
    /// Display the complete comment history instead of folding older entries.
    #[arg(long)]
    #[serde(default)]
    pub all_comments: bool,
}

/// `sd list`.
#[derive(Debug, Args, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListArgs {
    /// Only this status (includes closed when you ask for closed)
    #[arg(short, long)]
    pub status: Option<String>,
    /// Only this type
    #[arg(short = 't', long = "type")]
    pub issue_type: Option<String>,
    /// Only this assignee
    #[arg(long)]
    pub assignee: Option<String>,
    /// Only unassigned seeds
    #[arg(long)]
    pub unassigned: bool,
    /// Only seeds with this label (repeatable; all must match)
    #[arg(short, long)]
    pub label: Vec<String>,
    /// Only this priority
    #[arg(short, long)]
    pub priority: Option<String>,
    /// Only this work lane: now, next, later, triage or icebox
    #[arg(long)]
    pub lane: Option<String>,
    /// Include closed seeds
    #[arg(short, long)]
    pub all: bool,
    /// Page size (default 50; 0 = all). The output says when it was cut short.
    #[arg(long)]
    pub limit: Option<usize>,
    /// priority (default), priority,rank, created, updated, id or title
    #[arg(long)]
    pub sort: Option<String>,
    /// Title contains this (case-insensitive)
    #[arg(long)]
    pub title_contains: Option<String>,
    /// Description contains this (case-insensitive)
    #[arg(long)]
    pub desc_contains: Option<String>,
    /// Notes contain this (case-insensitive)
    #[arg(long)]
    pub notes_contains: Option<String>,
    /// Only overdue seeds: due before now and not closed
    #[arg(long)]
    pub overdue: bool,
    /// Only seeds with ANY of these labels (repeatable)
    #[arg(long)]
    pub label_any: Vec<String>,
    /// Only priority >= this (0-4 or P0-P4)
    #[arg(long)]
    pub priority_min: Option<String>,
    /// Only priority <= this
    #[arg(long)]
    pub priority_max: Option<String>,
    /// Only these ids (repeatable)
    #[arg(long)]
    pub id: Vec<String>,
    /// Skip this many results (pagination)
    #[arg(long, default_value_t = 0)]
    pub offset: usize,
    /// Reverse the sort order
    #[arg(short, long)]
    pub reverse: bool,
    /// Include deferred seeds (hidden by default, as br does)
    #[arg(long)]
    pub deferred: bool,
    /// Only seeds with a defer-until field (including past or malformed dates)
    #[arg(long)]
    pub defer_until_present: bool,
    /// With --format csv: the columns, comma-separated (default id,title,status,priority,issue_type,assignee,created_at,updated_at)
    #[arg(long)]
    pub fields: Option<String>,
    /// Text layout: each seed's fields indented below it (br's --long)
    #[arg(long, conflicts_with_all = ["pretty", "tree"])]
    pub long: bool,
    /// Text layout: each seed's fields with tree connectors (br's --pretty)
    #[arg(long, conflicts_with = "tree")]
    pub pretty: bool,
    /// Text layout: children nested under their parents (br's --tree)
    #[arg(long)]
    pub tree: bool,
}

/// `sd search`.
#[derive(Debug, Args)]
pub struct SearchArgs {
    /// Terms in any order; double quotes preserve literal phrases
    pub query: String,
    /// Match any term instead of all terms
    #[arg(long)]
    pub any: bool,
    /// Search ids and comments too (single-flight admin read)
    #[arg(long)]
    pub full: bool,
    /// Only this status (includes closed when you ask for closed)
    #[arg(short, long)]
    pub status: Option<String>,
    /// Only this type
    #[arg(short = 't', long = "type")]
    pub issue_type: Option<String>,
    /// Only this assignee
    #[arg(long)]
    pub assignee: Option<String>,
    /// Only unassigned seeds
    #[arg(long)]
    pub unassigned: bool,
    /// Only seeds with this label (repeatable; all must match)
    #[arg(short, long)]
    pub label: Vec<String>,
    /// Only this priority
    #[arg(short, long)]
    pub priority: Option<String>,
    /// Only this work lane: now, next, later, triage or icebox
    #[arg(long)]
    pub lane: Option<String>,
    /// Include closed seeds
    #[arg(short, long)]
    pub all: bool,
    /// Page size (local: 50, 0 = all; remote: 20, maximum 100 matching identities)
    #[arg(long)]
    pub limit: Option<usize>,
    /// priority (default), priority,rank, created, updated, id or title
    #[arg(long)]
    pub sort: Option<String>,
    /// Title contains this (case-insensitive)
    #[arg(long)]
    pub title_contains: Option<String>,
    /// Description contains this (case-insensitive)
    #[arg(long)]
    pub desc_contains: Option<String>,
    /// Notes contain this (case-insensitive)
    #[arg(long)]
    pub notes_contains: Option<String>,
    /// Only overdue seeds: due before now and not closed
    #[arg(long)]
    pub overdue: bool,
    /// Only seeds with ANY of these labels (repeatable)
    #[arg(long)]
    pub label_any: Vec<String>,
    /// Only priority >= this (0-4 or P0-P4)
    #[arg(long)]
    pub priority_min: Option<String>,
    /// Only priority <= this
    #[arg(long)]
    pub priority_max: Option<String>,
    /// Only these ids (repeatable)
    #[arg(long)]
    pub id: Vec<String>,
    /// Skip this many results (pagination)
    #[arg(long, default_value_t = 0)]
    pub offset: usize,
    /// Reverse the sort order
    #[arg(short, long)]
    pub reverse: bool,
    /// Include deferred seeds (hidden by default, as br does)
    #[arg(long)]
    pub deferred: bool,
    /// With --format csv: the columns, comma-separated (default id,title,status,priority,issue_type,assignee,created_at,updated_at)
    #[arg(long)]
    pub fields: Option<String>,
    /// Text layout: each seed's fields indented below it (br's --long)
    #[arg(long, conflicts_with_all = ["pretty", "tree"])]
    pub long: bool,
    /// Text layout: each seed's fields with tree connectors (br's --pretty)
    #[arg(long, conflicts_with = "tree")]
    pub pretty: bool,
    /// Text layout: children nested under their parents (br's --tree)
    #[arg(long)]
    pub tree: bool,
}

/// `sd ready`.
#[derive(Debug, Args, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadyArgs {
    /// Replace active members with eligible bound hauls at the head member’s rank
    #[arg(long)]
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hauls: bool,
    /// Cut the list at N. Without it, ready is NOT truncated; with it, a
    /// truncated list says so on stderr.
    #[arg(long)]
    pub limit: Option<usize>,
    /// Only this assignee (bare --assignee means the current actor)
    #[arg(long, num_args = 0..=1, default_missing_value = "")]
    pub assignee: Option<String>,
    /// Only unassigned seeds
    #[arg(long)]
    pub unassigned: bool,
    /// Only seeds with this label (repeatable; all must match)
    #[arg(short, long)]
    pub label: Vec<String>,
    /// Only this type
    #[arg(short = 't', long = "type")]
    pub issue_type: Option<String>,
    /// Only this priority
    #[arg(short, long)]
    pub priority: Option<String>,
    /// Only children of this seed
    #[arg(long)]
    pub parent: Option<String>,
    /// With --parent: every descendant, not only direct children (refused without --parent)
    #[arg(short, long)]
    pub recursive: bool,
    /// Ready seeds anywhere beneath this seed (--parent <id> --recursive; cycle-safe)
    #[arg(long, conflicts_with = "parent")]
    pub epic: Option<String>,
    /// Only seeds with ANY of these labels (repeatable)
    #[arg(long)]
    pub label_any: Vec<String>,
    /// priority,rank (default), hybrid (P0/P1 first by age), priority or oldest
    #[arg(long)]
    pub sort: Option<String>,
    /// Also list deferred seeds (status deferred, or a defer date not yet reached)
    #[arg(long)]
    pub include_deferred: bool,
}

/// `sd blocked`.
#[derive(Debug, Args, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockedArgs {
    /// Page size (default 50; 0 = all). The output says when it was cut short.
    #[arg(long)]
    pub limit: Option<usize>,
    /// Only this type (repeatable: any of them)
    #[arg(short = 't', long = "type")]
    pub issue_type: Vec<String>,
    /// Only this priority (repeatable: any of them)
    #[arg(short, long)]
    pub priority: Vec<String>,
    /// Only seeds with this label (repeatable; all must match)
    #[arg(short, long)]
    pub label: Vec<String>,
    /// Text: each blocker with its title, priority and status (br's --detailed)
    #[arg(long)]
    pub detailed: bool,
    /// Only seeds whose gate has lapsed: back in `sd ready`, still marked blocked
    #[arg(long)]
    pub lapsed: bool,
}

/// `sd stale`.
#[derive(Debug, Args)]
pub struct StaleArgs {
    /// Minimum days since the last update
    #[arg(long, default_value_t = 30)]
    pub days: u32,
    /// Only this status (repeatable or comma-separated; closed only if named)
    #[arg(long)]
    pub status: Vec<String>,
}

/// `sd stats`.
#[derive(Debug, Args)]
pub struct StatsArgs {
    /// Add a breakdown by issue type
    #[arg(long)]
    pub by_type: bool,
    /// Add a breakdown by priority
    #[arg(long)]
    pub by_priority: bool,
    /// Add a breakdown by assignee
    #[arg(long)]
    pub by_assignee: bool,
    /// Add a breakdown by label
    #[arg(long)]
    pub by_label: bool,
    /// Include recent activity (the default; br's --activity)
    #[arg(long, conflicts_with = "no_activity")]
    pub activity: bool,
    /// Skip recent activity
    #[arg(long)]
    pub no_activity: bool,
    /// Recent-activity window in hours (default 24)
    #[arg(long, value_name = "HOURS", conflicts_with = "no_activity")]
    pub activity_hours: Option<u64>,
}

/// `sd q`.
#[derive(Debug, Args)]
pub struct QArgs {
    /// Title words (joined with spaces)
    #[arg(required = true)]
    pub title: Vec<String>,
    /// 0-4 or P0-P4 (default 2)
    #[arg(short, long)]
    pub priority: Option<String>,
    /// task, bug, feature, epic, chore, docs, question, ask or ops (default task)
    #[arg(short = 't', long = "type")]
    pub issue_type: Option<String>,
    /// Labels (repeatable; comma-separated allowed)
    #[arg(short, long)]
    pub labels: Vec<String>,
    /// Description
    #[arg(short, long, visible_alias = "body")]
    pub description: Option<String>,
    /// Parent seed
    #[arg(long)]
    pub parent: Option<String>,
    /// Time estimate in minutes
    #[arg(short = 'e', long)]
    pub estimate: Option<String>,
}

/// A br verb whose capability lives elsewhere in the stack: any arguments are
/// accepted so the pointer is printed instead of a usage error.
#[derive(Debug, Args)]
pub struct MappedArgs {
    /// Ignored
    #[arg(allow_hyphen_values = true)]
    pub rest: Vec<String>,
}

/// `sd graph`.
#[derive(Debug, Args)]
pub struct GraphArgs {
    /// The root seed (required unless --all)
    #[arg(required_unless_present = "all")]
    pub issue: Option<String>,
    /// Every open, in-progress or blocked seed, as connected components
    #[arg(long, conflicts_with = "issue")]
    pub all: bool,
    /// Walk what the seed waits on instead of what waits on it
    #[arg(long)]
    pub dependencies: bool,
    /// One line per seed
    #[arg(long)]
    pub compact: bool,
    /// Graphviz DOT (pipe to `dot -Tsvg`); overrides text and --json
    #[arg(long)]
    pub dot: bool,
}

/// `sd changelog`.
#[derive(Debug, Args)]
pub struct ChangelogArgs {
    /// Start: YYYY-MM-DD, an RFC 3339 instant, or +7d/+2w/+12h (the last span)
    #[arg(long, conflicts_with_all = ["since_tag", "since_commit"])]
    pub since: Option<String>,
    /// Start from a git tag's commit date
    #[arg(long, conflicts_with = "since_commit")]
    pub since_tag: Option<String>,
    /// Start from a git commit's date
    #[arg(long)]
    pub since_commit: Option<String>,
}

/// `sd lint`.
#[derive(Debug, Args)]
pub struct LintArgs {
    /// Seed id(s) to lint (default: open seeds)
    pub ids: Vec<String>,
    /// Only this type
    #[arg(short = 't', long = "type")]
    pub issue_type: Option<String>,
    /// Only this status (default open; "all" for every status)
    #[arg(short, long)]
    pub status: Option<String>,
}

/// `sd count`.
#[derive(Debug, Args)]
pub struct CountArgs {
    /// Group by status, priority, type, assignee or label
    #[arg(long)]
    pub by: Option<String>,
    /// Only this status
    #[arg(long)]
    pub status: Option<String>,
    /// Only this type
    #[arg(long = "type")]
    pub issue_type: Option<String>,
    /// Only this assignee
    #[arg(long)]
    pub assignee: Option<String>,
    /// Count closed seeds too
    #[arg(long)]
    pub include_closed: bool,
    /// Only this priority
    #[arg(long)]
    pub priority: Option<String>,
    /// Title contains this (case-insensitive)
    #[arg(long)]
    pub title_contains: Option<String>,
    /// Only unassigned seeds
    #[arg(long)]
    pub unassigned: bool,
    /// Group by status (the same as --by status)
    #[arg(long)]
    pub by_status: bool,
    /// Group by priority (the same as --by priority)
    #[arg(long)]
    pub by_priority: bool,
    /// Group by type (the same as --by type)
    #[arg(long)]
    pub by_type: bool,
    /// Group by assignee (the same as --by assignee)
    #[arg(long)]
    pub by_assignee: bool,
    /// Group by label (the same as --by label)
    #[arg(long)]
    pub by_label: bool,
}

/// `sd update`.
#[derive(Debug, Args, serde::Serialize)]
pub struct UpdateArgs {
    /// Seed id(s)
    #[arg(required = true)]
    pub ids: Vec<String>,
    /// Replace a non-empty description, notes, design, acceptance criteria or
    /// agent context with different content (refused without it; the same content, or
    /// filling an empty field, needs no --force). br's --force
    #[arg(long)]
    pub force: bool,
    /// New title
    #[arg(long)]
    pub title: Option<String>,
    /// New description
    #[arg(short, long, visible_alias = "body")]
    pub description: Option<String>,
    /// Read the new description from a file (`-` for stdin)
    #[arg(long, value_name = "PATH", conflicts_with = "description")]
    pub description_file: Option<String>,
    /// New type
    #[arg(short = 't', long = "type")]
    pub issue_type: Option<String>,
    /// Item or epic this Ask unblocks
    #[arg(long)]
    pub unblocks: Option<String>,
    /// Declared fallback if the Ask is unanswered
    #[arg(long)]
    pub default: Option<String>,
    /// Ask expiry: RFC 3339 instant (or relative time)
    #[arg(long)]
    pub expires_at: Option<String>,
    /// Replace ALL labels (repeatable; comma-separated allowed)
    #[arg(long, visible_alias = "labels")]
    pub set_labels: Vec<String>,
    /// Move under a new parent ("" detaches)
    #[arg(long)]
    pub parent: Option<String>,
    /// New notes
    #[arg(long)]
    pub notes: Option<String>,
    /// New design notes
    #[arg(long, allow_hyphen_values = true)]
    pub design: Option<String>,
    /// New agent context: inline JSON, @path (JSON), or @path.yaml/.yml.
    /// "" clears it. Replacing a non-empty one needs --force
    #[arg(long, value_name = "JSON")]
    pub agent_context: Option<String>,
    /// New acceptance criteria. br's --acceptance-criteria
    #[arg(long, visible_alias = "acceptance", allow_hyphen_values = true)]
    pub acceptance_criteria: Option<String>,
    /// New external reference ("" clears it)
    #[arg(long)]
    pub external_ref: Option<String>,
    /// Tick acceptance checklist items in place: 1-based numbers (1,4,5) or a
    /// text selector matching exactly one item (repeatable; no --force needed)
    #[arg(long, value_name = "ITEMS")]
    pub check_acceptance: Vec<String>,
    /// Untick acceptance checklist items in place; same selectors as
    /// --check-acceptance
    #[arg(long, value_name = "ITEMS")]
    pub uncheck_acceptance: Vec<String>,
    /// Append an unchecked item (`- [ ] TEXT`) to the acceptance checklist
    /// (repeatable)
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    pub add_acceptance: Vec<String>,
    /// New due date: +1d, tomorrow, YYYY-MM-DD or an RFC 3339 instant ("" clears it)
    #[arg(long)]
    pub due: Option<String>,
    /// Refuse if the single target has changed from this revision
    #[arg(long)]
    pub if_revision: Option<u64>,
    /// Close only if exactly these direct children exist and all are closed (JSON array of IDs)
    #[arg(long, value_name = "JSON", requires = "if_revision")]
    pub if_closed_children: Option<String>,
    /// Exact decimal rank (up to nine fractional digits); empty clears it
    #[arg(long, allow_hyphen_values = true, conflicts_with_all = ["before", "after"])]
    pub rank: Option<String>,
    /// Work lane: now, next, later, triage or icebox; empty clears it.
    /// Caps are configurable ([lanes]); entering a full lane is refused and
    /// names what could leave and the dispositions out
    #[arg(long)]
    pub lane: Option<String>,
    /// Why the item is iceboxed (required with --lane icebox)
    #[arg(long)]
    pub icebox_reason: Option<String>,
    /// When to review an iceboxed item: a date or an event (required with
    /// --lane icebox)
    #[arg(long)]
    pub icebox_review: Option<String>,
    /// Move before a ranked seed of the same priority
    #[arg(long, conflicts_with_all = ["rank", "after"])]
    pub before: Option<String>,
    /// Move after a ranked seed of the same priority
    #[arg(long, conflicts_with_all = ["rank", "before"])]
    pub after: Option<String>,
    /// New time estimate in minutes
    #[arg(long)]
    pub estimate: Option<String>,
    /// New owner (usually an email; "" clears it)
    #[arg(long)]
    pub owner: Option<String>,
    /// New status: open, hooked, in_progress, in_review, awaiting_acceptance, blocked, deferred or closed
    #[arg(short, long)]
    pub status: Option<String>,
    /// New priority
    #[arg(short, long)]
    pub priority: Option<String>,
    /// New assignee ("" clears it)
    #[arg(short, long)]
    pub assignee: Option<String>,
    /// Atomically claim: set assignee to the actor and status to in_progress,
    /// only if the seed is open, unclaimed and unblocked (exit 4 otherwise)
    #[arg(long)]
    pub claim: bool,
    /// Add a label (repeatable)
    #[arg(long)]
    pub add_label: Vec<String>,
    /// Remove a label (repeatable)
    #[arg(long)]
    pub remove_label: Vec<String>,
    /// Hide from ready until this date or instant ("" clears it)
    #[arg(long)]
    pub defer: Option<String>,
    /// The shuttle workflow run driving the seed ("" clears it)
    #[arg(long = "workflow-run", value_name = "RUN")]
    pub workflow_run: Option<String>,
    /// A comment committed with the change, in the same transaction
    #[arg(long)]
    pub transition_comment: Option<String>,
}

/// `sd close`.
#[derive(Debug, Args, serde::Serialize)]
pub struct CloseArgs {
    /// Seed id(s)
    #[arg(required = true)]
    pub ids: Vec<String>,
    /// Why: what landed and how you know. Closing without one warns.
    #[arg(short, long)]
    pub reason: Option<String>,
    /// How it ended: done (default), abandoned, superseded or failed. Stored
    /// as a field, so a workflow can branch on it without parsing the reason
    #[arg(long, value_name = "OUTCOME")]
    pub outcome: Option<String>,
    /// Close even if the seed still has open blockers
    #[arg(short, long)]
    pub force: bool,
    /// A comment committed with the change, in the same transaction
    #[arg(long)]
    pub transition_comment: Option<String>,
    /// After closing, list the seeds this close unblocked (one id only; br's
    /// --json shape then becomes {"closed": [...], "unblocked": [...]})
    #[arg(long)]
    pub suggest_next: bool,
}

/// `sd delete`.
#[derive(Debug, Args)]
pub struct DeleteArgs {
    /// Seed id(s)
    #[arg(required_unless_present = "from_file")]
    pub ids: Vec<String>,
    /// Also read ids from this file (`-` for stdin): one per line; blank lines
    /// and anything after `#` are ignored
    #[arg(long, value_name = "PATH")]
    pub from_file: Option<String>,
    /// Why (stored as the comment "Deleted: <reason>")
    #[arg(long, default_value = "delete")]
    pub reason: String,
    /// Delete dependents too, recursively
    #[arg(long, conflicts_with = "force")]
    pub cascade: bool,
    /// Delete even with dependents; they are left pointing at a tombstone,
    /// which never blocks
    #[arg(long)]
    pub force: bool,
    /// Show what would be deleted; write nothing
    #[arg(long)]
    pub dry_run: bool,
}

/// `sd reopen`.
#[derive(Debug, Args)]
pub struct ReopenArgs {
    /// Seed id(s)
    #[arg(required = true)]
    pub ids: Vec<String>,
    /// Why (stored as the comment "Reopened: <reason>")
    #[arg(short, long)]
    pub reason: Option<String>,
}

/// `sd defer`.
#[derive(Debug, Args)]
pub struct DeferArgs {
    /// Seed id(s)
    #[arg(required = true)]
    pub ids: Vec<String>,
    /// Until when: +30m, +2h, +1d, +1w, tomorrow, YYYY-MM-DD or an RFC 3339
    /// instant (none: deferred with no date)
    #[arg(long)]
    pub until: Option<String>,
    /// A comment committed with the change, in the same transaction
    #[arg(long)]
    pub transition_comment: Option<String>,
}

/// `sd undefer`.
#[derive(Debug, Args)]
pub struct UndeferArgs {
    /// Seed id(s)
    #[arg(required = true)]
    pub ids: Vec<String>,
    /// A comment committed with the change, in the same transaction
    #[arg(long)]
    pub transition_comment: Option<String>,
}

/// `sd epic ...`.
#[derive(Debug, Subcommand)]
pub enum EpicCommand {
    /// Every epic that is not closed, with child progress and eligibility
    Status {
        /// Only epics whose children are all closed
        #[arg(long)]
        eligible_only: bool,
    },
    /// Close every epic whose children are all closed
    CloseEligible {
        /// List what would be closed without writing
        #[arg(long)]
        dry_run: bool,
        /// A comment committed on each closed epic, in the same transaction
        #[arg(long)]
        transition_comment: Option<String>,
    },
}

/// `sd dupes ...`.
#[derive(Debug, Subcommand)]
pub enum DupesCommand {
    /// Resolve a hint: close <id> as a duplicate of <of>, or record them distinct
    Resolve {
        /// The hinted seed
        id: String,
        /// The seed it may duplicate
        of: String,
        /// Close <id> (outcome superseded) as a duplicate of <of>
        #[arg(long, conflicts_with = "distinct")]
        duplicate: bool,
        /// Record quipu:distinctFrom between them; the pair never re-hints
        #[arg(long)]
        distinct: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum HaulCommand {
    /// Create an ordered haul. Use --for-harness to select its budget.
    Create {
        title: String,
        members: Vec<String>,
        #[arg(long, value_parser=["claude","codex"])]
        for_harness: Option<String>,
        /// Context window in thousands of tokens
        #[arg(long)]
        window_k: Option<u32>,
        /// Estimates in member order, in thousands of tokens
        #[arg(long, value_delimiter = ',')]
        estimate_k: Vec<u32>,
    },
    /// Recheck the plan and record the starting job
    Start {
        id: String,
        #[arg(long)]
        job: String,
    },
    /// Close the haul and record the job result
    Finish {
        id: String,
        /// Starting job name, required unless a lead supplies --force
        #[arg(long)]
        job: Option<String>,
        #[arg(long,value_parser=["done","handed-off"])]
        state: String,
        #[arg(long, value_enum)]
        reason: Option<crate::haul::Reason>,
        #[arg(long)]
        actuals_file: Option<std::path::PathBuf>,
        /// Lead explanation for a failed job
        #[arg(long, value_name = "WHY")]
        force: Option<String>,
    },
    /// Show the plan and ordered members
    Show { id: String },
    /// Append a member before the haul starts
    Add {
        id: String,
        member: String,
        #[arg(long)]
        estimate_k: Option<u32>,
    },
    /// Remove a member and recheck the remaining plan
    Remove { id: String, member: String },
}

/// `sd dep` subcommands.
#[derive(Debug, Subcommand)]
pub enum DepCommand {
    /// Add a dependency: <issue> waits for <depends-on>; for epic children use create --parent
    Add {
        /// The dependent seed
        issue: String,
        /// The seed it depends on
        #[arg(required_unless_present = "blocker", conflicts_with = "blocker")]
        depends_on: Vec<String>,
        /// Exact Quipu IRI or unambiguous label
        #[arg(long)]
        blocker: Option<String>,
        /// Named graph containing the blocker (absent means ROOT)
        #[arg(long, requires = "blocker")]
        blocker_graph: Option<String>,
        /// Completion profile: closed, merged, published, exists or decided
        #[arg(long, requires = "blocker", conflicts_with = "ask")]
        done_when: Option<String>,
        /// Explicit read-only SPARQL ASK completion condition
        #[arg(long, requires = "blocker")]
        ask: Option<String>,
        /// blocks (default), related, parent-child or discovered-from
        #[arg(short = 't', long = "type", default_value = "blocks")]
        dep_type: String,
    },
    /// Remove a dependency
    Remove {
        /// The dependent seed
        issue: String,
        /// The seed it depended on
        #[arg(required_unless_present = "blocker", conflicts_with = "blocker")]
        depends_on: Option<String>,
        /// Exact external target IRI
        #[arg(long)]
        blocker: Option<String>,
        /// blocks (default), related, parent-child or discovered-from
        #[arg(short = 't', long = "type", default_value = "blocks")]
        dep_type: String,
    },
    /// List a seed's dependencies (down, the default) or dependents (up)
    List {
        /// The seed
        id: String,
        /// down: what it depends on; up: what depends on it
        #[arg(long, default_value = "down", value_parser = ["down", "up"])]
        direction: String,
        /// Only edges of this type (blocks, related, parent-child, discovered-from, in-haul)
        #[arg(short = 't', long = "type")]
        dep_type: Option<String>,
    },
}

/// `sd waits` subcommands.
#[derive(Debug, Subcommand)]
pub enum WaitsCommand {
    /// Wait on a pending CI run; an open or in-progress seed moves to in_review
    Start {
        /// The seed
        issue: String,
        /// The CI run's IRI
        #[arg(long)]
        resource: String,
        /// The pull request's IRI
        #[arg(long)]
        pr: String,
        /// The pull request head the run tests (40 hex)
        #[arg(long)]
        head: String,
        /// The graph describing the run and pull request
        #[arg(long = "resource-graph")]
        resource_graph: String,
        /// The workflow run that will report the result (default: the seed's)
        #[arg(long)]
        workflow_run: Option<String>,
    },
    /// Settle a wait from the run's result and a signed workflow transition
    Settle {
        /// The seed
        issue: String,
        /// The CI run's IRI
        #[arg(long)]
        resource: String,
        /// The signed transition's IRI
        #[arg(long)]
        event: String,
        /// The graph holding the transition
        #[arg(long)]
        event_graph: String,
        /// The graph registering signer keys
        #[arg(long)]
        identity_graph: String,
    },
    /// List waiting seeds, oldest wait first
    List {
        /// Only the seeds waiting on this resource
        #[arg(long)]
        resource: Option<String>,
    },
}

/// The persistent unlock reader and receipt contract.
#[derive(Debug, Subcommand)]
pub enum BlockersCommand {
    /// Read one retained event and receipt, independent of readiness
    Receipt {
        /// Seed owning the event
        issue: String,
        /// Stable event identity
        event_id: String,
    },
    /// Plan migration of exact active resume_when closed markers (one batch)
    Migrate {
        /// Explicitly read the plan without writing (the default)
        #[arg(long, conflicts_with = "execute")]
        dry_run: bool,
        /// Commit the validated plan in one revision-checked transaction
        #[arg(long)]
        execute: bool,
        /// Migrate blocked:* labels into typed blocks instead (dependency
        /// edges where the seed has them, else a gate rechecked at the date
        /// its notes name, or the migration instant)
        #[arg(long)]
        labels: bool,
    },
    /// Block a seed on a human or decision gate that lapses back to ready
    Gate {
        /// The seed
        issue: String,
        /// Who must act
        #[arg(long)]
        who: String,
        /// What is awaited
        #[arg(long)]
        reason: String,
        /// When the block lapses (ISO date or instant; default now + 7 days)
        #[arg(long)]
        recheck_at: Option<String>,
    },
    /// Remove a seed's gates (the awaited thing happened)
    Ungate {
        /// The seed
        issue: String,
    },
    /// Observe conditions once; unchanged observations make no write
    Reconcile {
        /// Reconcile only this seed (for a targeted reaction); omit for all seeds
        issue: Option<String>,
    },
    /// Persistent pending events for the shared notifier
    Events {
        /// Read only this seed's pending events; omit for all seeds
        issue: Option<String>,
    },
    /// Acknowledge an event using its retained delivery receipt
    Ack {
        /// Seed owning the event
        issue: String,
        /// Stable event identity returned by events
        event_id: String,
        /// Retained receipt from the shared delivery consumer
        #[arg(long)]
        receipt: String,
    },
}

/// `sd comments ...`.
#[derive(Debug, Subcommand, serde::Serialize)]
pub enum CommentsCommand {
    /// Add a comment to a seed
    Add {
        /// The seed
        id: String,
        /// Comment text (joined with spaces)
        text: Vec<String>,
        /// Read the text from a file
        #[arg(short, long)]
        file: Option<String>,
        /// Comment text (flag form)
        #[arg(short, long, visible_alias = "content")]
        message: Option<String>,
        /// Author (default: the actor)
        #[arg(long)]
        author: Option<String>,
        /// Suppress the split-and-link warning after splitting the work
        #[arg(long)]
        quiet_fence: bool,
    },
    /// List a seed's comments
    List {
        /// The seed
        id: String,
    },
}

/// `sd msg ...`: messages are not seeds; they never appear on the board.
#[derive(Debug, Subcommand)]
pub enum MsgCommand {
    /// Send one message into the window of its send time
    Send {
        /// Recipient
        #[arg(long)]
        to: String,
        /// Sender (default: the actor)
        #[arg(long)]
        from: Option<String>,
        /// note or alert
        #[arg(long, default_value = "note")]
        kind: String,
        /// Idempotence key: a resend with the same key names the same message
        #[arg(long)]
        key: Option<String>,
        /// A seed this message refers to (repeatable)
        #[arg(long)]
        about: Vec<String>,
        /// Message text (joined with spaces)
        text: Vec<String>,
        /// Message text (flag form)
        #[arg(short, long)]
        message: Option<String>,
        /// Read the text from a file
        #[arg(short, long)]
        file: Option<String>,
    },
    /// List messages, oldest first
    List {
        /// Only messages to this recipient
        #[arg(long)]
        to: Option<String>,
        /// Only messages not yet marked read
        #[arg(long)]
        unread: bool,
        /// How many ISO weeks back, including this one
        #[arg(long, default_value_t = 2)]
        weeks: u32,
        /// Include every registered local, unfrozen message window
        #[arg(long, conflicts_with = "weeks")]
        all_windows: bool,
        /// Hide messages older than this (7d, 36h, 90m; 0 = never expire).
        /// Default: SEEDS_MSG_TTL, then [msg] ttl, then 7d. Nothing is deleted.
        #[arg(long)]
        ttl: Option<String>,
        /// Also list or count expired messages (audit)
        #[arg(long, conflicts_with = "ttl")]
        include_expired: bool,
    },
    /// Bounded unread recipient inbox with a total count
    Inbox {
        #[arg(long)]
        to: String,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Live time scope (default: configured TTL); zero is not supported
        #[arg(long)]
        ttl: Option<String>,
    },
    /// Atomically acknowledge one message for its recipient
    Ack {
        id: String,
        #[arg(long)]
        to: String,
        /// Exact window returned by the inbox or send receipt
        #[arg(long)]
        window: String,
    },
    /// Count messages
    Count {
        /// Only messages to this recipient
        #[arg(long)]
        to: Option<String>,
        /// Only messages not yet marked read
        #[arg(long)]
        unread: bool,
        /// How many ISO weeks back, including this one
        #[arg(long, default_value_t = 2)]
        weeks: u32,
        /// Include every registered local, unfrozen message window
        #[arg(long, conflicts_with = "weeks")]
        all_windows: bool,
        /// Hide messages older than this (7d, 36h, 90m; 0 = never expire).
        /// Default: SEEDS_MSG_TTL, then [msg] ttl, then 7d. Nothing is deleted.
        #[arg(long)]
        ttl: Option<String>,
        /// Also list or count expired messages (audit)
        #[arg(long, conflicts_with = "ttl")]
        include_expired: bool,
    },
    /// Mark messages read (the first mark is kept; nothing is deleted)
    Read {
        /// Message ids (msg-...)
        #[arg(required = true)]
        ids: Vec<String>,
        /// How many ISO weeks back to look, including this one
        #[arg(long, default_value_t = 2)]
        weeks: u32,
        /// Include every registered local, unfrozen message window
        #[arg(long, conflicts_with = "weeks")]
        all_windows: bool,
    },
    /// Show one message by id
    Show {
        /// The message id (msg-...)
        id: String,
        /// How many ISO weeks back to look, including this one
        #[arg(long, default_value_t = 2)]
        weeks: u32,
        /// Include every registered local, unfrozen message window
        #[arg(long, conflicts_with = "weeks")]
        all_windows: bool,
    },
}

/// `sd label ...`. Same shapes as br: `label add <id...> <label>` or
/// `label add <id...> -l <label>`.
#[derive(Debug, Subcommand)]
pub enum LabelCommand {
    /// Add a label to one or more seeds
    Add {
        /// Seed id(s), then the label unless -l is given
        issues: Vec<String>,
        /// Label to add
        #[arg(short, long)]
        label: Option<String>,
    },
    /// Remove a label from one or more seeds
    Remove {
        /// Seed id(s), then the label unless -l is given
        issues: Vec<String>,
        /// Label to remove
        #[arg(short, long)]
        label: Option<String>,
    },
    /// List a seed's labels, or every label in use when no id is given
    List {
        /// The seed (optional)
        issue: Option<String>,
    },
    /// List every label in use, with how many seeds carry it
    ListAll,
    /// Rename a label on every seed that carries it
    Rename {
        /// Current label
        old_name: String,
        /// New label
        new_name: String,
    },
}

impl LabelCommand {
    /// Split `add`/`remove` arguments into (ids, label) the way br does: with
    /// -l every positional is an id; without it the last positional is the label.
    pub fn ids_and_label(
        issues: &[String],
        label: &Option<String>,
    ) -> Option<(Vec<String>, String)> {
        match label {
            Some(l) if !issues.is_empty() => Some((issues.to_vec(), l.clone())),
            None if issues.len() >= 2 => {
                let (last, ids) = issues.split_last()?;
                Some((ids.to_vec(), last.clone()))
            }
            _ => None,
        }
    }
}

impl Cli {
    /// Whether JSON output was asked for. A mapped verb accepts any arguments
    /// (so the pointer is printed instead of a usage error), which can swallow
    /// a trailing `--json`; it still counts.
    pub fn wants_json(&self) -> bool {
        self.json
            || self.result_json
            || self.format.as_deref() == Some("json")
            || match &self.command {
                Command::Query(a)
                | Command::Upgrade(a)
                | Command::Gate(a)
                | Command::Scheduler(a)
                | Command::Audit(a)
                | Command::RobotDocs(a) => a.rest.iter().any(|r| r == "--json" || r == "--robot"),
                _ => false,
            }
    }
}

impl Command {
    /// Whether the verb writes (and so takes the store's write lock).
    pub fn writes(&self) -> bool {
        match self {
            #[cfg(unix)]
            Command::AskSettle(a) => a.execute && !a.reconcile,
            #[cfg(unix)]
            Command::ReadStream { .. } | Command::ReadStreamQuery => false,
            Command::Cutover(a) => !a.dry_run && matches!(a.operation.as_str(), "import" | "sync"),
            Command::Archive(a) => a.execute,
            Command::Unarchive(a) => a.execute,
            Command::Q(_) => true,
            Command::DueBackfill { apply_plan, .. } => apply_plan.is_some(),
            Command::Rescope { dry_run, .. } => !dry_run,
            Command::Ack { .. } | Command::SpecReceiptAck { .. } => true,
            Command::Create(_)
            | Command::Update(_)
            | Command::Close(_)
            | Command::Reopen(_)
            | Command::Delete(_)
            | Command::Defer(_)
            | Command::Undefer(_) => true,
            Command::Haul { command } => !matches!(command, HaulCommand::Show { .. }),
            Command::Dep { command } => !matches!(command, DepCommand::List { .. }),
            Command::Dupes { command } => command.is_some(),
            Command::Blockers { command } => matches!(
                command,
                BlockersCommand::Ack { .. }
                    | BlockersCommand::Reconcile { .. }
                    | BlockersCommand::Gate { .. }
                    | BlockersCommand::Ungate { .. }
                    | BlockersCommand::Migrate { execute: true, .. }
            ),
            Command::Waits { command } => !matches!(command, WaitsCommand::List { .. }),
            Command::Epic { command } => {
                matches!(command, EpicCommand::CloseEligible { dry_run: false, .. })
            }
            Command::Comments { command } => matches!(command, CommentsCommand::Add { .. }),
            Command::Msg { command } => {
                matches!(command, MsgCommand::Send { .. } | MsgCommand::Read { .. })
            }
            Command::Label { command } => matches!(
                command,
                LabelCommand::Add { .. }
                    | LabelCommand::Remove { .. }
                    | LabelCommand::Rename { .. }
            ),
            Command::Export(a) if super::transfer::is_target(a.to.as_deref()) => a.transfer.execute,
            Command::Import(a) if a.from.is_some() => a.transfer.execute,
            Command::Import(_)
            | Command::Sync(_)
            | Command::MergeDriver(_)
            | Command::Init(_)
            | Command::MigrateProject => true,
            Command::Orphans { fix, .. } => *fix,
            Command::SpecEvents
            | Command::SpecChanges
            | Command::SpecQueryDefinition
            | Command::SpecReceipt { .. }
            | Command::SpecState { .. } => false,
            Command::Prime(_)
            | Command::Export(_)
            | Command::Completions(_)
            | Command::Version(_)
            | Command::Identity
            | Command::Where
            | Command::Doctor(_)
            | Command::Key { .. }
            | Command::Schema { .. }
            | Command::Capabilities { .. }
            | Command::Info(_)
            | Command::Config { .. }
            | Command::Show(_)
            | Command::List(_)
            | Command::Ready(_)
            | Command::Blocked(_)
            | Command::Stale(_)
            | Command::Lint(_)
            | Command::Changelog(_)
            | Command::History { .. }
            | Command::Graph(_)
            | Command::Stats(_)
            | Command::Query(_)
            | Command::Upgrade(_)
            | Command::Gate(_)
            | Command::Scheduler(_)
            | Command::Audit(_)
            | Command::RobotDocs(_)
            | Command::Search(_)
            | Command::Count(_) => false,
        }
    }

    /// The verb as a user typed it.
    pub fn name(&self) -> &'static str {
        match self {
            #[cfg(unix)]
            Command::AskSettle(_) => "ask-settle",
            #[cfg(unix)]
            Command::ReadStream { .. } => "read-stream",
            #[cfg(unix)]
            Command::ReadStreamQuery => "read-stream-query",
            Command::Prime(_) => "prime",
            Command::Cutover(_) => "cutover",
            Command::Archive(_) => "archive",
            Command::Unarchive(_) => "unarchive",
            Command::Create(_) => "create",
            Command::Rescope { .. } => "rescope",
            Command::Ack { .. } => "ack",
            Command::SpecEvents => "spec-events",
            Command::SpecChanges => "spec-changes",
            Command::SpecQueryDefinition => "spec-query-definition",
            Command::SpecState { .. } => "spec-state",
            Command::SpecReceipt { .. } => "spec-receipt",
            Command::SpecReceiptAck { .. } => "spec-receipt-ack",
            Command::DueBackfill { .. } => "due-backfill",
            Command::Show(_) => "show",
            Command::List(_) => "list",
            Command::Ready(_) => "ready",
            Command::Blocked(_) => "blocked",
            Command::Stale(_) => "stale",
            Command::Orphans { .. } => "orphans",
            Command::Lint(_) => "lint",
            Command::Changelog(_) => "changelog",
            Command::History { .. } => "history",
            Command::Graph(_) => "graph",
            Command::Stats(_) => "stats",
            Command::Q(_) => "q",
            Command::Query(_) => "query",
            Command::Upgrade(_) => "upgrade",
            Command::Gate(_) => "gate",
            Command::Scheduler(_) => "scheduler",
            Command::Audit(_) => "audit",
            Command::RobotDocs(_) => "robot-docs",
            Command::Search(_) => "search",
            Command::Count(_) => "count",
            Command::Update(_) => "update",
            Command::Dupes { command } => match command {
                None => "dupes",
                Some(DupesCommand::Resolve { .. }) => "dupes resolve",
            },
            Command::Close(_) => "close",
            Command::Reopen(_) => "reopen",
            Command::Delete(_) => "delete",
            Command::Defer(_) => "defer",
            Command::Undefer(_) => "undefer",
            Command::Epic { command } => match command {
                EpicCommand::Status { .. } => "epic status",
                EpicCommand::CloseEligible { .. } => "epic close-eligible",
            },
            Command::Haul { command } => match command {
                HaulCommand::Create { .. } => "haul create",
                HaulCommand::Show { .. } => "haul show",
                HaulCommand::Start { .. } => "haul start",
                HaulCommand::Finish { .. } => "haul finish",
                HaulCommand::Add { .. } => "haul add",
                HaulCommand::Remove { .. } => "haul remove",
            },
            Command::Dep { command } => match command {
                DepCommand::Add { .. } => "dep add",
                DepCommand::Remove { .. } => "dep remove",
                DepCommand::List { .. } => "dep list",
            },
            Command::Blockers { command } => match command {
                BlockersCommand::Receipt { .. } => "blockers receipt",
                BlockersCommand::Migrate { .. } => "blockers migrate",
                BlockersCommand::Reconcile { .. } => "blockers reconcile",
                BlockersCommand::Events { .. } => "blockers events",
                BlockersCommand::Ack { .. } => "blockers ack",
                BlockersCommand::Gate { .. } => "blockers gate",
                BlockersCommand::Ungate { .. } => "blockers ungate",
            },
            Command::Waits { command } => match command {
                WaitsCommand::Start { .. } => "waits start",
                WaitsCommand::Settle { .. } => "waits settle",
                WaitsCommand::List { .. } => "waits list",
            },
            Command::Comments { command } => match command {
                CommentsCommand::Add { .. } => "comments add",
                CommentsCommand::List { .. } => "comments list",
            },
            Command::Msg { command } => match command {
                MsgCommand::Send { .. } => "msg send",
                MsgCommand::List { .. } => "msg list",
                MsgCommand::Count { .. } => "msg count",
                MsgCommand::Show { .. } => "msg show",
                MsgCommand::Read { .. } => "msg read",
                MsgCommand::Inbox { .. } => "msg inbox",
                MsgCommand::Ack { .. } => "msg ack",
            },
            Command::Label { command } => match command {
                LabelCommand::Add { .. } => "label add",
                LabelCommand::Remove { .. } => "label remove",
                LabelCommand::List { .. } => "label list",
                LabelCommand::ListAll => "label list-all",
                LabelCommand::Rename { .. } => "label rename",
            },
            Command::Completions(_) => "completions",
            Command::Version(_) => "version",
            Command::Identity => "identity",
            Command::Where => "where",
            Command::Info(_) => "info",
            Command::Doctor(_) => "doctor",
            Command::Key { command } => match command {
                KeyCommand::Init { .. } => "key init",
                KeyCommand::Show => "key show",
            },
            Command::Schema { .. } => "schema",
            Command::Capabilities { .. } => "capabilities",
            Command::Config { command } => match command {
                ConfigCommand::List { .. } => "config list",
                ConfigCommand::Get { .. } => "config get",
                ConfigCommand::Path => "config path",
                ConfigCommand::Set { .. } => "config set",
                ConfigCommand::Delete { .. } => "config delete",
                ConfigCommand::Edit => "config edit",
            },
            Command::Init(_) => "init",
            Command::MigrateProject => "migrate-project",
            Command::Export(_) => "export",
            Command::Import(_) => "import",
            Command::Sync(_) => "sync",
            Command::MergeDriver(_) => "merge-driver",
        }
    }
}

/// Actionable replacements for common legacy command-line guesses.
pub fn usage_hint(error: &clap::Error) -> Option<&'static str> {
    let rendered = error.to_string();
    match error.kind() {
        clap::error::ErrorKind::ArgumentConflict if rendered.contains("--file") => Some(
            "--file imports a batch. For one title plus a body file, use: sd create <TITLE> --description-file <FILE>",
        ),
        clap::error::ErrorKind::InvalidSubcommand if rendered.contains("'comment'") => Some(
            "To add comment text, use: sd comments add <ID> --message <TEXT> (or --file <PATH>)",
        ),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    const CASES: &[(&[&str], &str, bool)] = &[
        (&["create", "a title", "-p", "1", "--json"], "create", true),
        (&["show", "s-1", "--json"], "show", false),
        (&["list", "--status", "open", "--limit", "0"], "list", false),
        (&["ready", "--json", "--limit", "5"], "ready", false),
        (&["count", "--by", "status"], "count", false),
        (&["orphans", "--details"], "orphans", false),
        (&["lint", "-t", "bug", "-s", "all"], "lint", false),
        (&["changelog", "--since", "+7d"], "changelog", false),
        (&["history", "s-1"], "history", false),
        (
            &["graph", "s-1", "--dependencies", "--compact"],
            "graph",
            false,
        ),
        (&["graph", "--all", "--dot"], "graph", false),
        (&["stats", "--by-type", "--by-label"], "stats", false),
        (&["status"], "stats", false),
        (&["q", "a", "quick", "one", "-p", "1"], "q", true),
        (&["query", "list", "--json"], "query", false),
        (&["upgrade"], "upgrade", false),
        (
            &["stale", "--days", "7", "--status", "open,in_progress"],
            "stale",
            false,
        ),
        (
            &["search", "lexer", "-a", "--limit", "0", "-l", "x"],
            "search",
            false,
        ),
        (
            &[
                "blocked", "-t", "bug", "-t", "task", "-p", "1", "--limit", "0",
            ],
            "blocked",
            false,
        ),
        (&["update", "s-1", "--claim", "--json"], "update", true),
        (&["close", "s-1", "--reason", "done"], "close", true),
        (&["reopen", "s-1", "-r", "not done"], "reopen", true),
        (
            &["delete", "s-1", "--cascade", "--reason", "dup"],
            "delete",
            true,
        ),
        (&["defer", "s-1", "s-2", "--until", "+1d"], "defer", true),
        (&["undefer", "s-1"], "undefer", true),
        (&["haul", "create", "Group", "a", "b"], "haul create", true),
        (&["haul", "show", "h"], "haul show", false),
        (
            &["haul", "start", "h", "--job", "runner"],
            "haul start",
            true,
        ),
        (
            &["haul", "finish", "h", "--job", "runner", "--state", "done"],
            "haul finish",
            true,
        ),
        (&["haul", "add", "h", "c"], "haul add", true),
        (&["haul", "remove", "h", "c"], "haul remove", true),
        (&["dep", "add", "s-1", "s-2"], "dep add", true),
        (&["dupes"], "dupes", false),
        (
            &["dupes", "resolve", "s-1", "s-2", "--distinct"],
            "dupes resolve",
            true,
        ),
        (&["epic", "status", "--eligible-only"], "epic status", false),
        (&["epic", "close-eligible"], "epic close-eligible", true),
        (
            &["epic", "close-eligible", "--dry-run"],
            "epic close-eligible",
            false,
        ),
        (
            &["dep", "remove", "s-1", "s-2", "-t", "related"],
            "dep remove",
            true,
        ),
        (
            &["dep", "list", "s-1", "--direction", "up"],
            "dep list",
            false,
        ),
        (
            &["comments", "add", "s-1", "hello", "--json"],
            "comments add",
            true,
        ),
        (&["comments", "list", "s-1"], "comments list", false),
        (&["label", "add", "s-1", "s-2", "l"], "label add", true),
        (&["label", "add", "s-1", "-l", "l"], "label add", true),
        (&["label", "remove", "s-1", "l"], "label remove", true),
        (&["label", "list", "s-1"], "label list", false),
        (&["label", "list"], "label list", false),
        (&["label", "list-all"], "label list-all", false),
        (&["label", "rename", "a", "b"], "label rename", true),
        (&["export", "--to", "p"], "export", false),
        (&["init", "--prefix", "ab"], "init", true),
        (&["version", "--short"], "version", false),
        (&["completions", "bash"], "completions", false),
        (&["where"], "where", false),
        (&["info"], "info", false),
        (&["doctor"], "doctor", false),
        (&["schema", "issue"], "schema", false),
        (
            &["capabilities", "--for", "comments add"],
            "capabilities",
            false,
        ),
        (&["config", "list"], "config list", false),
        (&["config", "get", "project.prefix"], "config get", false),
        (&["config", "unset", "x"], "config delete", false),
        (&["import", "p", "--prefer", "store"], "import", true),
        (&["sync"], "sync", true),
        (&["merge-driver", "o", "a", "b"], "merge-driver", true),
    ];

    fn parse(args: &[&str]) -> Cli {
        let mut argv = vec!["sd"];
        argv.extend_from_slice(args);
        Cli::try_parse_from(argv).expect("parses")
    }

    #[test]
    fn cli_definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn read_operations_use_the_command_except_during_create() {
        for (args, name, _) in CASES {
            let cli = parse(args);
            let _scope = super::super::command_context::Scope::new(&cli.command);
            let headers = super::super::provenance::read_declarations_from(|_| None, "health");
            let command = name.split_whitespace().next().unwrap();
            let expected = if command == "create" {
                "health"
            } else {
                command
            };
            assert_eq!(
                headers[1],
                ("X-Quipu-Operation", expected.to_owned()),
                "{args:?}"
            );
        }
    }

    #[test]
    fn every_verb_parses_with_its_name_and_write_class() {
        for (args, name, writes) in CASES {
            let cli = parse(args);
            assert_eq!(cli.command.name(), *name);
            assert_eq!(cli.command.writes(), *writes, "{name}");
        }
    }

    #[test]
    fn json_flag_is_accepted_on_every_verb() {
        for (args, _, _) in CASES {
            let mut with_json: Vec<&str> =
                args.iter().copied().filter(|a| *a != "--json").collect();
            with_json.push("--json");
            assert!(parse(&with_json).wants_json());
        }
    }

    #[test]
    fn help_and_version_work() {
        let err = Cli::try_parse_from(["sd", "--help"]).unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::DisplayHelp);
        assert!(err.to_string().contains("ready"));
        let err = Cli::try_parse_from(["sd", "ready", "--help"]).unwrap_err();
        assert!(
            err.to_string().contains("NOT truncated"),
            "ready's help must say it is not truncated by default"
        );
        let err = Cli::try_parse_from(["sd", "--version"]).unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::DisplayVersion);
    }

    #[test]
    fn unknown_verb_is_a_usage_error() {
        let err = Cli::try_parse_from(["sd", "frobnicate"]).unwrap_err();
        assert_eq!(err.exit_code(), 2);
    }

    #[test]
    fn store_and_quipu_flags_conflict() {
        let err = Cli::try_parse_from(["sd", "ready", "--store", "a.db", "--quipu", "http://x"])
            .unwrap_err();
        assert_eq!(err.exit_code(), 2);
    }

    #[test]
    fn label_arguments_split_like_br() {
        let v = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let split = LabelCommand::ids_and_label;
        assert_eq!(
            split(&v(&["s-1", "s-2", "l"]), &None),
            Some((v(&["s-1", "s-2"]), "l".into()))
        );
        assert_eq!(
            split(&v(&["s-1", "s-2"]), &Some("l".into())),
            Some((v(&["s-1", "s-2"]), "l".into()))
        );
        assert_eq!(split(&v(&["s-1"]), &None), None);
        assert_eq!(split(&[], &Some("l".into())), None);
    }

    #[test]
    fn robot_is_an_alias_of_json_on_every_verb() {
        for (args, _, _) in CASES {
            let mut with: Vec<&str> = args.iter().copied().filter(|a| *a != "--json").collect();
            with.push("--robot");
            assert!(parse(&with).wants_json(), "{args:?}");
        }
    }

    #[test]
    fn pin_flag_parses_as_a_transaction() {
        let cli = parse(&["show", "s-1", "--at", "42"]);
        assert_eq!(cli.legacy_tx(), Some(42));
        assert!(!cli.owner_read());
    }

    #[test]
    fn owner_pins_never_parse_as_legacy_transactions() {
        for value in [
            "owner-head",
            r#"{"store_id":"owner","log_epoch":"epoch","local_tx":42}"#,
        ] {
            let cli = parse(&["list", "--at", value]);
            assert!(cli.owner_read());
            assert_eq!(cli.legacy_tx(), None);
        }
        for value in [
            r#"{"local_tx":42}"#,
            r#"{"store_id":"owner","log_epoch":"epoch","local_tx":42,"tx":1}"#,
        ] {
            assert!(Cli::try_parse_from(["sd", "list", "--at", value]).is_err());
        }
    }
}
