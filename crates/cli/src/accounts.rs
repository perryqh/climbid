//! `climbid-engine sessions` and `climbid-engine users`: see and change who can
//! sign in, from the server. Both are safe to run while `serve` is running.

use crate::cli::{SessionsAction, UsersAction};
use climbid_engine_store::accounts;
use std::path::Path;

/// `sessions list|revoke`.
pub fn sessions(db: &Path, action: SessionsAction) -> anyhow::Result<()> {
    anyhow::ensure!(db.exists(), "{} doesn't exist; pass --db", db.display());
    // No config files here: these commands read, open and delete sessions.
    let accounts = accounts::Accounts::open(db, &[], &[])?;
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
        SessionsAction::New { email } => {
            let who = accounts
                .who_by_email(&email)?
                .ok_or_else(|| anyhow::anyhow!("{} isn't invited", email.trim()))?;
            anyhow::ensure!(
                who.can_edit(),
                "{} is a {}: the MCP tools are for crag admins and super admins",
                who.email,
                who.role
            );
            let token = accounts.open_session_for(&email)?;
            // The token on stdout alone, so it can be piped; the rest to stderr.
            eprintln!(
                "Session for {} ({}). Shown once; `sessions revoke {}` ends it.",
                who.email, who.role, who.email
            );
            println!("{token}");
        }
    }
    Ok(())
}

/// `users list|set|crags|remove`.
pub fn users(db: &Path, action: UsersAction) -> anyhow::Result<()> {
    anyhow::ensure!(db.exists(), "{} doesn't exist; pass --db", db.display());
    let accounts = accounts::Accounts::open(db, &[], &[])?;
    match action {
        UsersAction::List => {
            let users = accounts.users()?;
            if users.is_empty() {
                println!("Nobody is invited.");
            }
            for u in users {
                let crags = if u.role == accounts::Role::CragAdmin {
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
            let email = accounts.set_role(climbid_engine_store::accounts::By::CLI, &email, role)?;
            println!("{email} is now {role}");
        }
        UsersAction::Crags { email, areas } => {
            let (email, areas) =
                accounts.set_areas(climbid_engine_store::accounts::By::CLI, &email, &areas)?;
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
            let email = accounts.remove_user(climbid_engine_store::accounts::By::CLI, &email)?;
            println!("Removed {email} and ended their sessions");
        }
    }
    Ok(())
}
