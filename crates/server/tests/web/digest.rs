//! The daily digest

use super::*;

/// Fails its first `fail` sends, then keeps what it sends.
struct Flaky {
    fail: std::sync::atomic::AtomicUsize,
    sent: std::sync::Mutex<Vec<climbid_engine_server::email_link::Email>>,
}

impl climbid_engine_server::email_link::Mailer for Flaky {
    fn send<'a>(
        &'a self,
        email: &'a climbid_engine_server::email_link::Email,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        use std::sync::atomic::Ordering;
        let failing = self
            .fail
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if !failing {
            self.sent.lock().unwrap().push(email.clone());
        }
        Box::pin(async move {
            if failing {
                anyhow::bail!("Resend answered 503")
            }
            Ok(())
        })
    }
}

/// The suggest server with crags, a mailer that fails its first `fail`
/// sends, and a digest at 14:00 UTC. EAST is crag admin of East Bluff.
fn digest_server(fail: usize, digest: bool) -> (Desk, Arc<Flaky>) {
    use climbid_engine_topo::pack::testing as pk;
    let (d, _) = suggest_server_full(true, &[("wall", 7)], true);
    let Desk {
        dir,
        server,
        app,
        photos,
        annotations,
        captures,
        cache,
    } = d;
    drop(app);
    let server = Arc::try_unwrap(server).ok().expect("one owner");
    let mail = Arc::new(Flaky {
        fail: fail.into(),
        sent: std::sync::Mutex::default(),
    });
    let server = server.with_mailer(mail.clone()).unwrap();
    let server = Arc::new(if digest {
        server.with_digest(14).unwrap()
    } else {
        server
    });
    crag_admin_of(&server, EAST, &[pk::PARK]);
    let d = Desk {
        app: climbid_engine_server::serve::app(server.clone()),
        server,
        photos,
        annotations,
        captures,
        cache,
        dir,
    };
    (d, mail)
}

fn sent_to(mail: &Flaky) -> Vec<String> {
    let mut v: Vec<String> = mail
        .sent
        .lock()
        .unwrap()
        .iter()
        .map(|e| e.to.clone())
        .collect();
    v.sort();
    v
}

fn take_sent(mail: &Flaky) -> Vec<climbid_engine_server::email_link::Email> {
    let mut v = std::mem::take(&mut *mail.sent.lock().unwrap());
    v.sort_by(|a, b| a.to.cmp(&b.to));
    v
}

async fn report_on(d: &Desk, cookie: &str, area: &str) {
    let fs = [
        ("request_id", "3f9c2a7e61b04d0c"),
        ("status", "match"),
        ("what", "wrong_lines"),
        ("area_uuid", area),
    ];
    let (s, _, body) = send(&d.app, report_req(Some(cookie), Some(ORIGIN), None, &fs)).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
}

#[tokio::test]
async fn each_admin_gets_one_digest_a_day_about_new_things_in_their_own_crags() {
    use climbid_engine_topo::pack::testing as pk;
    let (d, mail) = digest_server(0, true);
    let friend = signed_in(&d.app, FRIEND).await;
    for (client, area, seed) in [
        ("friend0031", pk::FLATIRON, 41),
        ("friend0032", pk::WEST_BLUFF, 42),
    ] {
        let (s, _, body) = send(&d.app, suggest_on(&friend, client, area, seed)).await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
    }
    report_on(&d, &friend, pk::FLATIRON).await;
    let now = unix_now();

    assert_eq!(
        climbid_engine_server::digest::run_once(&d.server, now).await,
        3
    );
    let sent = take_sent(&mail);
    // Admins only, each about their own crags: never the regular climber.
    let to: Vec<&str> = sent.iter().map(|e| e.to.as_str()).collect();
    assert_eq!(to, [CRAG, EAST, PERRY]);
    let east = &sent[1];
    assert_eq!(
        east.subject,
        "ClimbID: 1 new suggested line set and 1 new report in your crags"
    );
    assert!(
        east.text.contains("- 1 line near 4. Flatiron to review"),
        "{}",
        east.text
    );
    assert!(
        east.text.contains("- Report at 4. Flatiron: wrong lines"),
        "{}",
        east.text
    );
    assert!(
        !east.text.contains("West Bluff"),
        "not their crag: {}",
        east.text
    );
    assert!(
        east.text
            .contains("Waiting in all: 1 suggestion and 1 open report.")
    );
    assert!(east.text.contains(&format!("{ORIGIN}/reports")));
    assert!(east.text.contains(&format!("{ORIGIN}/digest/off?t=")));
    assert!(east.html.contains("Stop these emails"));
    let perry = &sent[2];
    assert_eq!(
        perry.subject,
        "ClimbID: 2 new suggested line sets and 1 new report in your crags"
    );
    assert!(perry.text.contains("West Bluff"), "{}", perry.text);
    // Each admin's link is their own.
    let token = |e: &climbid_engine_server::email_link::Email| {
        e.text.split("digest/off?t=").nth(1).unwrap()[..32].to_string()
    };
    assert_ne!(token(east), token(perry));

    // Later the same day: nothing more, even with something new.
    assert_eq!(
        climbid_engine_server::digest::run_once(&d.server, now).await,
        0
    );
    until(now).await;
    report_on(&d, &friend, pk::FLATIRON).await;
    // An hour on, but never past the next 14:00 slot: run between 13:00 and
    // 14:00 UTC, a plain hour on is tomorrow's digest.
    let later = (now + 3600).min(climbid_engine_server::digest::slot_at(now, 14) + 86_400 - 1);
    assert_eq!(
        climbid_engine_server::digest::run_once(&d.server, later).await,
        0
    );
    // Next day: only what's new since, with the running totals.
    let tomorrow = climbid_engine_server::digest::slot_at(now, 14) + 86_400 + 60;
    assert_eq!(
        climbid_engine_server::digest::run_once(&d.server, tomorrow).await,
        3
    );
    let sent = take_sent(&mail);
    assert_eq!(sent[1].to, EAST);
    assert_eq!(sent[1].subject, "ClimbID: 1 new report in your crags");
    assert!(!sent[1].text.contains("to review"), "{}", sent[1].text);
    assert!(sent[1].text.contains("1 suggestion and 2 open reports"));
    // The day after, nothing new: no email at all.
    assert_eq!(
        climbid_engine_server::digest::run_once(&d.server, tomorrow + 86_400).await,
        0
    );
    assert!(mail.sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_failed_send_puts_its_news_in_the_next_days_digest() {
    use climbid_engine_topo::pack::testing as pk;
    let (d, mail) = digest_server(3, true);
    let friend = signed_in(&d.app, FRIEND).await;
    report_on(&d, &friend, pk::FLATIRON).await;
    let now = unix_now();
    // Everyone's send fails: nothing is retried that day.
    assert_eq!(
        climbid_engine_server::digest::run_once(&d.server, now).await,
        0
    );
    assert_eq!(
        climbid_engine_server::digest::run_once(&d.server, now + 600).await,
        0
    );
    assert_eq!(mail.fail.load(std::sync::atomic::Ordering::SeqCst), 0);
    // Next day the same report is still news.
    let tomorrow = climbid_engine_server::digest::slot_at(now, 14) + 86_400;
    assert_eq!(
        climbid_engine_server::digest::run_once(&d.server, tomorrow).await,
        3
    );
    let sent = take_sent(&mail);
    assert!(
        sent.iter()
            .all(|e| e.subject == "ClimbID: 1 new report in your crags")
    );
}

#[tokio::test]
async fn the_email_link_turns_the_digest_off_only_by_pressing_the_button() {
    use climbid_engine_topo::pack::testing as pk;
    let (d, mail) = digest_server(0, true);
    let friend = signed_in(&d.app, FRIEND).await;
    let east = signed_in(&d.app, EAST).await;
    report_on(&d, &friend, pk::FLATIRON).await;
    let now = unix_now();
    climbid_engine_server::digest::run_once(&d.server, now).await;
    let sent = take_sent(&mail);
    let to_east = sent.iter().find(|e| e.to == EAST).unwrap();
    let token = to_east.text.split("digest/off?t=").nth(1).unwrap()[..32].to_string();

    // Opening the link (a mail scanner does) changes nothing; it shows a button.
    let (s, h, body) = send(&d.app, get(&format!("/digest/off?t={token}"), None)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        h[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("form-action 'self'")
    );
    assert!(
        body.contains(&format!(r#"name="t" value="{token}""#)),
        "{body}"
    );
    assert!(body.contains(r#"<form method="post" action="/digest/off">"#));
    // Whatever comes in the link is escaped, never markup.
    let (_, _, body) = send(&d.app, get("/digest/off?t=%22%3E%3Cscript%3E", None)).await;
    assert!(!body.contains("<script>") && body.contains("&quot;&gt;&lt;script&gt;"));
    let (_, _, body) = send(&d.app, get("/web/digest", Some(&east))).await;
    assert_eq!(
        json(&body),
        serde_json::json!({"daily": true, "available": true})
    );

    let press = |origin: Option<&str>, t: &str| {
        let mut b = Request::post("/digest/off")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        b.body(Body::from(format!("t={t}"))).unwrap()
    };
    // From another site, or with no origin: refused.
    for o in [Some(EVIL), None] {
        let (s, _, _) = send(&d.app, press(o, &token)).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{o:?}");
    }
    // A token nobody holds.
    let (s, _, body) = send(
        &d.app,
        press(Some(ORIGIN), "0123456789abcdef0123456789abcdef"),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert!(body.contains("That link doesn"), "{body}");
    let (s, _, _) = send(&d.app, press(Some(ORIGIN), "")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, _, body) = send(&d.app, get("/web/digest", Some(&east))).await;
    assert_eq!(json(&body)["daily"], true);

    let (s, _, body) = send(&d.app, press(Some(ORIGIN), &token)).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("Daily summaries off"));
    let (_, _, body) = send(&d.app, get("/web/digest", Some(&east))).await;
    assert_eq!(json(&body)["daily"], false);
    // Pressing again is fine.
    let (s, _, _) = send(&d.app, press(Some(ORIGIN), &token)).await;
    assert_eq!(s, StatusCode::OK);

    // Tomorrow everyone else gets theirs; they don't.
    until(now).await;
    report_on(&d, &friend, pk::FLATIRON).await;
    let tomorrow = climbid_engine_server::digest::slot_at(now, 14) + 86_400;
    assert_eq!(
        climbid_engine_server::digest::run_once(&d.server, tomorrow).await,
        2
    );
    assert_eq!(sent_to(&mail), [CRAG, PERRY]);
}

#[tokio::test]
async fn the_reports_page_box_turns_the_digest_off_and_on_for_admins_only() {
    use climbid_engine_topo::pack::testing as pk;
    let (d, mail) = digest_server(0, true);
    let friend = signed_in(&d.app, FRIEND).await;
    let east = signed_in(&d.app, EAST).await;
    let set_daily = |cookie: &str, origin: Option<&str>, daily: bool| {
        admin_req(
            "PUT",
            "/web/digest",
            Some(cookie),
            origin,
            Some(serde_json::json!({ "daily": daily })),
        )
    };
    // Regular climbers have no digest.
    let (s, _, _) = send(&d.app, get("/web/digest", Some(&friend))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = send(&d.app, set_daily(&friend, Some(ORIGIN), true)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = send(&d.app, get("/web/digest", None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // A write needs our origin and a proper body.
    let (s, _, _) = send(&d.app, set_daily(&east, Some(EVIL), false)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = send(
        &d.app,
        admin_req(
            "PUT",
            "/web/digest",
            Some(&east),
            Some(ORIGIN),
            Some(serde_json::json!({"daily": "no"})),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (_, _, body) = send(&d.app, get("/web/digest", Some(&east))).await;
    assert_eq!(json(&body)["daily"], true);

    let (s, _, body) = send(&d.app, set_daily(&east, Some(ORIGIN), false)).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(
        json(&body),
        serde_json::json!({"daily": false, "available": true})
    );
    report_on(&d, &friend, pk::FLATIRON).await;
    let now = unix_now();
    assert_eq!(
        climbid_engine_server::digest::run_once(&d.server, now).await,
        2
    );
    assert_eq!(sent_to(&mail), [CRAG, PERRY]);
    take_sent(&mail);

    // On again: the next digest has what came since the last one they got
    // (none yet, so the last day).
    let (s, _, _) = send(&d.app, set_daily(&east, Some(ORIGIN), true)).await;
    assert_eq!(s, StatusCode::OK);
    until(now).await;
    report_on(&d, &friend, pk::FLATIRON).await;
    let tomorrow = climbid_engine_server::digest::slot_at(now, 14) + 86_400;
    assert_eq!(
        climbid_engine_server::digest::run_once(&d.server, tomorrow).await,
        3
    );
    let sent = take_sent(&mail);
    let to_east = sent.iter().find(|e| e.to == EAST).unwrap();
    assert!(to_east.text.contains("2 open reports"), "{}", to_east.text);
}

#[tokio::test]
async fn without_a_digest_hour_nothing_is_sent_and_the_box_stays_hidden() {
    use climbid_engine_topo::pack::testing as pk;
    let (d, mail) = digest_server(0, false);
    let friend = signed_in(&d.app, FRIEND).await;
    let east = signed_in(&d.app, EAST).await;
    report_on(&d, &friend, pk::FLATIRON).await;
    assert_eq!(
        climbid_engine_server::digest::run_once(&d.server, unix_now()).await,
        0
    );
    assert!(mail.sent.lock().unwrap().is_empty());
    let (_, _, body) = send(&d.app, get("/web/digest", Some(&east))).await;
    assert_eq!(json(&body)["available"], false);
    // Nor without a mailer.
    let app = server();
    let crag = signed_in(&app, CRAG).await;
    let (s, _, body) = send(&app, get("/web/digest", Some(&crag))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(json(&body)["available"], false);
}
