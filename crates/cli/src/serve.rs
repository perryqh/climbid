//! `climbid-engine serve`: opens the database, builds the reference index and
//! turns on each part of the web app the flags ask for, then runs the server.

use crate::cli::ServeArgs;
use climbid_engine_server::{auth, desk, serve, web};
use climbid_engine_store::accounts;
use climbid_engine_store::capture;
use climbid_engine_store::reports::Reports;
use climbid_engine_store::suggestions::Suggestions;

/// Runs the server until it is stopped.
pub fn run(args: ServeArgs) -> anyhow::Result<()> {
    let ServeArgs {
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
        google_client_id,
        allowed_emails,
        editors,
        web_origin,
        pack,
        pack_releases_url,
        pack_id,
        no_pack_updates,
        captures,
        mail_api_key_file,
        mail_from,
        digest_hour,
        no_digest,
        coach_api_key_file,
        coach_model,
        coach_per_day,
        coach_monthly_usd,
        staging,
        offline_identify,
        session_max_idle_days,
        session_max_age_days,
        min_free_mb,
        keep_days,
        report_photo_days,
        rate_per_hour,
        mcp,
        host,
        port,
    } = args;
    // The unit always passes --captures. Without the web app there's no
    // capture page, so the folder isn't created or written; but photos already
    // captured there are still references, so a folder that exists is read.
    // (The staging gate's trial run has the web app off and asks for them.)
    let web_on = !web_origin.is_empty();
    let read_only_captures = captures
        .as_ref()
        .filter(|dir| !web_on && dir.join("photos").is_dir())
        .cloned();
    let captures = captures.filter(|_| {
        if !web_on {
            println!("--captures: no capture page with the web app off");
        }
        web_on
    });
    // Create the captures folder first, so it's read with the photos.
    let captures = captures.as_deref().map(capture::Store::open).transpose()?;
    let extra: Vec<&std::path::Path> = captures
        .iter()
        .map(climbid_engine_store::capture::Store::dir)
        .chain(read_only_captures.as_deref())
        .collect();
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
        && let Some(merged) = climbid_engine_store::merge::merge_if_new(from, &db)?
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
    let accounts = accounts::Accounts::open(&db, &invited, &editor_emails)?;
    let store = std::sync::Arc::new(open_annotations(&db, import_annotations.as_deref())?);
    // Photos deleted on the desk stay out of matching.
    let mut indexed = open_photos()?;
    let deleted = desk::deleted_ids(&store)?;
    indexed.photos.retain(|id, _| !deleted.contains(id));
    let index = climbid_engine_matcher::identify::Index::build_from(&indexed, &store, &cache)?;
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
        climbid_engine_store::storage::Storage::new(min_free_mb.saturating_mul(1 << 20)),
        climbid_engine_store::storage::Retention {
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
    let server = server.with_metrics(climbid_engine_store::metrics::Metrics::open(&db)?);
    let server = match (web_origin.is_empty(), web_client_id) {
        (true, _) => server,
        (false, Some(id)) => {
            println!("web app on for {}", web_origin.join(", "));
            // Pack updates install to --pack even when it doesn't exist yet.
            let pack_file = pack.clone().filter(|_| !no_pack_updates);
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
            let desk = desk::State::from_folder(open_photos()?, store.clone(), pack.as_deref())?;
            println!(
                "desk at /desk/ for editors: {} photos{}",
                desk.photo_count(),
                if desk.has_pack() { "" } else { ", no pack" }
            );
            // Photos climbers chose to share with a report go with the other
            // opted-in photos.
            let reports_db = db.clone();
            let report_photos = keep_dir.as_ref().map(|k| k.join("reports"));
            let reports = Reports::open(&reports_db, report_photos)?;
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
            let server = match pack_file {
                Some(p) => {
                    println!(
                        "pack updates on for super admins: {pack_id} from {pack_releases_url}"
                    );
                    server.with_pack_updates(
                        climbid_engine_server::pack_update::PackUpdates::new(
                            p,
                            pack_releases_url,
                            pack_id,
                        )?,
                    )?
                }
                None => server,
            };
            let server = match &coach_api_key_file {
                Some(f) => {
                    let limits = climbid_engine_server::coach::Limits {
                        per_day: coach_per_day,
                        monthly_usd: coach_monthly_usd,
                    };
                    println!(
                        "photo coaching on with {coach_model}: {coach_per_day} a day each, \
                         ${coach_monthly_usd:.2} a month in all"
                    );
                    server.with_coach(climbid_engine_server::coach::Coach::new(
                        std::sync::Arc::new(climbid_engine_server::coach::Claude::from_key_file(
                            f,
                            &coach_model,
                        )?),
                        climbid_engine_store::coaching::Ledger::open(&db)?,
                        limits,
                    )?)?
                }
                None => server,
            };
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
                    let suggestions = Suggestions::open(&db, photos)?;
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
    if staging {
        println!("staging: Staging badge on, pretend locations allowed in Field Mode");
    }
    match server.extract_module() {
        Some(m) => println!(
            "phone features: every phone extracts its photo's features (module {})",
            m.version
        ),
        None => println!("phone features: off, this build has no browser module"),
    }
    if offline_identify != crate::cli::Rollout::Off {
        println!("offline identify: crags can be downloaded to the phone by {offline_identify:?}");
    }
    let server = server
        .with_staging(staging)
        .with_offline_identify(offline_identify.into());
    if mcp {
        println!(
            "operator MCP tools at /mcp, for crag admins and super admins with a session token"
        );
    }
    serve::runtime()?.block_on(serve::serve_with(server, &host, port, |st| {
        if mcp {
            climbid_engine_mcp::http::routes(st, climbid_engine_mcp::http::HttpConfig::default())
        } else {
            Ok(axum::Router::new())
        }
    }))
}

/// Opens the server's annotations database. While it's still empty, imports
/// `import` (a folder in the older layout) once, if given and there.
pub fn open_annotations(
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
                .map_or_default(|f| format!(" (imported from {f})"));
            println!("annotations: {}{from}", db.display());
        }
    }
    Ok(store)
}
