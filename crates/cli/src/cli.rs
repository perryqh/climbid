//! The command line: every subcommand, flag and default, and nothing else.
//! Each command's work is in its own module (see `lib.rs`).

use clap::{Args, Parser, Subcommand};
use climbid_engine_store::accounts;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "climbid-engine", version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

// Parsed once at startup, so the size of `ServeArgs` doesn't matter.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
pub enum Command {
    /// Validate every sidecar in the annotations.
    Check(CheckArgs),
    /// Serve the web app and the identify API (POST /v1/identify, for scripts). API keys
    /// come from `CLIMBID_ENGINE_API_KEYS` (comma-separated) or --api-keys-file.
    Serve(ServeArgs),
    /// List or end sign-in sessions. Safe to run while `serve` is running.
    Sessions {
        /// The server's database (as for `serve`).
        #[arg(long, default_value = "climbid.db")]
        db: PathBuf,
        #[command(subcommand)]
        action: SessionsAction,
    },
    /// List invited people, or change their roles, from the server (super admins do
    /// the same on the web at /admin). Safe to run while `serve` is running.
    Users {
        /// The server's database (as for `serve`).
        #[arg(long, default_value = "climbid.db")]
        db: PathBuf,
        #[command(subcommand)]
        action: UsersAction,
    },
    /// Write a consistent copy of the SQLite database, safe while `serve` is
    /// running. DEST must not exist.
    BackupDb { src: PathBuf, dest: PathBuf },
    /// Work on the database file itself.
    Db {
        #[command(subcommand)]
        action: DbAction,
    },
    /// Move annotations between the database and the older folder layout.
    Annotations {
        #[command(subcommand)]
        action: AnnotationsAction,
    },
    /// Move every reference photo and its records (lines, faces, notes, rock
    /// pieces, suggestions, reports and the rest) into an archive folder, to start
    /// again with none, or put an archive back. Stop the server first.
    References {
        #[command(subcommand)]
        action: ReferencesAction,
    },
    /// Send a few of the server's own photos to a running server's identify API
    /// and check the answers: each reference photo must match its own wall.
    /// Staging runs it on each new build. Exit code 1 when one doesn't.
    IdentifyCheck(IdentifyCheckArgs),
    /// Serve the desk annotation tool for a folder of photos.
    Desk(DeskArgs),
    /// The operator's MCP server over stdio, for an AI agent such as Claude
    /// Code: run and explain identify, run the evals, see coverage and health,
    /// review the queues (docs/mcp.md). E.g.
    /// `claude mcp add climbid -- climbid-engine mcp --data <dir>`.
    Mcp(McpArgs),
}

#[derive(Subcommand)]
pub enum AnnotationsAction {
    /// Copy a folder of sidecars in the older layout (with .history/ and .desk/)
    /// into a new or empty database. The folder is left as it is.
    Import { folder: PathBuf, db: PathBuf },
    /// Write a database out in the older folder layout, to read or diff. The
    /// folder must be empty or not exist yet.
    Export { db: PathBuf, folder: PathBuf },
}

#[derive(Subcommand)]
pub enum ReferencesAction {
    /// Move them all into TO, a new folder on the same filesystem as the photos,
    /// with a full copy of the database. People, roles, invites, metrics, the
    /// climb data pack and photos kept from Identify stay.
    Archive {
        /// The server's database (as for `serve`).
        #[arg(long, default_value = "climbid.db")]
        db: PathBuf,
        /// As for `serve`.
        #[arg(long)]
        photos: PathBuf,
        /// As for `serve`.
        #[arg(long)]
        captures: Option<PathBuf>,
        /// As for `serve`: its suggestions/ and reports/ move.
        #[arg(long)]
        keep_dir: Option<PathBuf>,
        #[arg(long)]
        to: PathBuf,
    },
    /// Put the archive in FROM back where it came from. The server must have no
    /// reference photos of its own.
    Restore {
        /// The server's database (as for `serve`).
        #[arg(long, default_value = "climbid.db")]
        db: PathBuf,
        #[arg(long)]
        from: PathBuf,
    },
}

#[derive(Subcommand)]
pub enum DbAction {
    /// Merge the older separate files in FROM (accounts.db, annotations.db,
    /// suggestions.db, reports.db, metrics.db) into a new database at TO, where
    /// every record that names a person points at a users row. TO must not
    /// exist; the old files are left as they are. `serve --merge-from` does the
    /// same on its first start.
    Merge {
        #[arg(long)]
        from: PathBuf,
        #[arg(long)]
        to: PathBuf,
    },
}

#[derive(Subcommand)]
pub enum SessionsAction {
    /// Live sessions per email, most recently used first (counting sessions idle
    /// longer than the default limit as ended).
    List,
    /// End every session of an email, on every device (for a lost phone or a
    /// leaked token). The account can sign in again while its email is invited.
    Revoke { email: String },
    /// Open a session for an invited crag admin or super admin and print its
    /// token once, for the operator's MCP endpoint (`serve --mcp`):
    /// `Authorization: Bearer <token>`. It lasts as a web session does, and
    /// `revoke` ends it.
    New { email: String },
}

#[derive(Subcommand)]
pub enum UsersAction {
    /// Everyone invited, with their role.
    List,
    /// Invite an email, or change its role: `super_admin`, `crag_admin` or regular.
    Set { email: String, role: accounts::Role },
    /// Set the crags a crag admin may change: `OpenBeta` area ids, or `*` for all.
    /// No ids: none.
    Crags { email: String, areas: Vec<String> },
    /// Remove an email: it can't sign in, and its sessions end.
    Remove { email: String },
}

#[derive(Args)]
pub struct CheckArgs {
    /// The database (climbid.db), or a folder holding <photo-id>.json sidecars.
    pub annotations: PathBuf,
    /// Photo folder, to check each sidecar's size and hash against its photo.
    #[arg(long)]
    pub photos: Option<PathBuf>,
    /// climbid-data pack.db, to check climb IDs.
    #[arg(long)]
    pub pack: Option<PathBuf>,
    /// Print issues as JSON instead of text.
    #[arg(long)]
    pub json: bool,
}

// Each bool is its own command-line switch, not a state.
#[allow(clippy::struct_excessive_bools)]
#[derive(Args)]
pub struct ServeArgs {
    /// Reference photo folder (as for `desk`).
    #[arg(long)]
    pub photos: PathBuf,
    /// The one SQLite file the server keeps: people, their roles and sessions,
    /// the sidecars and their history, the desk's records, suggestions,
    /// reports and identify counters. Created if missing.
    #[arg(long, default_value = "climbid.db")]
    pub db: PathBuf,
    /// A folder holding the older separate files (accounts.db, annotations.db,
    /// suggestions.db, reports.db, metrics.db). They are merged into --db once,
    /// when --db doesn't exist yet, and left as they are.
    #[arg(long)]
    pub merge_from: Option<PathBuf>,
    /// A folder of sidecars in the older layout, imported into --db once
    /// when it has no annotations yet. The folder is left as it is.
    #[arg(long)]
    pub import_annotations: Option<PathBuf>,
    /// Where reference features are cached between runs.
    #[arg(long, default_value = "target/feature-cache")]
    pub cache: PathBuf,
    /// Skip references farther than this from the photo's GPS, in metres.
    #[arg(long, default_value_t = climbid_engine_matcher::identify::RADIUS_M)]
    pub radius: f64,
    /// File of API keys, one per line (# comments allowed).
    #[arg(long)]
    pub api_keys_file: Option<PathBuf>,
    /// File of keys for batch jobs (the nightly rock pieces), one per
    /// line; also `CLIMBID_ENGINE_BATCH_KEYS` (comma-separated). They open only
    /// /v1/batch/..., which reads reference photos. Skipped with a note if the
    /// file doesn't exist (deploy/setup-batch-key.sh makes it).
    #[arg(long)]
    pub batch_keys_file: Option<PathBuf>,
    /// Where to keep photos whose request opted in (`keep_photo=true`), with a consent
    /// record each. Without it no photo is ever written.
    #[arg(long)]
    pub keep_dir: Option<PathBuf>,
    /// Identifications allowed to run at once; more get 503 busy.
    #[arg(long, default_value_t = 2)]
    pub max_inflight: usize,
    /// Google OAuth web client ID that sign-in ID tokens must be issued for
    /// (repeat for more than one). Turns on sign-in for the web app.
    #[arg(long)]
    pub google_client_id: Vec<String>,
    /// Emails to invite with Google sign-in, one per line (# comments allowed).
    /// Only adds people not yet in --db, as regular; after that, super
    /// admins manage people at /admin (or `climbid-engine users`).
    #[arg(long)]
    pub allowed_emails: Option<PathBuf>,
    /// Emails from --allowed-emails to add as crag admins (desk and capture), one
    /// per line. Only adds people not yet in --db; while nobody is a
    /// super admin, these become super admins instead.
    #[arg(long)]
    pub editors: Option<PathBuf>,
    /// Origin the web app is served from, e.g. <https://climbid.app> (repeat for
    /// more). Turns on the web pages; needs Google sign-in.
    #[arg(long)]
    pub web_origin: Vec<String>,
    /// climbid-data pack.db for the web desk's climb list and ID checks. Skipped
    /// with a note if the file doesn't exist.
    #[arg(long)]
    pub pack: Option<PathBuf>,
    /// Where climbid-data's pack releases are listed. Super admins check it and
    /// install a newer pack in place of --pack from the Health page, without a
    /// restart. Needs --pack and the web app.
    #[arg(long, default_value = climbid_engine_server::pack_update::DEFAULT_RELEASES_URL)]
    pub pack_releases_url: String,
    /// Which pack's releases to install: tags start with "<pack id>-".
    #[arg(long, default_value = climbid_engine_server::pack_update::DEFAULT_PACK_ID)]
    pub pack_id: String,
    /// Turns off installing packs from the Health page.
    #[arg(long)]
    pub no_pack_updates: bool,
    /// Folder for reference photos taken on the web capture page, laid out like
    /// a field export. Read alongside --photos. Ignored without the web app.
    #[arg(long)]
    pub captures: Option<PathBuf>,
    /// File holding a Resend API key (<https://resend.com>). Turns on "Email me a
    /// sign-in link" on the web sign-in pages; needs the web app.
    #[arg(long)]
    pub mail_api_key_file: Option<PathBuf>,
    /// Who sign-in emails come from, on a domain verified at Resend.
    #[arg(long, default_value = "ClimbID <signin@climbid.app>")]
    pub mail_from: String,
    /// Hour (UTC, 0 to 23) crag admins get a daily email about new suggested
    /// lines and reports in their crags; needs --mail-api-key-file. Each can
    /// turn it off. Pass --no-digest to send none.
    #[arg(long, default_value_t = climbid_engine_server::digest::DEFAULT_HOUR_UTC,
          value_parser = clap::value_parser!(u32).range(0..24))]
    pub digest_hour: u32,
    /// Send no daily digest emails.
    #[arg(long)]
    pub no_digest: bool,
    /// File holding an Anthropic API key (<https://console.anthropic.com>).
    /// Turns on "Ask what went wrong" after Identify finds no wall: the photo
    /// goes to a Claude model once for advice, and isn't kept. Needs the web app.
    #[arg(long)]
    pub coach_api_key_file: Option<PathBuf>,
    /// The Claude model that coaches. Its price must be known to the server, for
    /// the spend cap.
    #[arg(long, default_value = climbid_engine_server::coach::DEFAULT_MODEL)]
    pub coach_model: String,
    /// Coaching answers each account may get in any 24 hours.
    #[arg(long, default_value_t = 5)]
    pub coach_per_day: u32,
    /// Dollars all coaching together may cost in a calendar month (UTC). Once
    /// the next answer could pass it, coaching rests until the 1st.
    #[arg(long, default_value_t = 2.0)]
    pub coach_monthly_usd: f64,
    /// This is a staging copy, not the real thing: the web app shows a Staging
    /// badge, and Field Mode may use a pretend location, which the real
    /// server refuses so test photos can't join the real reference set.
    #[arg(long)]
    pub staging: bool,
    /// Who may download crags to identify on the phone with no signal
    /// (issue 167): off, super-admins or everyone (every signed-in account).
    #[arg(long, value_enum, default_value_t = Rollout::Off)]
    pub offline_identify: Rollout,
    /// Days a sign-in session may go unused before it ends.
    #[arg(long, default_value_t = accounts::SESSION_MAX_IDLE.as_secs() / 86_400,
          value_parser = clap::value_parser!(u64).range(1..=3650))]
    pub session_max_idle_days: u64,
    /// Days a sign-in session lasts from sign-in, however often it's used.
    #[arg(long, default_value_t = accounts::SESSION_MAX_AGE.as_secs() / 86_400,
          value_parser = clap::value_parser!(u64).range(1..=3650))]
    pub session_max_age_days: u64,
    /// Refuse photo uploads (captures, suggestions, kept and report photos)
    /// when the disk has less than this many MB free. 0: never refuse.
    #[arg(long, default_value_t = climbid_engine_store::storage::MIN_FREE_MB)]
    pub min_free_mb: u64,
    /// Days an opted-in identify photo stays in --keep-dir. Also the most any
    /// report photo is kept.
    #[arg(long, default_value_t = climbid_engine_store::storage::KEEP_DAYS,
          value_parser = clap::value_parser!(u64).range(1..=3650))]
    pub keep_days: u64,
    /// Days a report's photo stays once the report is resolved.
    #[arg(long, default_value_t = climbid_engine_store::storage::REPORT_PHOTO_DAYS,
          value_parser = clap::value_parser!(u64).range(0..=3650))]
    pub report_photo_days: u64,
    /// Requests each API key may make per hour, after a burst of 10. 0: no limit.
    #[arg(long, default_value_t = 120)]
    pub rate_per_hour: u32,
    /// Serve the operator's MCP tools at /mcp over streamable HTTP, for crag
    /// admins and super admins with a session token (docs/mcp.md). Needs
    /// Google sign-in. Off by default.
    #[arg(long)]
    pub mcp: bool,
    #[arg(long, default_value = "127.0.0.1")]
    pub host: String,
    #[arg(long, default_value_t = 8080)]
    pub port: u16,
}

#[derive(Args)]
pub struct McpArgs {
    /// The folder `serve` uses: photos/, climbid.db, and pack.db, captures/,
    /// kept/ and cache/ when there (on the server, /srv/climbid-engine).
    #[arg(long)]
    pub data: PathBuf,
    /// Reference photo folder, instead of <data>/photos.
    #[arg(long)]
    pub photos: Option<PathBuf>,
    /// The server's database, instead of <data>/climbid.db.
    #[arg(long)]
    pub db: Option<PathBuf>,
    /// climbid-data pack.db, instead of <data>/pack.db.
    #[arg(long)]
    pub pack: Option<PathBuf>,
    /// Feature cache, instead of <data>/cache.
    #[arg(long)]
    pub cache: Option<PathBuf>,
    /// Web capture photos, instead of <data>/captures.
    #[arg(long)]
    pub captures: Option<PathBuf>,
    /// Opted-in photos (suggestions' are in suggestions/), instead of <data>/kept.
    #[arg(long)]
    pub keep_dir: Option<PathBuf>,
    /// Where `eval-identify` reports (report-*.md) are, for the newest one.
    #[arg(long, default_value = "eval")]
    pub eval: PathBuf,
    /// Skip references farther than this from the photo's location, in metres.
    #[arg(long, default_value_t = climbid_engine_matcher::identify::RADIUS_M)]
    pub radius: f64,
    /// Your invited email: scopes coverage and the review queues to your crags,
    /// and is who approves or rejects. Without it, read everything, write nothing.
    #[arg(long = "as", value_name = "EMAIL")]
    pub operator: Option<String>,
    /// Turn on the write tools (approve and reject suggestions). Needs --as with
    /// the crag admin role on the suggestion's crag.
    #[arg(long)]
    pub allow_writes: bool,
}

#[derive(Args)]
pub struct DeskArgs {
    /// Photo folder: a climbid field dump with inventory.json, or any folder of JPEGs.
    pub photos: PathBuf,
    /// SQLite file where sidecars are read and written. Created if missing.
    /// For a folder of sidecars, run `annotations import` first.
    #[arg(long, default_value = "climbid.db")]
    pub annotations: PathBuf,
    /// climbid-data pack.db for the climb list and ID checks.
    #[arg(long)]
    pub pack: Option<PathBuf>,
    /// Address to listen on. Use 0.0.0.0 to reach it from a tablet on the same network.
    #[arg(long, default_value = "127.0.0.1")]
    pub host: String,
    #[arg(long, default_value_t = 8787)]
    pub port: u16,
}

/// `--offline-identify`: [`climbid_engine_server::serve::Rollout`] on the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Rollout {
    Off,
    SuperAdmins,
    Everyone,
}

impl From<Rollout> for climbid_engine_server::serve::Rollout {
    fn from(p: Rollout) -> Self {
        match p {
            Rollout::Off => Self::Off,
            Rollout::SuperAdmins => Self::SuperAdmins,
            Rollout::Everyone => Self::Everyone,
        }
    }
}

#[derive(Args)]
pub struct IdentifyCheckArgs {
    /// The running server, e.g. `http://127.0.0.1:8091`.
    #[arg(long)]
    pub url: String,
    /// The server's database. Read from a snapshot, so safe while it runs.
    #[arg(long)]
    pub db: PathBuf,
    /// The server's reference photo folder (its --photos).
    #[arg(long)]
    pub photos: PathBuf,
    /// The server's capture folder (its --captures), whose photos can be references too.
    #[arg(long)]
    pub captures: Option<PathBuf>,
    /// A file whose first line is one of the server's API keys (identify needs
    /// a key or a session for a photo).
    #[arg(long)]
    pub api_key_file: PathBuf,
    /// Reference photos to try, one per wall first.
    #[arg(long, default_value_t = 5)]
    pub references: usize,
    /// Gold test photos to try (reported, not a gate).
    #[arg(long, default_value_t = 5)]
    pub gold: usize,
}
