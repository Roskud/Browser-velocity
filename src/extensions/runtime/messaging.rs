//! Messages between an extension's parts: `runtime.sendMessage` and
//! `onMessage`, `tabs.sendMessage`, and long-lived ports (`runtime.connect`,
//! `tabs.connect`, `onConnect`, `onDisconnect`).
//!
//! The router knows each running part of each extension - its background,
//! its pages (popup, options, a tab or window of its own) and its content
//! scripts in each frame of each tab - and decides who receives a message
//! and whose answer is the sender's. It delivers nothing itself: it says
//! what is to be delivered, and the engine's layer delivers it.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

/// A tab, as the browser numbers them.
pub type TabId = u64;

/// Where a part of an extension runs.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Place {
    /// Its background (service worker or page).
    Background,
    /// One of its own pages: a popup, its options, a tab or a window of
    /// its own. The number is the browser's, for this page.
    Page(u64),
    /// Its content scripts in a frame of a tab (0 is the top frame).
    ContentScript { tab: TabId, frame: u64 },
}

/// A running part of an extension.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Endpoint {
    pub extension: String,
    pub place: Place,
}

/// Who sent a message, as `onMessage`'s `sender` describes it.
#[derive(Debug, Clone, PartialEq)]
pub struct Sender {
    pub endpoint: Endpoint,
    /// The address of the page or frame it came from.
    pub url: String,
}

/// A message on its way: to whom, from whom, and the call it answers.
#[derive(Debug, Clone, PartialEq)]
pub struct Delivery {
    pub to: Endpoint,
    pub from: Sender,
    pub message: Value,
    /// The sender's call, for the answer (`sendResponse`).
    pub call: u64,
}

/// What became of a `sendMessage`.
#[derive(Debug, Clone, PartialEq)]
pub enum Sent {
    /// These are to receive it; the first answer goes back.
    To(Vec<Delivery>),
    /// Nobody receives it: Chrome's `lastError`.
    Nobody(&'static str),
}

/// The words of Chrome's `lastError` when nobody receives a message.
pub const NO_RECEIVER: &str = "Could not establish connection. Receiving end does not exist.";

/// A port between two parts.
#[derive(Debug, Clone, PartialEq)]
pub struct Port {
    pub id: u64,
    pub name: String,
    pub opener: Endpoint,
    pub other: Endpoint,
}

#[derive(Default)]
pub struct Router {
    running: BTreeSet<Endpoint>,
    ports: BTreeMap<u64, Port>,
    /// Calls still waiting for an answer: who asked, and who may answer.
    waiting: BTreeMap<u64, (Endpoint, BTreeSet<Endpoint>)>,
    next_call: u64,
    next_port: u64,
}

impl Router {
    /// A part started running (its page or frame loaded).
    pub fn started(&mut self, endpoint: Endpoint) {
        self.running.insert(endpoint);
    }

    /// The parts of `extension` that run now (for its events).
    pub fn running_of(&self, extension: &str) -> Vec<Endpoint> {
        self.running
            .iter()
            .filter(|endpoint| endpoint.extension == extension)
            .cloned()
            .collect()
    }

    /// Is this part running?
    pub fn is_running(&self, endpoint: &Endpoint) -> bool {
        self.running.contains(endpoint)
    }

    /// A part stopped (its page closed or went elsewhere): the ports it had
    /// close, and those are returned for `onDisconnect` on their other end;
    /// calls it was to answer no longer wait for it.
    pub fn stopped(&mut self, endpoint: &Endpoint) -> Vec<(Port, Endpoint)> {
        self.running.remove(endpoint);
        for (_, answerers) in self.waiting.values_mut() {
            answerers.remove(endpoint);
        }
        let closed: Vec<u64> = self
            .ports
            .values()
            .filter(|port| port.opener == *endpoint || port.other == *endpoint)
            .map(|port| port.id)
            .collect();
        closed
            .into_iter()
            .filter_map(|id| self.ports.remove(&id))
            .map(|port| {
                let other = if port.opener == *endpoint {
                    port.other.clone()
                } else {
                    port.opener.clone()
                };
                (port, other)
            })
            .collect()
    }

    /// A tab closed: every part in it stops.
    pub fn tab_closed(&mut self, tab: TabId) -> Vec<(Port, Endpoint)> {
        let gone: Vec<Endpoint> = self
            .running
            .iter()
            .filter(|endpoint| matches!(endpoint.place, Place::ContentScript { tab: t, .. } if t == tab))
            .cloned()
            .collect();
        gone.iter()
            .flat_map(|endpoint| self.stopped(endpoint))
            .collect()
    }

    fn call(&mut self, asker: &Endpoint, to: &[Endpoint]) -> u64 {
        self.next_call += 1;
        self.waiting.insert(
            self.next_call,
            (asker.clone(), to.iter().cloned().collect()),
        );
        self.next_call
    }

    /// `runtime.sendMessage` from `from`: to the extension's own parts that
    /// are not content scripts, other than the sender itself.
    pub fn send_to_extension(&mut self, from: Sender, message: Value) -> Sent {
        let to: Vec<Endpoint> = self
            .running
            .iter()
            .filter(|endpoint| {
                endpoint.extension == from.endpoint.extension
                    && !matches!(endpoint.place, Place::ContentScript { .. })
                    && **endpoint != from.endpoint
            })
            .cloned()
            .collect();
        self.deliver(from, message, to)
    }

    /// `tabs.sendMessage(tab, message, {frameId})` from `from`: to the
    /// extension's content scripts in that tab (one frame, if named).
    pub fn send_to_tab(
        &mut self,
        from: Sender,
        tab: TabId,
        frame: Option<u64>,
        message: Value,
    ) -> Sent {
        let to: Vec<Endpoint> = self
            .running
            .iter()
            .filter(|endpoint| {
                endpoint.extension == from.endpoint.extension
                    && matches!(endpoint.place, Place::ContentScript { tab: t, frame: f }
                        if t == tab && frame.is_none_or(|wanted| wanted == f))
            })
            .cloned()
            .collect();
        self.deliver(from, message, to)
    }

    fn deliver(&mut self, from: Sender, message: Value, to: Vec<Endpoint>) -> Sent {
        if to.is_empty() {
            return Sent::Nobody(NO_RECEIVER);
        }
        let call = self.call(&from.endpoint, &to);
        Sent::To(
            to.into_iter()
                .map(|endpoint| Delivery {
                    to: endpoint,
                    from: from.clone(),
                    message: message.clone(),
                    call,
                })
                .collect(),
        )
    }

    /// `answerer` answered `call` (`sendResponse`, or a promise its
    /// listener returned): the sender, if this is the first answer from one
    /// it was sent to. Later answers, and answers from others, go nowhere.
    pub fn answered(&mut self, call: u64, answerer: &Endpoint) -> Option<Endpoint> {
        let (_, answerers) = self.waiting.get(&call)?;
        if !answerers.contains(answerer) {
            return None;
        }
        self.waiting.remove(&call).map(|(asker, _)| asker)
    }

    /// Every one it was sent to has said it will not answer (no listener
    /// kept the channel open): the sender gets no answer - `undefined` - and
    /// is told so.
    pub fn will_not_answer(&mut self, call: u64, answerer: &Endpoint) -> Option<Endpoint> {
        let (_, answerers) = self.waiting.get_mut(&call)?;
        answerers.remove(answerer);
        if answerers.is_empty() {
            return self.waiting.remove(&call).map(|(asker, _)| asker);
        }
        None
    }

    /// `runtime.connect` / `tabs.connect`: a port from `opener` to `other`,
    /// if that part runs.
    pub fn connect(&mut self, opener: Endpoint, other: Endpoint, name: &str) -> Option<Port> {
        if !self.running.contains(&other) || opener.extension != other.extension {
            return None;
        }
        self.next_port += 1;
        let port = Port {
            id: self.next_port,
            name: name.chars().take(256).collect(),
            opener,
            other,
        };
        self.ports.insert(port.id, port.clone());
        Some(port)
    }

    /// The other end of `port`, for a `postMessage` from `from`; None if
    /// the port is closed or `from` is not on it.
    pub fn post(&self, port: u64, from: &Endpoint) -> Option<&Endpoint> {
        let port = self.ports.get(&port)?;
        if port.opener == *from {
            Some(&port.other)
        } else if port.other == *from {
            Some(&port.opener)
        } else {
            None
        }
    }

    /// `port.disconnect()` from `from`: the other end, for `onDisconnect`.
    pub fn disconnect(&mut self, port: u64, from: &Endpoint) -> Option<Endpoint> {
        let other = self.post(port, from)?.clone();
        self.ports.remove(&port);
        Some(other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(extension: &str, place: Place) -> Endpoint {
        Endpoint {
            extension: extension.into(),
            place,
        }
    }

    fn sender(endpoint: &Endpoint) -> Sender {
        Sender {
            endpoint: endpoint.clone(),
            url: "https://www.youtube.com/".into(),
        }
    }

    fn setup() -> (Router, Endpoint, Endpoint, Endpoint, Endpoint) {
        let mut router = Router::default();
        let background = at("ext", Place::Background);
        let popup = at("ext", Place::Page(1));
        let top = at("ext", Place::ContentScript { tab: 7, frame: 0 });
        let frame = at("ext", Place::ContentScript { tab: 7, frame: 3 });
        for endpoint in [&background, &popup, &top, &frame] {
            router.started(endpoint.clone());
        }
        // Another extension's parts never receive this one's messages.
        router.started(at("other", Place::Background));
        router.started(at("other", Place::ContentScript { tab: 7, frame: 0 }));
        (router, background, popup, top, frame)
    }

    #[test]
    fn a_content_script_s_message_goes_to_its_extension_s_pages_and_background() {
        let (mut router, background, popup, top, _) = setup();
        let Sent::To(deliveries) = router.send_to_extension(sender(&top), json!({"site": true}))
        else {
            panic!("delivered");
        };
        let to: Vec<_> = deliveries.iter().map(|d| d.to.clone()).collect();
        assert_eq!(to, [background.clone(), popup.clone()]);
        // The popup's own message does not come back to it.
        let Sent::To(deliveries) = router.send_to_extension(sender(&popup), json!(1)) else {
            panic!("delivered");
        };
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].to, background);
    }

    #[test]
    fn a_tab_s_message_goes_to_its_content_scripts_or_one_frame() {
        let (mut router, _, popup, top, frame) = setup();
        let Sent::To(all) = router.send_to_tab(sender(&popup), 7, None, json!("flip")) else {
            panic!("delivered");
        };
        assert_eq!(
            all.iter().map(|d| d.to.clone()).collect::<Vec<_>>(),
            [top.clone(), frame]
        );
        let Sent::To(one) = router.send_to_tab(sender(&popup), 7, Some(0), json!("flip")) else {
            panic!("delivered");
        };
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].to, top);
        assert_eq!(
            router.send_to_tab(sender(&popup), 8, None, json!(1)),
            Sent::Nobody(NO_RECEIVER)
        );
    }

    #[test]
    fn the_first_answer_goes_back_and_the_rest_nowhere() {
        let (mut router, background, popup, top, _) = setup();
        let Sent::To(deliveries) = router.send_to_extension(sender(&top), json!("q")) else {
            panic!("delivered");
        };
        let call = deliveries[0].call;
        assert_eq!(router.answered(call, &at("other", Place::Background)), None);
        assert_eq!(router.answered(call, &background), Some(top.clone()));
        assert_eq!(router.answered(call, &popup), None);
        // Nobody keeps the channel open: the sender is told when the last
        // one says so.
        let Sent::To(deliveries) = router.send_to_extension(sender(&top), json!("q")) else {
            panic!("delivered");
        };
        let call = deliveries[0].call;
        assert_eq!(router.will_not_answer(call, &background), None);
        assert_eq!(router.will_not_answer(call, &popup), Some(top));
    }

    #[test]
    fn ports_carry_messages_and_close_with_either_end() {
        let (mut router, background, _, top, _) = setup();
        let port = router
            .connect(top.clone(), background.clone(), "switch")
            .unwrap();
        assert_eq!(router.post(port.id, &top), Some(&background));
        assert_eq!(router.post(port.id, &background), Some(&top));
        assert_eq!(router.post(port.id, &at("other", Place::Background)), None);
        // Not to another extension, nor to a part that does not run.
        assert!(router
            .connect(top.clone(), at("other", Place::Background), "x")
            .is_none());
        assert!(router
            .connect(top.clone(), at("ext", Place::Page(9)), "x")
            .is_none());
        // The tab closes: the background is told its port went.
        let closed = router.tab_closed(7);
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].1, background);
        assert_eq!(router.post(port.id, &background), None);
        let again = router
            .connect(background.clone(), at("ext", Place::Page(1)), "p")
            .unwrap();
        assert_eq!(
            router.disconnect(again.id, &background),
            Some(at("ext", Place::Page(1)))
        );
        assert_eq!(router.disconnect(again.id, &background), None);
    }
}
