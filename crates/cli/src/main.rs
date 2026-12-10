//! `climbid-engine`: tools for climbid-engine's reference photos.
//!
//! - `climbid-engine check <annotations>`: validate route-line sidecars.
//! - `climbid-engine backup-db <src> <dest>`: copy a database while the server runs.
//! - `climbid-engine annotations import|export`: move annotations between the
//!   database and the older folder layout.
//! - `climbid-engine desk <photos>`: draw route lines in the browser.
//! - `climbid-engine eval-lines <photos>`: project each photo's lines onto the others and score them.
//! - `climbid-engine identify <photo>`: find which reference photo a new photo shows and draw its lines.
//! - `climbid-engine eval-identify <photos>`: measure false matches and answer rate.
//! - `climbid-engine serve`: the web app at climbid.app and the identify API (`POST /v1/identify`).
//! - `climbid-engine sessions list|revoke`: see and end sign-in sessions.
//! - `climbid-engine users list|set|remove`: see and change who is invited, and their roles.

mod check;

use climbid_engine_server::{auth, capture, desk, reports, serve, suggest, web};

use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "climbid-engine", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

// Parsed once at startup, so the size of `Serve` doesn't matter.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
enum Command {
    /// Validate every sidecar in the annotations.
    Check {
        /// The database (climbid.db), or a folder holding <photo-id>.json sidecars.
        annotations: PathBuf,
        /// Photo folder, to check each sidecar's size and hash against its photo.
        #[arg(long)]
        photos: Option<PathBuf>,
        /// climbid-data pack.db, to check climb IDs.
        #[arg(long)]
        pack: Option<PathBuf>,
        /// Print issues as JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Project every annotated photo's lines onto the other photos of the same rock and
    /// score them against the lines drawn there. Writes report.md, report.json and overlays.
    EvalLines {
        /// Photo folder (as for `desk`).
        photos: PathBuf,
        /// The database (climbid.db), or a folder of <photo-id>.json sidecars (read-only).
        #[arg(long, default_value = "climbid.db")]
        annotations: PathBuf,
        /// Output folder.
        #[arg(long, default_value = "eval-lines")]
        out: PathBuf,
        /// Score only the gold test set: reference photos' lines projected onto
        /// held-out test photos, against the test lines a person drew.
        #[arg(long)]
        gold: bool,
    },
    /// Identify the wall in a photo: match it against the annotated reference photos taken
    /// nearby and draw their route lines onto it. Writes identify.json and overlay.jpg.
    Identify {
        /// The new photo (JPEG).
        photo: PathBuf,
        /// Reference photo folder (as for `desk`).
        #[arg(long)]
        photos: PathBuf,
        /// The database (climbid.db), or a folder of <photo-id>.json sidecars (read-only).
        #[arg(long, default_value = "climbid.db")]
        annotations: PathBuf,
        /// Where reference features are cached between runs.
        #[arg(long, default_value = "target/feature-cache")]
        cache: PathBuf,
        /// Skip references farther than this from the photo's GPS, in metres.
        #[arg(long, default_value_t = climbid_engine_matcher::identify::RADIUS_M)]
        radius: f64,
        /// Use the photo's own sidecar as a reference too (by default a photo is held out
        /// from its own identification, so reference photos can be used as tests).
        #[arg(long)]
        include_self: bool,
        /// Output folder.
        #[arg(long, default_value = "identify")]
        out: PathBuf,
    },
    /// Measure identify's precision and answer rate: on reference photos held out, on
    /// the same photos with their whole rock held out, on labelled field photos and on
    /// a folder of negative photos. Writes report.md and report.json.
    EvalIdentify {
        /// Reference photo folder (as for `desk`).
        photos: PathBuf,
        /// The database (climbid.db), or a folder of <photo-id>.json sidecars (read-only).
        #[arg(long, default_value = "climbid.db")]
        annotations: PathBuf,
        /// labels.json: which references' rock each unannotated field photo shows.
        #[arg(long)]
        labels: Option<PathBuf>,
        /// Folder of JPEGs that show no reference rock (scripts/fetch_negatives.sh).
        #[arg(long)]
        negatives: Option<PathBuf>,
        /// Where features are cached between runs.
        #[arg(long, default_value = "target/feature-cache")]
        cache: PathBuf,
        #[arg(long, default_value_t = climbid_engine_matcher::identify::RADIUS_M)]
        radius: f64,
        /// Output folder.
        #[arg(long, default_value = "eval-identify")]
        out: PathBuf,
    },
    /// Serve the web app and the identify API (POST /v1/identify, for scripts). API keys
    /// come from CLIMBID_ENGINE_API_KEYS (comma-separated) or --api-keys-file.
    Serve {
        /// Reference photo folder (as for `desk`).
        #[arg(long)]
        photos: PathBuf,
        /// The one SQLite file the server keeps: people, their roles and sessions,
        /// the sidecars and their history, the desk's records, suggestions,
        /// reports and identify counters. Created if missing.
        #[arg(long, default_value = "climbid.db")]
        db: PathBuf,
        /// A folder holding the older separate files (accounts.db, annotations.db,
        /// suggestions.db, reports.db, metrics.db). They are merged into --db once,
        /// when --db doesn't exist yet, and left as they are.
        #[arg(long)]
        merge_from: Option<PathBuf>,
        /// A folder of sidecars in the older layout, imported into --db once
        /// when it has no annotations yet. The folder is left as it is.
        #[arg(long)]
        import_annotations: Option<PathBuf>,
        /// Where reference features are cached between runs.
        #[arg(long, default_value = "target/feature-cache")]
        cache: PathBuf,
        /// Skip references farther than this from the photo's GPS, in metres.
        #[arg(long, default_value_t = climbid_engine_matcher::identify::RADIUS_M)]
        radius: f64,
        /// File of API keys, one per line (# comments allowed).
        #[arg(long)]
        api_keys_file: Option<PathBuf>,
        /// File of keys for batch jobs (the home box's nightly rock pieces), one per
        /// line; also CLIMBID_ENGINE_BATCH_KEYS (comma-separated). They open only
        /// /v1/batch/..., which reads reference photos. Skipped with a note if the
        /// file doesn't exist (deploy/setup-batch-key.sh makes it).
        #[arg(long)]
        batch_keys_file: Option<PathBuf>,
        /// Where to keep photos whose request opted in (keep_photo=true), with a consent
        /// record each. Without it no photo is ever written.
        #[arg(long)]
        keep_dir: Option<PathBuf>,
        /// Identifications allowed to run at once; more get 503 busy.
        #[arg(long, default_value_t = 2)]
        max_inflight: usize,
        /// Google OAuth web client ID that sign-in ID tokens must be issued for
        /// (repeat for more than one). Turns on sign-in for the web app.
        #[arg(long)]
        google_client_id: Vec<String>,
        /// Emails to invite with Google sign-in, one per line (# comments allowed).
        /// Only adds people not yet in --db, as regular; after that, super
        /// admins manage people at /admin (or `climbid-engine users`).
        #[arg(long)]
        allowed_emails: Option<PathBuf>,
        /// Emails from --allowed-emails to add as crag admins (desk and capture), one
        /// per line. Only adds people not yet in --db; while nobody is a
        /// super admin, these become super admins instead.
        #[arg(long)]
        editors: Option<PathBuf>,
        /// Origin the web app is served from, e.g. https://climbid.app (repeat for
        /// more). Turns on the web pages; needs Google sign-in.
        #[arg(long)]
        web_origin: Vec<String>,
        /// climbid-data pack.db for the web desk's climb list and ID checks. Skipped
        /// with a note if the file doesn't exist.
        #[arg(long)]
        pack: Option<PathBuf>,
        /// Folder for reference photos taken on the web capture page, laid out like
        /// a field export. Read alongside --photos. Ignored without the web app.
        #[arg(long)]
        captures: Option<PathBuf>,
        /// File holding a Resend API key (https://resend.com). Turns on "Email me a
        /// sign-in link" on the web sign-in pages; needs the web app.
        #[arg(long)]
        mail_api_key_file: Option<PathBuf>,
        /// Who sign-in emails come from, on a domain verified at Resend.
        #[arg(long, default_value = "ClimbID <signin@climbid.app>")]
        mail_from: String,
        /// Hour (UTC, 0 to 23) crag admins get a daily email about new suggested
        /// lines and reports in their crags; needs --mail-api-key-file. Each can
        /// turn it off. Pass --no-digest to send none.
        #[arg(long, default_value_t = climbid_engine_server::digest::DEFAULT_HOUR_UTC,
              value_parser = clap::value_parser!(u32).range(0..24))]
        digest_hour: u32,
        /// Send no daily digest emails.
        #[arg(long)]
        no_digest: bool,
        /// Days a sign-in session may go unused before it ends.
        #[arg(long, default_value_t = auth::SESSION_MAX_IDLE.as_secs() / 86_400,
              value_parser = clap::value_parser!(u64).range(1..=3650))]
        session_max_idle_days: u64,
        /// Days a sign-in session lasts from sign-in, however often it's used.
        #[arg(long, default_value_t = auth::SESSION_MAX_AGE.as_secs() / 86_400,
              value_parser = clap::value_parser!(u64).range(1..=3650))]
        session_max_age_days: u64,
        /// Refuse photo uploads (captures, suggestions, kept and report photos)
        /// when the disk has less than this many MB free. 0: never refuse.
        #[arg(long, default_value_t = climbid_engine_server::storage::MIN_FREE_MB)]
        min_free_mb: u64,
        /// Days an opted-in identify photo stays in --keep-dir. Also the most any
        /// report photo is kept.
        #[arg(long, default_value_t = climbid_engine_server::storage::KEEP_DAYS,
              value_parser = clap::value_parser!(u64).range(1..=3650))]
        keep_days: u64,
        /// Days a report's photo stays once the report is resolved.
        #[arg(long, default_value_t = climbid_engine_server::storage::REPORT_PHOTO_DAYS,
              value_parser = clap::value_parser!(u64).range(0..=3650))]
        report_photo_days: u64,
        /// Requests each API key may make per hour, after a burst of 10. 0: no limit.
        #[arg(long, default_value_t = 120)]
        rate_per_hour: u32,
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 8080)]
        port: u16,
    },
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
    /// Serve the desk annotation tool for a folder of photos.
    Desk {
        /// Photo folder: a climbid field dump with inventory.json, or any folder of JPEGs.
        photos: PathBuf,
        /// SQLite file where sidecars are read and written. Created if missing.
        /// For a folder of sidecars, run `annotations import` first.
        #[arg(long, default_value = "climbid.db")]
        annotations: PathBuf,
        /// climbid-data pack.db for the climb list and ID checks.
        #[arg(long)]
        pack: Option<PathBuf>,
        /// Address to listen on. Use 0.0.0.0 to reach it from a tablet on the same network.
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 8787)]
        port: u16,
    },
}

#[derive(Subcommand)]
enum AnnotationsAction {
    /// Copy a folder of sidecars in the older layout (with .history/ and .desk/)
    /// into a new or empty database. The folder is left as it is.
    Import { folder: PathBuf, db: PathBuf },
    /// Write a database out in the older folder layout, to read or diff. The
    /// folder must be empty or not exist yet.
    Export { db: PathBuf, folder: PathBuf },
}

#[derive(Subcommand)]
enum DbAction {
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
enum SessionsAction {
    /// Live sessions per email, most recently used first (counting sessions idle
    /// longer than the default limit as ended).
    List,
    /// End every session of an email, on every device (for a lost phone or a
    /// leaked token). The account can sign in again while its email is invited.
    Revoke { email: String },
}

#[derive(Subcommand)]
enum UsersAction {
    /// Everyone invited, with their role.
    List,
    /// Invite an email, or change its role: super_admin, crag_admin or regular.
    Set { email: String, role: auth::Role },
    /// Set the crags a crag admin may change: OpenBeta area ids, or `*` for all.
    /// No ids: none.
    Crags { email: String, areas: Vec<String> },
    /// Remove an email: it can't sign in, and its sessions end.
    Remove { email: String },
}

fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Command::Check {
            annotations,
            photos,
            pack,
            json,
        } => {
            let ok = check::run(&annotations, photos.as_deref(), pack.as_deref(), json)?;
            std::process::exit(if ok { 0 } else { 1 });
        }
        Command::EvalLines {
            photos,
            annotations,
            out,
            gold,
        } => {
            let params = climbid_engine_matcher::transfer::Params::default();
            let report =
                climbid_engine_matcher::eval::run(&photos, &annotations, &out, &params, gold)?;
            print!(
                "{}",
                climbid_engine_matcher::eval::markdown(&report)
                    .split("\n## Pairs")
                    .next()
                    .unwrap_or("")
            );
            println!("\nFull report: {}", out.join("report.md").display());
            Ok(())
        }
        Command::Identify {
            photo,
            photos,
            annotations,
            cache,
            radius,
            include_self,
            out,
        } => {
            use climbid_engine_matcher::identify;
            let index = identify::Index::build(&photos, &annotations, &cache)?;
            let stem = photo
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            let exclude: Vec<&str> = if include_self {
                vec![]
            } else {
                vec![stem.as_str()]
            };
            let params = climbid_engine_matcher::transfer::Params::default();
            let id = identify::run(&index, &photo, &exclude, radius, &out, &params)?;
            print!("{}", identify::summary(&id));
            println!(
                "Wrote {} and {}",
                out.join("identify.json").display(),
                out.join("overlay.jpg").display()
            );
            Ok(())
        }
        Command::EvalIdentify {
            photos,
            annotations,
            labels,
            negatives,
            cache,
            radius,
            out,
        } => {
            use climbid_engine_matcher::eval_identify as ev;
            let labels: ev::Labels = match &labels {
                Some(f) => serde_json::from_str(&std::fs::read_to_string(f)?)?,
                None => ev::Labels::default(),
            };
            let index =
                climbid_engine_matcher::identify::Index::build(&photos, &annotations, &cache)?;
            let params = climbid_engine_matcher::transfer::Params::default();
            let report = ev::run(
                &index,
                &photos,
                &labels,
                negatives.as_deref(),
                &cache,
                radius,
                &params,
            )?;
            std::fs::create_dir_all(&out)?;
            let md = ev::markdown(&report);
            std::fs::write(out.join("report.md"), &md)?;
            std::fs::write(
                out.join("report.json"),
                serde_json::to_string_pretty(&report)?,
            )?;
            print!("{}", md.split("\n## Every query").next().unwrap_or(""));
            println!("\nFull report: {}", out.join("report.md").display());
            Ok(())
        }
        Command::Serve {
            photos,
            db,
            merge_from,
            import_annotations,
            cache,
            radius,
            api_keys_file,
            batch_keys_file,
            keep_dir,
            max_inflight,
            rate_per_hour,
            google_client_id,
            allowed_emails,
            mail_api_key_file,
            mail_from,
            digest_hour,
            no_digest,
            editors,
            web_origin,
            pack,
            captures,
            session_max_idle_days,
            session_max_age_days,
            min_free_mb,
            keep_days,
            report_photo_days,
            host,
            port,
        } => {
            // The unit always passes --captures; a server without the web app has no
            // capture page, so it just doesn't read or create the folder.
            let captures = captures.filter(|_| {
                let on = !web_origin.is_empty();
                if !on {
                    println!("--captures ignored: the web app is off");
                }
                on
            });
            // Create the captures folder first, so it's read with the photos.
            let captures = captures.as_deref().map(capture::Store::open).transpose()?;
            let extra: Vec<&std::path::Path> = captures.iter().map(|c| c.dir()).collect();
            let open_photos = || climbid_engine_topo::folder::Folder::open_all(&photos, &extra);
            let mut keys: Vec<String> = std::env::var("CLIMBID_ENGINE_API_KEYS")
                .unwrap_or_default()
                .split(',')
                .map(str::to_string)
                .collect();
            if let Some(f) = &api_keys_file {
                keys.extend(serve::read_keys_file(f)?);
            }
            // Before anything opens the database: the older separate files become
            // it, once. A merge that fails stops the server with nothing changed.
            if let Some(from) = &merge_from
                && let Some(merged) = climbid_engine_server::merge::merge_if_new(from, &db)?
            {
                print!("{}: {merged}", db.display());
            }
            // The people come first: everything else points at them.
            let editor_emails = match &editors {
                Some(f) => auth::read_emails_file(f)?,
                None => vec![],
            };
            let invited = match &allowed_emails {
                Some(f) => auth::read_emails_file(f)?,
                None => vec![],
            };
            let accounts = auth::Accounts::open(&db, &invited, &editor_emails)?;
            let store = std::sync::Arc::new(open_annotations(&db, import_annotations.as_deref())?);
            // Photos deleted on the desk stay out of matching.
            let mut indexed = open_photos()?;
            let deleted = desk::deleted_ids(&store)?;
            indexed.photos.retain(|id, _| !deleted.contains(id));
            let index =
                climbid_engine_matcher::identify::Index::build_from(&indexed, &store, &cache)?;
            let web_client_id = google_client_id.first().cloned();
            let sign_in = if google_client_id.is_empty() {
                None
            } else {
                anyhow::ensure!(
                    allowed_emails.is_some(),
                    "--google-client-id needs --allowed-emails"
                );
                let accounts = accounts
                    .with_max_idle(std::time::Duration::from_secs(
                        session_max_idle_days * 86_400,
                    ))
                    .with_max_age(std::time::Duration::from_secs(
                        session_max_age_days * 86_400,
                    ));
                let seeded = accounts.seeded();
                if seeded.added > 0 {
                    println!(
                        "added {} invited email(s) from the config files",
                        seeded.added
                    );
                }
                for e in &seeded.first_super_admins {
                    println!("no super admin yet: made editor {e} one");
                }
                let counts = accounts
                    .role_counts()?
                    .iter()
                    .map(|(r, n)| format!("{n} {r}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                println!("Google sign-in on: {counts}");
                Some((auth::GoogleVerifier::new(google_client_id)?, accounts))
            };
            let server = serve::Server::new(
                index,
                &keys,
                keep_dir.clone(),
                radius,
                max_inflight,
                Some(rate_per_hour),
                sign_in,
            )?
            .with_storage(
                climbid_engine_server::storage::Storage::new(min_free_mb.saturating_mul(1 << 20)),
                climbid_engine_server::storage::Retention {
                    keep_days,
                    report_photo_days,
                },
            );
            println!(
                "uploads refused under {min_free_mb} MB free; kept photos {keep_days} days, \
                 report photos {report_photo_days} days after resolving"
            );
            let mut batch_keys: Vec<String> = std::env::var("CLIMBID_ENGINE_BATCH_KEYS")
                .unwrap_or_default()
                .split(',')
                .map(str::to_string)
                .collect();
            match &batch_keys_file {
                Some(f) if f.exists() => batch_keys.extend(serve::read_keys_file(f)?),
                Some(f) => println!("{} doesn't exist: no batch jobs", f.display()),
                None => {}
            }
            batch_keys.retain(|k| !k.trim().is_empty());
            if !batch_keys.is_empty() {
                println!("batch routes on ({} key(s))", batch_keys.len());
            }
            let server = server.with_batch_keys(&batch_keys);
            // Identify counters for the health page.
            let server = server.with_metrics(climbid_engine_server::health::Metrics::open(&db)?);
            let server = match (web_origin.is_empty(), web_client_id) {
                (true, _) => server,
                (false, Some(id)) => {
                    println!("web app on for {}", web_origin.join(", "));
                    let pack = pack.filter(|p| {
                        let ok = p.exists();
                        if !ok {
                            println!(
                                "no pack at {}: desk climb list limited to Edit Mode tags",
                                p.display()
                            );
                        }
                        ok
                    });
                    let desk =
                        desk::State::from_folder(open_photos()?, store.clone(), pack.as_deref())?;
                    println!(
                        "desk at /desk/ for editors: {} photos{}",
                        desk.photo_count(),
                        if desk.has_pack() { "" } else { ", no pack" }
                    );
                    // Photos climbers chose to share with a report go with the other
                    // opted-in photos.
                    let reports_db = db.clone();
                    let report_photos = keep_dir.as_ref().map(|k| k.join("reports"));
                    let reports = reports::Reports::open(&reports_db, report_photos)?;
                    println!(
                        "reports at /reports for editors: {}{}",
                        reports_db.display(),
                        if reports.keeps_photos() {
                            ""
                        } else {
                            ", photos never kept (no --keep-dir)"
                        }
                    );
                    let server = server
                        .with_web(web::WebConfig::new(web_origin, id))?
                        .with_reports(reports)?
                        .with_desk(desk, cache.clone())?;
                    let server = match &mail_api_key_file {
                        Some(f) => {
                            println!("email sign-in links on, from {mail_from}");
                            let server = server.with_mailer(std::sync::Arc::new(
                                climbid_engine_server::email_link::Resend::from_key_file(
                                    f,
                                    mail_from.clone(),
                                )?,
                            ))?;
                            if no_digest {
                                server
                            } else {
                                server.with_digest(digest_hour)?
                            }
                        }
                        None => server,
                    };
                    match captures {
                        Some(store) => {
                            println!(
                                "capture at /capture for editors: photos to {}",
                                store.dir().display()
                            );
                            // Lines from everyone: editors' apply at once, others'
                            // wait for review with their photo in the keep folder.
                            let photos = keep_dir.as_ref().map(|k| k.join("suggestions"));
                            let suggestions = suggest::Suggestions::open(&db, photos)?;
                            println!(
                                "suggested lines at /suggest/: {}{}",
                                db.display(),
                                if suggestions.keeps_photos() {
                                    ""
                                } else {
                                    ", editors only (no --keep-dir)"
                                }
                            );
                            server.with_captures(store)?.with_suggestions(suggestions)?
                        }
                        None => server,
                    }
                }
                (false, None) => anyhow::bail!("--web-origin needs --google-client-id"),
            };
            serve::runtime()?.block_on(serve::serve(server, &host, port))
        }
        Command::Sessions { db, action } => {
            anyhow::ensure!(db.exists(), "{} doesn't exist; pass --db", db.display());
            // No config files here: these commands only read and delete sessions.
            let accounts = auth::Accounts::open(&db, &[], &[])?;
            match action {
                SessionsAction::List => {
                    let rows = accounts.summaries()?;
                    if rows.is_empty() {
                        println!("No live sessions.");
                    }
                    for r in rows {
                        let ago_days = (std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)?
                            .as_secs() as i64
                            - r.last_used_unix)
                            / 86_400;
                        println!(
                            "{}  {} session(s)  last used {} day(s) ago",
                            r.email, r.sessions, ago_days
                        );
                    }
                }
                SessionsAction::Revoke { email } => {
                    let n = accounts.revoke_email(&email)?;
                    println!("Ended {n} session(s) for {}", email.trim().to_lowercase());
                }
            }
            Ok(())
        }
        Command::Users { db, action } => {
            anyhow::ensure!(db.exists(), "{} doesn't exist; pass --db", db.display());
            let accounts = auth::Accounts::open(&db, &[], &[])?;
            match action {
                UsersAction::List => {
                    let users = accounts.users()?;
                    if users.is_empty() {
                        println!("Nobody is invited.");
                    }
                    for u in users {
                        let crags = if u.role == auth::Role::CragAdmin {
                            match u.areas.as_slice() {
                                [] => "  crags: none".to_string(),
                                a => format!("  crags: {}", a.join(" ")),
                            }
                        } else {
                            String::new()
                        };
                        println!("{}  {}{crags}  (set by {})", u.email, u.role, u.updated_by);
                    }
                }
                UsersAction::Set { email, role } => {
                    let email =
                        accounts.set_role(climbid_engine_server::auth::By::CLI, &email, role)?;
                    println!("{email} is now {role}");
                }
                UsersAction::Crags { email, areas } => {
                    let (email, areas) =
                        accounts.set_areas(climbid_engine_server::auth::By::CLI, &email, &areas)?;
                    println!(
                        "{email} crags: {}",
                        if areas.is_empty() {
                            "none".into()
                        } else {
                            areas.join(" ")
                        }
                    );
                }
                UsersAction::Remove { email } => {
                    let email =
                        accounts.remove_user(climbid_engine_server::auth::By::CLI, &email)?;
                    println!("Removed {email} and ended their sessions");
                }
            }
            Ok(())
        }
        Command::BackupDb { src, dest } => {
            climbid_engine_topo::store::snapshot(&src, &dest)?;
            println!("Copied {} to {}", src.display(), dest.display());
            Ok(())
        }
        Command::Db { action } => {
            match action {
                DbAction::Merge { from, to } => {
                    let merged = climbid_engine_server::merge::merge(&from, &to)?;
                    print!("{}: {merged}", to.display());
                }
            }
            Ok(())
        }
        Command::Annotations { action } => {
            use climbid_engine_topo::store::Store;
            match action {
                AnnotationsAction::Import { folder, db } => {
                    let n = Store::open(&db)?.import_folder(&folder)?;
                    println!(
                        "Imported {n} from {} into {}",
                        folder.display(),
                        db.display()
                    );
                }
                AnnotationsAction::Export { db, folder } => {
                    anyhow::ensure!(db.is_file(), "no database at {}", db.display());
                    Store::open(&db)?.export_folder(&folder)?;
                    println!("Wrote {} out to {}", db.display(), folder.display());
                }
            }
            Ok(())
        }
        Command::Desk {
            photos,
            annotations,
            pack,
            host,
            port,
        } => {
            let state = desk::State::load(&photos, &annotations, pack.as_deref())?;
            tokio::runtime::Runtime::new()?.block_on(desk::serve(state, &host, port))
        }
    }
}

/// Opens the server's annotations database. While it's still empty, imports
/// `import` (a folder in the older layout) once, if given and there.
fn open_annotations(
    db: &std::path::Path,
    import: Option<&std::path::Path>,
) -> anyhow::Result<climbid_engine_topo::store::Store> {
    let store = climbid_engine_topo::store::Store::open(db)?;
    match import {
        Some(dir) if store.is_empty()? && dir.is_dir() => {
            let n = store.import_folder(dir)?;
            println!(
                "annotations: imported {n} from {} into {}",
                dir.display(),
                db.display()
            );
        }
        _ => {
            let from = store
                .meta("imported_from")?
                .map(|f| format!(" (imported from {f})"))
                .unwrap_or_default();
            println!("annotations: {}{from}", db.display());
        }
    }
    Ok(store)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_imports_the_old_folder_once_and_only_into_an_empty_database() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("annotations");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("p.json"), "{}").unwrap();
        let db = dir.path().join("annotations.db");

        let s = open_annotations(&db, Some(&old)).unwrap();
        assert_eq!(s.sidecar_json("p").unwrap().as_deref(), Some("{}"));
        s.put_sidecar("p", r#"{"new":1}"#, true).unwrap();
        drop(s);
        // A later start doesn't import again over newer edits, even if the
        // folder changed.
        std::fs::write(old.join("q.json"), "{}").unwrap();
        let s = open_annotations(&db, Some(&old)).unwrap();
        assert_eq!(
            s.sidecar_json("p").unwrap().as_deref(),
            Some(r#"{"new":1}"#)
        );
        assert_eq!(s.sidecar_json("q").unwrap(), None);
        assert!(old.join("p.json").is_file(), "folder left as it was");
    }

    #[test]
    fn no_folder_to_import_is_fine() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("annotations.db");
        let s = open_annotations(&db, Some(&dir.path().join("missing"))).unwrap();
        assert!(s.is_empty().unwrap());
        let s = open_annotations(&db, None).unwrap();
        assert!(s.sidecars().unwrap().is_empty());
    }
}
