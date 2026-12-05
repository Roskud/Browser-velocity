/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use bitflags::bitflags;
use cookie::Cookie;
use log::warn;
use net_traits::pub_domains::registered_domain_name;
use net_traits::{CookieOperationId, ResourceThreads, SiteDescriptor};
use rustc_hash::FxHashMap;
use servo_constellation::NetworkPartitions;
use servo_url::ServoUrl;
use storage_traits::StorageThreads;
use storage_traits::webstorage_thread::{OriginDescriptor, WebStorageType};
use url::Url;

use crate::CookieSource;

bitflags! {
    /// Identifies categories of site data associated with a site.
    ///
    /// This type is used by `SiteDataManager` to query, describe, and manage
    /// different kinds of data stored by the user agent for a given site.
    ///
    /// Additional storage categories (e.g. IndexedDB) may be added in the
    /// future.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct StorageType: u8 {
        /// Corresponds to the HTTP cookies:
        /// <https://developer.mozilla.org/en-US/docs/Web/HTTP/Guides/Cookies>
        const Cookies = 1 << 0;

        /// Corresponds to the `localStorage` Web API:
        /// <https://developer.mozilla.org/en-US/docs/Web/API/Window/localStorage>
        const Local   = 1 << 1;

        /// Corresponds to the `sessionStorage` Web API:
        /// <https://developer.mozilla.org/en-US/docs/Web/API/Window/sessionStorage>
        const Session = 1 << 2;
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SiteData {
    name: String,
    storage_types: StorageType,
}

impl SiteData {
    pub fn new(name: impl Into<String>, storage_types: StorageType) -> SiteData {
        SiteData {
            name: name.into(),
            storage_types,
        }
    }

    pub fn name(&self) -> String {
        self.name.clone()
    }

    pub fn storage_types(&self) -> StorageType {
        self.storage_types
    }
}

/// The response data for a pending embedder cookie operation.
pub(crate) enum CookieOperationResponse {
    /// Cookies returned from a get operation.
    Cookies(Vec<Cookie<'static>>),
    /// Acknowledgement that a operation is completed.
    Done,
}

/// A callback for a pending embedder cookie operation,
/// paired with the [`CookieOperationResponse`].
enum CookieOperationCallback {
    Cookies(Box<dyn FnOnce(Vec<Cookie<'static>>)>),
    Done(Box<dyn FnOnce()>),
    DoneAfterResponses {
        // Velocity: `usize` (was `u8`): one response per network partition too.
        remaining_responses: usize,
        callback: Box<dyn FnOnce()>,
    },
}

/// Provides APIs for inspecting and managing site data.
///
/// `SiteDataManager` exposes information about data that is conceptually
/// associated with a site (equivalent to an eTLD+1), such as web exposed
/// storage mechanisms like `localStorage` and `sessionStorage`.
///
/// The manager can be used by embedders to list sites with stored data.
/// Support for site scoped management operations (e.g. clearing data for a
/// specific site) will be added in the future.
///
/// Note: Network layer state (such as the HTTP cache) is intentionally not
/// handled by `SiteDataManager`. That functionality lives in `NetworkManager`.
pub struct SiteDataManager {
    public_resource_threads: ResourceThreads,
    private_resource_threads: ResourceThreads,
    public_storage_threads: StorageThreads,
    private_storage_threads: StorageThreads,
    /// Velocity: the network partitions' data is the browser's data too.
    velocity_partitions: Arc<NetworkPartitions>,
    next_cookie_op_id: Cell<u64>,
    pending_cookie_callbacks: RefCell<FxHashMap<CookieOperationId, CookieOperationCallback>>,
}

impl SiteDataManager {
    pub(crate) fn new(
        public_resource_threads: ResourceThreads,
        private_resource_threads: ResourceThreads,
        public_storage_threads: StorageThreads,
        private_storage_threads: StorageThreads,
        velocity_partitions: Arc<NetworkPartitions>,
    ) -> Self {
        Self {
            public_resource_threads,
            private_resource_threads,
            public_storage_threads,
            private_storage_threads,
            velocity_partitions,
            next_cookie_op_id: Cell::new(0),
            pending_cookie_callbacks: RefCell::new(FxHashMap::default()),
        }
    }

    /// Return a list of sites that have associated site data.
    ///
    /// The returned list is filtered by the provided `storage_types` bitflags.
    /// Each [`SiteData`] entry represents a site (equivalent to an eTLD+1)
    /// and indicates which kinds of storage data are present for it (e.g.
    /// localStorage, sessionStorage).
    ///
    /// The returned list is sorted by site name.
    ///
    /// Both public and private storage are included in the result.
    pub fn site_data(&self, storage_types: StorageType) -> Vec<SiteData> {
        let mut all_sites: FxHashMap<String, StorageType> = FxHashMap::default();

        let mut add_sites = |sites: Vec<SiteDescriptor>, storage_type: StorageType| {
            for site in sites {
                all_sites
                    .entry(site.name)
                    .and_modify(|storage_types| *storage_types |= storage_type)
                    .or_insert(storage_type);
            }
        };

        if storage_types.contains(StorageType::Cookies) {
            let public_cookies = self.public_resource_threads.cookies();
            add_sites(public_cookies, StorageType::Cookies);

            let private_cookies = self.private_resource_threads.cookies();
            add_sites(private_cookies, StorageType::Cookies);
        }
        // Velocity: and every network partition's.
        let partitions = self.velocity_partitions.all_threads();
        if storage_types.contains(StorageType::Cookies) {
            for partition in &partitions {
                add_sites(partition.resource_threads.cookies(), StorageType::Cookies);
            }
        }

        let mut add_origins = |origins: Vec<OriginDescriptor>, storage_type: StorageType| {
            for origin in origins {
                let url =
                    ServoUrl::parse(&origin.name).expect("Should always be able to parse origins.");

                let Some(domain) = registered_domain_name(&url) else {
                    warn!("Failed to get a registered domain name for: {url}.");
                    continue;
                };
                let domain = domain.to_string();

                all_sites
                    .entry(domain)
                    .and_modify(|storage_types| *storage_types |= storage_type)
                    .or_insert(storage_type);
            }
        };

        if storage_types.contains(StorageType::Local) {
            let public_origins = self
                .public_storage_threads
                .webstorage_origins(WebStorageType::Local);
            add_origins(public_origins, StorageType::Local);

            let private_origins = self
                .private_storage_threads
                .webstorage_origins(WebStorageType::Local);
            add_origins(private_origins, StorageType::Local);

            for partition in &partitions {
                let origins = partition
                    .storage_threads
                    .webstorage_origins(WebStorageType::Local);
                add_origins(origins, StorageType::Local);
            }
        }

        if storage_types.contains(StorageType::Session) {
            let public_origins = self
                .public_storage_threads
                .webstorage_origins(WebStorageType::Session);
            add_origins(public_origins, StorageType::Session);

            let private_origins = self
                .private_storage_threads
                .webstorage_origins(WebStorageType::Session);
            add_origins(private_origins, StorageType::Session);

            for partition in &partitions {
                let origins = partition
                    .storage_threads
                    .webstorage_origins(WebStorageType::Session);
                add_origins(origins, StorageType::Session);
            }
        }

        let mut result: Vec<SiteData> = all_sites
            .into_iter()
            .map(|(name, storage_types)| SiteData::new(name, storage_types))
            .collect();

        result.sort_by_key(SiteData::name);

        result
    }

    /// Clear site data for the given sites.
    ///
    /// The clearing is restricted to the provided `storage_types` bitflags.
    /// Both public and private browsing data are affected.
    pub fn clear_site_data(&self, sites: &[&str], storage_types: StorageType) {
        // Velocity: in every network partition too.
        for partition in self.velocity_partitions.all_threads() {
            if storage_types.contains(StorageType::Cookies) {
                partition.resource_threads.clear_cookies_for_sites(sites);
            }
            if storage_types.contains(StorageType::Local) {
                partition
                    .storage_threads
                    .clear_webstorage_for_sites(WebStorageType::Local, sites);
            }
            if storage_types.contains(StorageType::Session) {
                partition
                    .storage_threads
                    .clear_webstorage_for_sites(WebStorageType::Session, sites);
            }
        }

        if storage_types.contains(StorageType::Cookies) {
            self.public_resource_threads.clear_cookies_for_sites(sites);
            self.private_resource_threads.clear_cookies_for_sites(sites);
        }

        if storage_types.contains(StorageType::Local) {
            self.public_storage_threads
                .clear_webstorage_for_sites(WebStorageType::Local, sites);
            self.private_storage_threads
                .clear_webstorage_for_sites(WebStorageType::Local, sites);
        }

        if storage_types.contains(StorageType::Session) {
            self.public_storage_threads
                .clear_webstorage_for_sites(WebStorageType::Session, sites);
            self.private_storage_threads
                .clear_webstorage_for_sites(WebStorageType::Session, sites);
        }
    }

    /// Clears all cookies from both the public and private cookie jars.
    ///
    /// An optional callback is provided for async operation.
    /// Velocity: forgets the private browsing session - cookies, web
    /// storage, HTTP cache, HTTP logins, HSTS, certificate exceptions,
    /// connections and TLS sessions of private views (servo-net-traits'
    /// `velocity_forget`). Call it once no private view is left: the next
    /// private view starts from nothing. Waits for the network's answer.
    pub fn velocity_forget_private(&self) {
        self.private_resource_threads.velocity_forget();
        for storage_type in [WebStorageType::Local, WebStorageType::Session] {
            let sites: Vec<String> = self
                .private_storage_threads
                .webstorage_origins(storage_type)
                .into_iter()
                .filter_map(|origin| {
                    let url = ServoUrl::parse(&origin.name).ok()?;
                    registered_domain_name(&url).map(|domain| domain.to_string())
                })
                .collect();
            let sites: Vec<&str> = sites.iter().map(String::as_str).collect();
            if !sites.is_empty() {
                self.private_storage_threads
                    .clear_webstorage_for_sites(storage_type, &sites);
            }
        }
    }

    pub fn clear_cookies(&self, callback: Option<Box<dyn FnOnce()>>) {
        // Velocity: every network partition's cookies too.
        let partitions = self.velocity_partitions.all_threads();
        match callback {
            None => {
                self.public_resource_threads.clear_cookies();
                self.private_resource_threads.clear_cookies();
                for partition in &partitions {
                    partition.resource_threads.clear_cookies();
                }
            },
            Some(callback) => {
                let id = self.next_operation_id();
                self.pending_cookie_callbacks.borrow_mut().insert(
                    id,
                    CookieOperationCallback::DoneAfterResponses {
                        remaining_responses: 2 + partitions.len(),
                        callback,
                    },
                );
                self.public_resource_threads.clear_cookies_async(id);
                self.private_resource_threads.clear_cookies_async(id);
                for partition in &partitions {
                    partition.resource_threads.clear_cookies_async(id);
                }
            },
        }
    }

    /// Delete all session cookies (cookies that have no expiry or max-age).
    ///
    /// Session cookies from both the public and private browsing session cookies are removed.
    /// An optional callback is provided for async operation.
    pub fn clear_session_cookies(&self, callback: Option<Box<dyn FnOnce()>>) {
        // Velocity: session cookies live only in partitions open now.
        let partitions = self.velocity_partitions.open_threads();
        match callback {
            None => {
                self.public_resource_threads.clear_session_cookies();
                self.private_resource_threads.clear_session_cookies();
                for partition in &partitions {
                    partition.resource_threads.clear_session_cookies();
                }
            },
            Some(callback) => {
                let id = self.next_operation_id();
                self.pending_cookie_callbacks.borrow_mut().insert(
                    id,
                    CookieOperationCallback::DoneAfterResponses {
                        remaining_responses: 2 + partitions.len(),
                        callback,
                    },
                );
                self.public_resource_threads.clear_session_cookies_async(id);
                self.private_resource_threads
                    .clear_session_cookies_async(id);
                for partition in &partitions {
                    partition.resource_threads.clear_session_cookies_async(id);
                }
            },
        }
    }

    /// Velocity: every cookie of the public store, each with whether it is
    /// its host's alone (its domain is then that host).
    pub fn velocity_all_cookies(&self) -> Vec<(Cookie<'static>, bool)> {
        self.public_resource_threads.velocity_all_cookies()
    }

    /// Returns the cookies for the domain associated with the given [`Url`].
    pub fn cookies_for_url(&self, url: Url, source: CookieSource) -> Vec<Cookie<'static>> {
        self.public_resource_threads
            .cookies_for_url(url.into(), source)
    }

    /// Asynchronously returns the cookies for the domain associated with the given [`Url`].
    pub fn cookies_for_url_async(
        &self,
        url: Url,
        source: CookieSource,
        callback: impl FnOnce(Vec<Cookie<'static>>) + 'static,
    ) {
        let id = self.next_operation_id();
        self.pending_cookie_callbacks
            .borrow_mut()
            .insert(id, CookieOperationCallback::Cookies(Box::new(callback)));
        self.public_resource_threads
            .cookies_for_url_async(id, url.into(), source);
    }

    /// Sets a cookie for the domain associated with the given [`Url`].
    ///
    /// An optional callback is provided for async operation.
    pub fn set_cookie_for_url(
        &self,
        url: Url,
        cookie: Cookie<'static>,
        callback: Option<Box<dyn FnOnce()>>,
    ) {
        match callback {
            None => {
                self.public_resource_threads.set_cookie_for_url_sync(
                    url.into(),
                    cookie,
                    CookieSource::HTTP,
                );
            },
            Some(callback) => {
                let id = self.next_operation_id();
                self.pending_cookie_callbacks
                    .borrow_mut()
                    .insert(id, CookieOperationCallback::Done(callback));
                self.public_resource_threads.set_cookie_for_url_async(
                    id,
                    url.into(),
                    cookie,
                    CookieSource::HTTP,
                );
            },
        }
    }

    /// Handle a cookie operation response from the resource thread.
    ///
    /// This is called by the event loop when an embedder cookie response is received.
    pub(crate) fn handle_cookie_response(
        &self,
        id: CookieOperationId,
        response: CookieOperationResponse,
    ) {
        let Some(callback) = self.pending_cookie_callbacks.borrow_mut().remove(&id) else {
            warn!("Received cookie response for unknown operation {id:?}");
            return;
        };
        match (response, callback) {
            (CookieOperationResponse::Cookies(cookies), CookieOperationCallback::Cookies(cb)) => {
                cb(cookies);
            },
            (CookieOperationResponse::Done, CookieOperationCallback::Done(cb)) => {
                cb();
            },
            (
                CookieOperationResponse::Done,
                CookieOperationCallback::DoneAfterResponses {
                    remaining_responses,
                    callback,
                },
            ) => {
                if remaining_responses > 1 {
                    self.pending_cookie_callbacks.borrow_mut().insert(
                        id,
                        CookieOperationCallback::DoneAfterResponses {
                            remaining_responses: remaining_responses - 1,
                            callback,
                        },
                    );
                } else {
                    callback();
                }
            },
            _ => {
                warn!("Cookie response type mismatch for operation {id:?}");
            },
        }
    }

    fn next_operation_id(&self) -> CookieOperationId {
        let id = CookieOperationId(self.next_cookie_op_id.get());
        self.next_cookie_op_id.set(id.0 + 1);
        id
    }
}
