//! Keeping VPN subscriptions up to date: when the browser starts, as often
//! as each panel asks (`profile-update-interval`, an hour if it does not
//! say), and when the user asks. What a fetched list changes is decided in
//! [`crate::proxy::subscriptions`]; this module only runs the steps on
//! their threads - the database, the network runtime, and back here.

use std::time::Duration;

use serde_json::json;

use super::{state::Responder, App, UserEvent};
use crate::{
    proxy::{
        device::DeviceHeaders,
        keys, service, subscriptions,
        vless::subscription::{self, FetchError, FetchedSubscription},
    },
    storage::now_ms,
    ui::ipc::CmdError,
};

/// How often the browser looks for subscriptions that are due.
pub(super) const CHECK_EVERY: Duration = Duration::from_secs(5 * 60);

impl App {
    /// Fetches every subscription that updates itself and is due.
    /// `at_start`: the browser has just started, and every one not fetched
    /// in the last few minutes is due.
    pub(super) fn refresh_due_subscriptions(&mut self, at_start: bool) {
        // The self-test runs against local servers only.
        if self.core.args.self_test.is_some() {
            return;
        }
        let now = now_ms();
        self.core.db_then(
            move |conn| subscriptions::due(conn, now, at_start),
            |app, result| match result {
                Ok(ids) => {
                    for id in ids {
                        app.refresh_subscription(id, None);
                    }
                }
                Err(err) => tracing::warn!(%err, "cannot list the subscriptions that are due"),
            },
        );
    }

    /// Fetches subscription `id` now and applies its list. `reply` is
    /// answered with what changed (a refresh the user asked for).
    pub fn refresh_subscription(&mut self, id: i64, reply: Option<Responder>) {
        if !self.core.proxy.begin_refresh(id) {
            if let Some(reply) = reply {
                reply.send(Err(CmdError::new(
                    "subscription_busy",
                    "the subscription is being updated already",
                )));
            }
            return;
        }
        // Starting a fetch changes no traffic policy. Notify only managers.
        for win in self.windows.values() {
            win.proxy_page_event("proxy.changed", &serde_json::Value::Null);
        }
        let root = self.core.paths.root().to_path_buf();
        let vault = self.core.vault.clone();
        let now = now_ms();
        self.core.db_then(
            move |conn| {
                let source = subscriptions::source(conn, vault.as_ref(), id)?;
                if source.is_some() {
                    subscriptions::record_attempt(conn, id, now)?;
                }
                // This may lock, read and sync a file. Keep it off the window thread.
                Ok(source.map(|source| {
                    let device = (source.device
                        && keys::subscription_address(source.url.expose())
                            .is_some_and(|url| url.scheme() == "https"))
                    .then(|| DeviceHeaders::for_this_install(&root).ok())
                    .flatten();
                    (source, device)
                }))
            },
            move |app, result| match result {
                Ok(Some((source, device))) => app.fetch_subscription(source, device, reply),
                Ok(None) => app.subscription_failed(id, "not_found", reply, false),
                Err(err) => {
                    // The vault could not read the address: another Windows
                    // account, or another machine.
                    tracing::warn!(%err, "cannot read a subscription");
                    app.subscription_failed(id, "secret_unavailable", reply, true)
                }
            },
        );
    }

    fn fetch_subscription(
        &mut self,
        source: subscriptions::Source,
        device: Option<DeviceHeaders>,
        reply: Option<Responder>,
    ) {
        let id = source.id;
        let Some(address) = keys::subscription_address(source.url.expose()) else {
            self.subscription_failed(id, "bad_address", reply, true);
            return;
        };
        let trusted = source
            .trusted
            .as_deref()
            .and_then(subscription::parse_fingerprint);
        let events = self.core.events.clone();
        self.core
            .proxy
            .fetch_keys(address, trusted, device, move |result| {
                // On the network runtime: the rest happens on the window's
                // thread.
                let _ = events.send_event(UserEvent::Task(Box::new(move |app: &mut App| {
                    app.apply_subscription(source, result, reply)
                })));
            });
    }

    fn apply_subscription(
        &mut self,
        source: subscriptions::Source,
        result: Result<FetchedSubscription, FetchError>,
        reply: Option<Responder>,
    ) {
        let id = source.id;
        let vault = self.core.vault.clone();
        let now = now_ms();
        self.core.db_then(
            move |conn| {
                let vault = vault.as_ref();
                let applied = if !subscriptions::source_is_current(conn, vault, &source)? {
                    Err("not_found")
                } else {
                    match result {
                        Err(err) => {
                            subscriptions::record_failure(conn, id, err.code(), now)?;
                            Err(err.code())
                        }
                        Ok(fetched) => {
                            // Parse off the window thread and move each key straight
                            // into the batch, without cloning credentials.
                            let read = keys::read_limited(&fetched.text, source.allow_insecure);
                            let total = read.keys.len();
                            let accepted: Vec<_> = read
                                .keys
                                .into_iter()
                                .filter_map(|key| key.outcome.ok())
                                .collect();
                            subscriptions::apply_with_pools(
                                conn,
                                vault,
                                id,
                                &accepted,
                                total - accepted.len(),
                                &fetched.meta,
                                &source.group,
                                now,
                                if read.truncated {
                                    subscriptions::Feed::Truncated
                                } else {
                                    subscriptions::Feed::Complete(fetched.pools.as_deref())
                                },
                            )?
                        }
                    }
                };
                Ok((applied, service::load(conn, vault)?))
            },
            move |app, result| {
                app.core.proxy.end_refresh(id);
                match result {
                    Ok((applied, data)) => {
                        app.core.proxy.set_data(data, &app.core.settings);
                        app.proxy_configuration_changed();
                        if let Some(reply) = reply {
                            reply.send(match applied {
                                Ok(applied) => Ok(json!(applied)),
                                Err(code) => Err(CmdError::new(
                                    code,
                                    "the subscription could not be updated",
                                )),
                            });
                        }
                    }
                    Err(err) => {
                        tracing::warn!(%err, "cannot store an updated subscription");
                        app.proxy_configuration_changed();
                        if let Some(reply) = reply {
                            reply.send(Err(err.into()));
                        }
                    }
                }
            },
        );
    }

    /// Ends a refresh that did not get as far as a list: notes why (where
    /// `record`), shows it, and answers the user if they asked.
    fn subscription_failed(
        &mut self,
        id: i64,
        code: &'static str,
        reply: Option<Responder>,
        record: bool,
    ) {
        let vault = self.core.vault.clone();
        let now = now_ms();
        self.core.db_then(
            move |conn| {
                if record {
                    subscriptions::record_failure(conn, id, code, now)?;
                }
                service::load(conn, vault.as_ref())
            },
            move |app, result| {
                app.core.proxy.end_refresh(id);
                if let Ok(data) = result {
                    app.core.proxy.set_data(data, &app.core.settings);
                }
                app.proxy_configuration_changed();
                if let Some(reply) = reply {
                    reply.send(Err(CmdError::new(
                        code,
                        "the subscription could not be updated",
                    )));
                }
            },
        );
    }
}
