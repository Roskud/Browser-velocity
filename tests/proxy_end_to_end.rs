//! The proxy path end to end, on the public API and with real sockets:
//! a proxy stored in a database file, the gateway the web engine would be
//! pointed at, a stand-in proxy that insists on the stored credentials, and
//! an origin server.

use std::{
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use velocity_browser::{
    proxy::{
        config::ProxyMode,
        model::{ProxyInput, ProxyKind},
        rules::RuleAction,
        service::{Notifier, ProxyEvent, ProxyService},
        store::{self, RuleInput},
        testkit::{HttpOrigin, MockProxy, OriginBehavior, ProxyBehavior},
        upstream::{read_head, TlsSettings, MAX_HEAD_BYTES},
    },
    security::vault::{MemoryVault, SecretVault},
    settings::Settings,
    storage::{Db, PROFILE_SCHEMA},
};

const USER: &str = "alice";
const PASSWORD: &str = "Zq7-integration-secret-91";

struct Setup {
    dir: tempfile::TempDir,
    db: Db,
    vault: Arc<dyn SecretVault>,
    settings: Settings,
    service: ProxyService,
    _events: mpsc::Receiver<ProxyEvent>,
}

impl Setup {
    fn new() -> Setup {
        let dir = tempfile::tempdir().expect("temporary directory");
        let db = Db::open(&dir.path().join("velocity.db"), &PROFILE_SCHEMA).expect("database");
        let (_tx, events) = mpsc::channel();
        Setup {
            dir,
            db,
            vault: Arc::new(MemoryVault::new()),
            settings: Settings {
                // The servers of these tests are on the loopback interface,
                // which the browser would otherwise reach directly.
                proxy_bypass_lan: false,
                ..Settings::default()
            },
            service: ProxyService::with_tls(
                TlsSettings::with_roots(rustls::RootCertStore::empty()).expect("TLS settings"),
            ),
            _events: events,
        }
    }

    fn add_proxy(&self, kind: ProxyKind, port: u16) -> i64 {
        let draft = ProxyInput {
            name: "Stand-in proxy".into(),
            kind: Some(kind),
            host: "127.0.0.1".into(),
            port: u32::from(port),
            username: USER.into(),
            password: Some(PASSWORD.into()),
            ..ProxyInput::default()
        }
        .validate()
        .expect("valid proxy");
        let vault = self.vault.clone();
        self.db
            .call(move |conn| store::insert(conn, vault.as_ref(), &draft))
            .expect("proxy stored")
    }

    /// Starts the service the way the browser does and returns the port the
    /// web engine would be given.
    fn start(&mut self) -> u16 {
        let (tx, rx) = mpsc::channel();
        self._events = rx;
        let tx = Mutex::new(tx);
        let notifier: Notifier = Arc::new(move |event| {
            let _ = tx.lock().unwrap().send(event);
        });
        self.service.start(
            &self.db,
            &self.settings,
            self.vault.clone(),
            notifier,
            "integration",
        );
        self.service
            .default_gateway_port()
            .expect("a gateway runs when a proxy is in use")
    }

    fn block_on<F: std::future::Future>(&mut self, future: F) -> F::Output {
        self.service
            .runtime_handle()
            .expect("network runtime")
            .block_on(future)
    }
}

/// A plain-HTTP request through the gateway: `Ok(body)` for a 200 answer,
/// otherwise `Err(response head)`.
async fn get_through(port: u16, url: &str) -> Result<String, String> {
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .map_err(|e| e.to_string())?;
    let host = url::Url::parse(url)
        .map_err(|e| e.to_string())?
        .host_str()
        .unwrap_or_default()
        .to_string();
    stream
        .write_all(format!("GET {url} HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let (head, mut body) = read_head(&mut stream, MAX_HEAD_BYTES)
        .await
        .map_err(|e| e.to_string())?;
    let head = String::from_utf8_lossy(&head).into_owned();
    if !head.starts_with("HTTP/1.1 200 ") {
        return Err(head);
    }
    let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut body)).await;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[test]
fn stored_credentials_reach_the_proxy_and_nobody_else() {
    let mut setup = Setup::new();
    let (proxy, origin) = setup.block_on(async {
        let origin = HttpOrigin::start(OriginBehavior::text("hello from the origin")).await;
        let proxy = MockProxy::http(ProxyBehavior {
            credentials: Some((USER.into(), PASSWORD.into())),
            // The page's host exists only behind this proxy.
            map_all_to: Some(origin.port()),
            ..ProxyBehavior::default()
        })
        .await;
        (proxy, origin)
    });
    let id = setup.add_proxy(ProxyKind::Http, proxy.port());
    setup.settings.proxy_mode = ProxyMode::Fixed;
    setup.settings.proxy_active_id = Some(id);
    let gateway = setup.start();

    let body = setup
        .block_on(get_through(
            gateway,
            "http://only-behind-the-proxy.invalid/page",
        ))
        .expect("the page loads through gateway and proxy");
    assert_eq!(body, "hello from the origin");

    // The proxy was given the stored credentials...
    let seen = proxy.requests();
    assert!(
        seen.iter()
            .any(|r| r.authorization.as_deref() == Some(&format!("{USER}:{PASSWORD}"))),
        "{seen:?}"
    );
    // ...and the web site was not: no proxy credentials in what it received.
    let received = origin.requests();
    assert_eq!(received.len(), 1);
    assert!(received[0].header("proxy-authorization").is_none());
    assert!(received[0].header("authorization").is_none());

    // On disk the password is not readable: not in the database file, not in
    // its write-ahead log.
    setup.db.flush();
    let mut files = 0;
    for entry in std::fs::read_dir(setup.dir.path()).unwrap().flatten() {
        let bytes = std::fs::read(entry.path()).unwrap();
        assert!(
            !contains(&bytes, PASSWORD.as_bytes()),
            "{} contains the password",
            entry.path().display()
        );
        files += 1;
    }
    assert!(files >= 1);
    // The user name is stored (it is shown in the list); the password column
    // holds a vault blob.
    let (username, has_secret): (String, bool) = setup
        .db
        .call(move |conn| {
            Ok(conn.query_row(
                "SELECT username, secret IS NOT NULL FROM proxies WHERE id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!(username, USER);
    assert!(has_secret);
    setup.service.shutdown();
}

#[test]
fn a_dead_proxy_is_not_replaced_by_a_direct_connection() {
    let mut setup = Setup::new();
    let (proxy, origin) = setup.block_on(async {
        // What it serves doubles as the answer of the check service
        // (see `proxy_check_url` below).
        let origin = HttpOrigin::start(OriginBehavior::text("ip=203.0.113.20\n")).await;
        let proxy = MockProxy::http(ProxyBehavior {
            credentials: Some((USER.into(), PASSWORD.into())),
            ..ProxyBehavior::default()
        })
        .await;
        (proxy, origin)
    });
    let id = setup.add_proxy(ProxyKind::Http, proxy.port());
    setup.settings.proxy_mode = ProxyMode::Fixed;
    setup.settings.proxy_active_id = Some(id);
    // The re-check of a proxy that went down asks this address through it.
    setup.settings.proxy_check_url = format!("http://127.0.0.1:{}/check", origin.port());
    assert!(
        setup.settings.proxy_kill_switch,
        "a mandatory proxy is the default"
    );
    let gateway = setup.start();
    // The destination is a real server this machine can reach directly, so
    // a direct connection would succeed - if one were made.
    let url = format!("http://127.0.0.1:{}/", origin.port());

    assert_eq!(
        setup.block_on(get_through(gateway, &url)).as_deref(),
        Ok("ip=203.0.113.20\n"),
        "through the working proxy first"
    );
    let before = origin.requests().len();

    proxy.set_failing(true);
    for _ in 0..3 {
        let refused = setup
            .block_on(get_through(gateway, &url))
            .expect_err("no proxy, no page");
        // The refusal comes from the gateway itself, and what it sends
        // could be read by the page: no reason, no proxy name.
        assert!(refused.starts_with("HTTP/1.1 503 "), "{refused}");
        assert!(!refused.contains("X-Velocity-Gateway"), "{refused}");
        assert!(!refused.contains("Stand-in"), "{refused}");
    }
    // The browser's error page gets the reason from the router.
    assert_eq!(
        setup
            .service
            .router()
            .problem_for("127.0.0.1")
            .map(|problem| problem.code),
        Some("kill_switch".to_string())
    );
    assert_eq!(
        origin.requests().len(),
        before,
        "the server was not contacted while the proxy was down"
    );

    // Back in service. Nobody has to wait for the scheduled re-check (a
    // minute by default): the refused attempts themselves ask for one.
    proxy.set_failing(false);
    let started = std::time::Instant::now();
    let mut recovered = false;
    while started.elapsed() < Duration::from_secs(20) {
        if setup.block_on(get_through(gateway, &url)).is_ok() {
            recovered = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    assert!(recovered, "the proxy is used again once it answers");
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "recovery took {:?}, the scheduled re-check interval is 60 s",
        started.elapsed()
    );
    setup.service.shutdown();
}

#[test]
fn site_rules_decide_by_destination_host() {
    let mut setup = Setup::new();
    let (proxy, origin) = setup.block_on(async {
        let origin = HttpOrigin::start(OriginBehavior::text("origin")).await;
        let proxy = MockProxy::http(ProxyBehavior {
            credentials: Some((USER.into(), PASSWORD.into())),
            map_all_to: Some(origin.port()),
            ..ProxyBehavior::default()
        })
        .await;
        (proxy, origin)
    });
    let id = setup.add_proxy(ProxyKind::Http, proxy.port());
    setup
        .db
        .call(move |conn| {
            for (pattern, action, proxy_id) in [
                ("127.0.0.1", RuleAction::Direct, None),
                ("blocked.invalid", RuleAction::Block, None),
                ("via-proxy.invalid", RuleAction::Proxy, Some(id)),
            ] {
                store::insert_rule(
                    conn,
                    &RuleInput {
                        pattern: pattern.into(),
                        action,
                        proxy_id,
                        proxy_pool: None,
                        enabled: true,
                        note: String::new(),
                    },
                )?
                .expect("valid rule");
            }
            Ok(())
        })
        .unwrap();
    setup.settings.proxy_mode = ProxyMode::Fixed;
    setup.settings.proxy_active_id = Some(id);
    let gateway = setup.start();
    assert_eq!(service_rules(&setup), 3);

    // Rule "direct": the proxy never hears of it.
    let direct = format!("http://127.0.0.1:{}/direct", origin.port());
    assert_eq!(
        setup.block_on(get_through(gateway, &direct)).as_deref(),
        Ok("origin")
    );
    assert!(proxy.requests().is_empty(), "{:?}", proxy.requests());

    // Rule "block": refused by the gateway, nothing goes anywhere.
    let reached = origin.requests().len();
    let refused = setup
        .block_on(get_through(gateway, "http://blocked.invalid/"))
        .expect_err("blocked by rule");
    assert!(refused.starts_with("HTTP/1.1 403 "), "{refused}");
    assert_eq!(
        setup
            .service
            .router()
            .problem_for("blocked.invalid")
            .map(|problem| problem.code),
        Some("blocked_by_rule".to_string())
    );
    assert_eq!(origin.requests().len(), reached);
    assert!(proxy.requests().is_empty());

    // Rule "proxy", and a subdomain of it: through the proxy.
    for url in [
        "http://via-proxy.invalid/a",
        "http://cdn.via-proxy.invalid/b",
    ] {
        assert_eq!(
            setup.block_on(get_through(gateway, url)).as_deref(),
            Ok("origin"),
            "{url}"
        );
    }
    let targets: Vec<String> = proxy.requests().into_iter().map(|r| r.target).collect();
    assert_eq!(
        targets,
        ["via-proxy.invalid:80", "cdn.via-proxy.invalid:80"]
    );
    setup.service.shutdown();
}

#[test]
fn an_unlisted_destination_uses_the_default_even_with_a_proxied_referrer() {
    let mut setup = Setup::new();
    let (proxy, origin) = setup.block_on(async {
        let origin = HttpOrigin::start(OriginBehavior::text("origin")).await;
        let proxy = MockProxy::http(ProxyBehavior {
            credentials: Some((USER.into(), PASSWORD.into())),
            map_all_to: Some(origin.port()),
            ..ProxyBehavior::default()
        })
        .await;
        (proxy, origin)
    });
    let id = setup.add_proxy(ProxyKind::Http, proxy.port());
    setup
        .db
        .call(move |conn| {
            store::insert_rule(
                conn,
                &RuleInput {
                    pattern: "page.invalid\napi.vendor.invalid".into(),
                    action: RuleAction::Proxy,
                    proxy_id: Some(id),
                    proxy_pool: None,
                    enabled: true,
                    note: String::new(),
                },
            )?
            .expect("valid rule");
            Ok(())
        })
        .unwrap();

    // A connection's destination (not its Referer) is what the gateway
    // routes. Check both regular HTTP and HTTPS's initial CONNECT.
    let origin_port = origin.port();
    setup.settings.proxy_mode = ProxyMode::Direct;
    let gateway = setup.start();
    let check = |setup: &mut Setup| {
        setup.block_on(async {
            let resource = format!("http://127.0.0.1:{origin_port}/resource");
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", gateway)).await.unwrap();
            stream.write_all(format!(
                "GET {resource} HTTP/1.1\r\nHost: 127.0.0.1:{origin_port}\r\nReferer: http://page.invalid/\r\nConnection: close\r\n\r\n",
            ).as_bytes()).await.unwrap();
            let (response, _) = read_head(&mut stream, MAX_HEAD_BYTES).await.unwrap();
            assert!(response.starts_with(b"HTTP/1.1 200 "), "{}", String::from_utf8_lossy(&response));
            for target in [
                "page.invalid:443".to_string(),
                "api.vendor.invalid:443".to_string(),
                format!("127.0.0.1:{origin_port}"),
            ] {
                let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", gateway)).await.unwrap();
                stream.write_all(format!(
                    "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n",
                ).as_bytes()).await.unwrap();
                let (response, _) = read_head(&mut stream, MAX_HEAD_BYTES).await.unwrap();
                assert!(response.starts_with(b"HTTP/1.1 200 "), "{target}: {response:?}");
            }
        });
    };
    let targets = || {
        proxy
            .requests()
            .into_iter()
            .map(|request| request.target)
            .collect::<Vec<_>>()
    };
    check(&mut setup);
    assert_eq!(targets(), ["page.invalid:443", "api.vendor.invalid:443"]);

    setup.settings.proxy_mode = ProxyMode::Fixed;
    setup.settings.proxy_active_id = Some(id);
    setup.service.apply_settings(&setup.settings);
    check(&mut setup);
    let loopback = format!("127.0.0.1:{origin_port}");
    assert_eq!(
        &targets()[2..],
        [
            loopback.as_str(),
            "page.invalid:443",
            "api.vendor.invalid:443",
            loopback.as_str()
        ]
    );
    setup.service.shutdown();
}

#[test]
fn stored_automatic_rule_uses_its_subscription_pool_and_only_its_destination() {
    let mut setup = Setup::new();
    let (own, other, pooled, direct) = setup.block_on(async {
        let pooled = HttpOrigin::start(OriginBehavior::text("pooled route")).await;
        let direct = HttpOrigin::start(OriginBehavior::text("default route")).await;
        let proxy = |port| ProxyBehavior {
            credentials: Some((USER.into(), PASSWORD.into())),
            map_all_to: Some(port),
            ..ProxyBehavior::default()
        };
        let own = MockProxy::http(proxy(pooled.port())).await;
        let other = MockProxy::http(proxy(direct.port())).await;
        (own, other, pooled, direct)
    });
    let own_id = setup.add_proxy(ProxyKind::Http, own.port());
    let other_id = setup.add_proxy(ProxyKind::Http, other.port());
    setup
        .db
        .call(move |conn| {
            let code = format!("pool:{}", "a".repeat(64));
            for (source, proxy_id) in [(7, own_id), (8, other_id)] {
                conn.execute(
                "INSERT INTO proxy_subscriptions (id, secret, created_at) VALUES (?1, x'00', 11)",
                [source],
            )?;
                conn.execute(
                    "UPDATE proxies SET subscription_id=?1 WHERE id=?2",
                    [source, proxy_id],
                )?;
                conn.execute(
                    "INSERT INTO proxy_subscription_pools VALUES (?1, ?2, 'AI')",
                    rusqlite::params![source, code],
                )?;
                conn.execute(
                    "INSERT INTO proxy_subscription_pool_members VALUES (?1, ?2, ?3)",
                    rusqlite::params![source, code, proxy_id],
                )?;
            }
            store::insert_rule(
                conn,
                &RuleInput {
                    pattern: "service.invalid".into(),
                    action: RuleAction::Proxy,
                    proxy_id: None,
                    proxy_pool: Some(velocity_browser::proxy::rules::RulePool {
                        subscription_id: 7,
                        code,
                    }),
                    enabled: true,
                    note: String::new(),
                },
            )?
            .expect("valid rule");
            Ok(())
        })
        .unwrap();

    setup.settings.proxy_mode = ProxyMode::Direct;
    let gateway = setup.start();
    assert_eq!(
        setup
            .block_on(get_through(gateway, "http://service.invalid/"))
            .as_deref(),
        Ok("pooled route")
    );
    let unmatched = format!("http://127.0.0.1:{}/default", direct.port());
    assert_eq!(
        setup.block_on(get_through(gateway, &unmatched)).as_deref(),
        Ok("default route")
    );
    assert_eq!(own.requests().len(), 1);
    assert_eq!(pooled.requests().len(), 1);
    assert!(other.requests().is_empty());
    setup.service.shutdown();
}

fn service_rules(setup: &Setup) -> usize {
    setup.service.rules().len()
}

#[test]
fn loading_the_configuration_never_yields_a_password_to_the_caller() {
    // What the UI layer receives when it lists proxies carries no password
    // field at all - only whether one is stored.
    let setup = Setup::new();
    let id = setup.add_proxy(ProxyKind::Socks5, 1080);
    let listed = setup
        .db
        .call(move |conn| Ok(serde_json::to_string(&store::list(conn)?).unwrap()))
        .unwrap();
    assert!(listed.contains(USER));
    assert!(listed.contains("\"has_password\":true"), "{listed}");
    assert!(!listed.contains(PASSWORD), "{listed}");
    let _ = id;
}
