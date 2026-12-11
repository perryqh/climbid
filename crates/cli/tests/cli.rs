//! The command line itself: flags, defaults and the values each flag refuses.

use clap::{CommandFactory, Parser};
use climbid_engine::cli::{Cli, Command, PhoneFeatures, UsersAction};
use climbid_engine_server::serve;
use climbid_engine_store::accounts::Role;

fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
    Cli::try_parse_from(std::iter::once("climbid-engine").chain(args.iter().copied()))
}

#[test]
fn the_command_line_is_well_formed() {
    // Duplicate flags, bad defaults and conflicting names fail here, not in production.
    Cli::command().debug_assert();
}

#[test]
fn serve_needs_photos_and_fills_in_the_defaults() {
    assert!(parse(&["serve"]).is_err(), "--photos is required");
    let Command::Serve(a) = parse(&["serve", "--photos", "p"]).unwrap().command else {
        panic!("not serve");
    };
    assert_eq!(a.photos.to_str(), Some("p"));
    assert_eq!(a.db.to_str(), Some("climbid.db"));
    assert_eq!((a.host.as_str(), a.port), ("127.0.0.1", 8080));
    assert_eq!(a.max_inflight, 2);
    assert_eq!(a.rate_per_hour, 120);
    assert_eq!(a.radius, climbid_engine_matcher::identify::RADIUS_M);
    assert_eq!(
        a.digest_hour,
        climbid_engine_server::digest::DEFAULT_HOUR_UTC
    );
    assert!(a.web_origin.is_empty() && a.google_client_id.is_empty());
    assert!(a.keep_dir.is_none(), "no photo is kept unless asked");
    assert!(!a.no_digest);
    assert_eq!(
        a.phone_features,
        PhoneFeatures::Off,
        "photos, until turned on"
    );
    assert_eq!(
        a.offline_identify,
        PhoneFeatures::Off,
        "no crag downloads until turned on"
    );
}

#[test]
fn serve_takes_who_may_download_crags() {
    for (arg, want) in [
        ("off", PhoneFeatures::Off),
        ("super-admins", PhoneFeatures::SuperAdmins),
        ("everyone", PhoneFeatures::Everyone),
    ] {
        let Command::Serve(a) = parse(&["serve", "--photos", "p", "--offline-identify", arg])
            .unwrap()
            .command
        else {
            panic!("not serve");
        };
        assert_eq!(a.offline_identify, want, "{arg}");
        assert_eq!(
            a.phone_features,
            PhoneFeatures::Off,
            "{arg}: separate flags"
        );
    }
    assert!(parse(&["serve", "--photos", "p", "--offline-identify", "climbers"]).is_err());
}

#[test]
fn serve_takes_who_extracts_on_the_phone() {
    for (arg, want, server) in [
        ("off", PhoneFeatures::Off, serve::PhoneFeatures::Off),
        (
            "super-admins",
            PhoneFeatures::SuperAdmins,
            serve::PhoneFeatures::SuperAdmins,
        ),
        (
            "everyone",
            PhoneFeatures::Everyone,
            serve::PhoneFeatures::Everyone,
        ),
    ] {
        let Command::Serve(a) = parse(&["serve", "--photos", "p", "--phone-features", arg])
            .unwrap()
            .command
        else {
            panic!("not serve");
        };
        assert_eq!(a.phone_features, want, "{arg}");
        assert_eq!(
            serve::PhoneFeatures::from(a.phone_features),
            server,
            "{arg}"
        );
    }
    assert!(parse(&["serve", "--photos", "p", "--phone-features", "admins"]).is_err());
}

#[test]
fn serve_takes_repeated_origins_and_client_ids() {
    let Command::Serve(a) = parse(&[
        "serve",
        "--photos",
        "p",
        "--web-origin",
        "https://climbid.app",
        "--web-origin",
        "https://getclimbid.com",
        "--google-client-id",
        "a",
        "--google-client-id",
        "b",
    ])
    .unwrap()
    .command
    else {
        panic!("not serve");
    };
    assert_eq!(
        a.web_origin,
        ["https://climbid.app", "https://getclimbid.com"]
    );
    assert_eq!(a.google_client_id, ["a", "b"]);
}

#[test]
fn serve_refuses_values_out_of_range() {
    for bad in [
        ["--digest-hour", "24"],
        ["--session-max-idle-days", "0"],
        ["--session-max-age-days", "3651"],
        ["--keep-days", "0"],
        ["--report-photo-days", "3651"],
        ["--port", "70000"],
    ] {
        let mut args = vec!["serve", "--photos", "p"];
        args.extend(bad);
        assert!(parse(&args).is_err(), "{bad:?} was accepted");
    }
    // The edges are allowed.
    for ok in [
        ["--digest-hour", "0"],
        ["--digest-hour", "23"],
        ["--report-photo-days", "0"],
        ["--keep-days", "3650"],
    ] {
        let mut args = vec!["serve", "--photos", "p"];
        args.extend(ok);
        assert!(parse(&args).is_ok(), "{ok:?} was refused");
    }
}

#[test]
fn users_set_parses_the_role() {
    let Command::Users { db, action } = parse(&["users", "set", "a@example.com", "crag_admin"])
        .unwrap()
        .command
    else {
        panic!("not users");
    };
    assert_eq!(db.to_str(), Some("climbid.db"));
    assert!(matches!(
        action,
        UsersAction::Set { email, role: Role::CragAdmin } if email == "a@example.com"
    ));
    assert!(parse(&["users", "set", "a@example.com", "owner"]).is_err());
}

#[test]
fn desk_and_check_take_their_folder_first() {
    let Command::Desk(d) = parse(&["desk", "photos"]).unwrap().command else {
        panic!("not desk");
    };
    assert_eq!((d.photos.to_str(), d.port), (Some("photos"), 8787));
    assert_eq!(d.annotations.to_str(), Some("climbid.db"));
    let Command::Check(c) = parse(&["check", "climbid.db", "--json"]).unwrap().command else {
        panic!("not check");
    };
    assert!(c.json && c.photos.is_none() && c.pack.is_none());
}

#[test]
fn backup_db_needs_both_paths() {
    assert!(parse(&["backup-db", "a.db"]).is_err());
    assert!(matches!(
        parse(&["backup-db", "a.db", "b.db"]).unwrap().command,
        Command::BackupDb { .. }
    ));
}

#[test]
fn mcp_reads_the_data_folders_layout_and_writes_stay_off_by_default() {
    assert!(parse(&["mcp"]).is_err(), "--data is required");
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    let Command::Mcp(a) = parse(&["mcp", "--data", data.to_str().unwrap()])
        .unwrap()
        .command
    else {
        panic!("not mcp");
    };
    let c = climbid_engine::mcp_config(a);
    assert_eq!(c.photos, data.join("photos"));
    assert_eq!(c.db, data.join("climbid.db"));
    assert_eq!(c.cache, data.join("cache"));
    assert_eq!(c.eval_dir.to_str(), Some("eval"));
    // Optional parts are on only when they're there.
    assert_eq!((c.pack, c.captures, c.keep_dir), (None, None, None));
    assert!(!c.allow_writes, "writes are off unless asked");
    assert_eq!(c.operator, None);
    assert_eq!(c.radius_m, climbid_engine_matcher::identify::RADIUS_M);

    for part in ["captures", "kept"] {
        std::fs::create_dir_all(data.join(part)).unwrap();
    }
    std::fs::write(data.join("pack.db"), "").unwrap();
    let Command::Mcp(a) = parse(&[
        "mcp",
        "--data",
        data.to_str().unwrap(),
        "--db",
        "elsewhere.db",
        "--captures",
        "caps",
        "--as",
        "crag@example.com",
        "--allow-writes",
        "--radius",
        "80",
    ])
    .unwrap()
    .command
    else {
        panic!("not mcp");
    };
    let c = climbid_engine::mcp_config(a);
    assert_eq!(c.db.to_str(), Some("elsewhere.db"));
    assert_eq!(c.pack, Some(data.join("pack.db")));
    assert_eq!(c.captures.as_deref().and_then(|p| p.to_str()), Some("caps"));
    assert_eq!(c.keep_dir, Some(data.join("kept")));
    assert_eq!(c.operator.as_deref(), Some("crag@example.com"));
    assert!(c.allow_writes);
    assert_eq!(c.radius_m, 80.0);
}

/// The arguments the production unit starts the server with, without the
/// environment-filled ones (`$SIGN_IN_ARGS` and the like).
fn unit_args(unit: &str) -> Vec<String> {
    let start = unit.find("ExecStart=").expect("ExecStart");
    let mut line = String::new();
    for l in unit[start + "ExecStart=".len()..].lines() {
        let l = l.trim();
        line.push(' ');
        line.push_str(l.trim_end_matches('\\'));
        if !l.ends_with('\\') {
            break;
        }
    }
    line.split_whitespace()
        .skip(1) // the binary
        .filter(|a| !a.starts_with('$'))
        .map(String::from)
        .collect()
}

#[test]
fn the_production_unit_parses_and_extracts_on_the_phone_for_super_admins() {
    let unit = include_str!("../../../deploy/climbid-engine.service");
    let args = unit_args(unit);
    assert_eq!(args[0], "serve");
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let Command::Serve(a) = parse(&refs).unwrap().command else {
        panic!("not serve");
    };
    // Issue 151: super admins first, then everyone once timed on other phones.
    assert_eq!(a.phone_features, PhoneFeatures::SuperAdmins);
    // Issue 167: super admins first; then every signed-in account (Perry's call).
    assert_eq!(a.offline_identify, PhoneFeatures::SuperAdmins);
    assert_eq!(a.max_inflight, 1);
}
