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
        // The page shows it as being updated.
        self.proxy_configuration_changed();
        let vault = self.core.vault.clone();
        let now = now_ms();
        self.core.db_then(
            move |conn| {
                let source = subscriptions::source(conn, vault.as_ref(), id)?;
                if source.is_some() {
                    subscriptions::record_attempt(conn, id, now)?;
                }
                Ok(source)
            },
            move |app, result| match result {
                Ok(Some(source)) => app.fetch_subscription(source, reply),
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

    fn fetch_subscription(&mut self, source: subscriptions::Source, reply: Option<Responder>) {
        let id = source.id;
        let Some(address) = keys::subscription_address(source.url.expose()) else {
            self.subscription_failed(id, "bad_address", reply, true);
            return;
        };
        let trusted = source
            .trusted
            .as_deref()
            .and_then(subscription::parse_fingerprint);
        // The device is named only as the user allowed, and only over https.
        let device = (source.device && address.scheme() == "https")
            .then(|| DeviceHeaders::for_this_install(self.core.paths.root()).ok())
            .flatten();
        let events = self.core.events.clone();
        let allow_insecure = source.allow_insecure;
        let group = source.group;
        self.core
            .proxy
            .fetch_keys(address, trusted, device, move |result| {
                // On the network runtime: the rest happens on the window's
                // thread.
                let _ = events.send_event(UserEvent::Task(Box::new(move |app: &mut App| {
                    app.apply_subscription(id, result, allow_insecure, group, reply)
                })));
            });
    }

    fn apply_subscription(
        &mut self,
        id: i64,
        result: Result<FetchedSubscription, FetchError>,
        allow_insecure: bool,
        group: String,
        reply: Option<Responder>,
    ) {
        let fetched = match result {
            Ok(fetched) => fetched,
            Err(err) => {
                tracing::info!(id, code = err.code(), "a subscription could not be fetched");
                self.subscription_failed(id, err.code(), reply, true);
                return;
            }
        };
        // Read with the consent given when the subscription was added: a
        // key that needs more is left out, never taken silently.
        let read = keys::read_limited(&fetched.text, allow_insecure);
        let accepted: Vec<_> = read
            .keys
            .iter()
            .filter_map(|key| key.outcome.as_ref().ok().cloned())
            .collect();
        let rejected = read.keys.len() - accepted.len();
        let meta = fetched.meta;
        let vault = self.core.vault.clone();
        let now = now_ms();
        self.core.db_then(
            move |conn| {
                let applied = subscriptions::apply(
                    conn,
                    vault.as_ref(),
                    id,
                    &accepted,
                    rejected,
                    &meta,
                    &group,
                    now,
                )?;
                Ok((applied, service::load(conn, vault.as_ref())?))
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
                                    "the subscription gave no key that can be used",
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
