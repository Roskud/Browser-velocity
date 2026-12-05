/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Velocity: network partitions. A WebView created with a partition
//! (`NewWebViewDetails::velocity_partition`) gets resource and storage
//! threads of its own - cookies, HTTP cache, HSTS, HTTP authentication, web
//! storage, IndexedDB and Cache API apart from the other partitions and from
//! the WebViews without one. The browser gives each of its contexts a
//! partition; a stored partition lives in `<config_dir>/partitions/<id>`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use log::warn;
use net_traits::ResourceThreads;
use servo_base::generic_channel::{self, GenericSend};
use storage_traits::StorageThreads;
use storage_traits::cache_storage::CacheStorageThreadMessage;
use storage_traits::client_storage::ClientStorageThreadMessage;
use storage_traits::indexeddb::{IndexedDBThreadMsg, SyncOperation};
use storage_traits::webstorage_thread::WebStorageThreadMsg;

/// The threads of one partition.
#[derive(Clone)]
pub struct PartitionThreads {
    pub resource_threads: ResourceThreads,
    pub storage_threads: StorageThreads,
    /// Kept alive with `resource_threads` and never used: the private side of
    /// the same resource thread (servo-net, `velocity_partition_resource_threads`).
    pub keep_alive: ResourceThreads,
}

/// Makes the threads of the partition with this id, in this folder (`None`:
/// nothing kept on disk).
pub type PartitionFactory =
    Box<dyn Fn(&str, Option<PathBuf>) -> Option<PartitionThreads> + Send>;

/// The partitions of one Servo instance, shared by the constellation (which
/// gives their threads to the pages) and the embedder's managers (which clear
/// their data).
pub struct NetworkPartitions {
    /// `<config_dir>/partitions`, when the profile is kept on disk.
    root: Option<PathBuf>,
    factory: Mutex<PartitionFactory>,
    /// `None` once the engine shuts down: no partition opens after that.
    open: Mutex<Option<HashMap<String, PartitionThreads>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A partition id is a folder name: ASCII letters, digits, `-` and `_`, at
/// most 64 of them.
pub fn valid_partition_id(id: &str) -> bool {
    !id.is_empty() &&
        id.len() <= 64 &&
        id.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

impl NetworkPartitions {
    pub fn new(config_dir: Option<PathBuf>, factory: PartitionFactory) -> Self {
        Self {
            root: config_dir.map(|dir| dir.join("partitions")),
            factory: Mutex::new(factory),
            open: Mutex::new(Some(HashMap::new())),
        }
    }

    /// The threads of partition `id`, opened on first use. `None` if the id
    /// is not valid, the partition could not be opened, or the engine is
    /// shutting down.
    pub fn threads(&self, id: &str) -> Option<PartitionThreads> {
        if !valid_partition_id(id) {
            warn!("Not a valid network partition id: {id:?}");
            return None;
        }
        let mut open = lock(&self.open);
        let open = open.as_mut()?;
        if let Some(threads) = open.get(id) {
            return Some(threads.clone());
        }
        let folder = match &self.root {
            Some(root) => {
                let folder = root.join(id);
                if let Err(error) = std::fs::create_dir_all(&folder) {
                    warn!("Could not create the folder of network partition {id}: {error}");
                    return None;
                }
                Some(folder)
            },
            None => None,
        };
        let threads = (lock(&self.factory))(id, folder)?;
        open.insert(id.to_owned(), threads.clone());
        Some(threads)
    }

    /// The threads of every partition open now.
    pub fn open_threads(&self) -> Vec<PartitionThreads> {
        lock(&self.open)
            .as_ref()
            .map(|open| open.values().cloned().collect())
            .unwrap_or_default()
    }

    /// The threads of every partition, the ones only on disk included
    /// (they are opened): what clearing the browser's data must reach.
    pub fn all_threads(&self) -> Vec<PartitionThreads> {
        if let Some(root) = &self.root &&
            let Ok(entries) = std::fs::read_dir(root)
        {
            for entry in entries.flatten() {
                let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
                if let (true, Some(id)) = (is_folder, entry.file_name().to_str()) &&
                    valid_partition_id(id)
                {
                    let _ = self.threads(id);
                }
            }
        }
        self.open_threads()
    }

    /// Stops every open partition's threads and waits for them (cookies,
    /// HSTS and authentication are written to the partition's folder then).
    /// No partition opens after this.
    pub fn exit(&self) {
        let Some(open) = lock(&self.open).take() else {
            return;
        };
        let mut waits = Vec::new();
        for (id, threads) in open {
            match exit_partition(&threads) {
                Ok(wait) => waits.push((id, wait)),
                Err(error) => warn!("Could not stop network partition {id}: {error}"),
            }
        }
        for (id, wait) in waits {
            if let Err(error) = wait() {
                warn!("Network partition {id} did not stop cleanly: {error}");
            }
        }
    }
}

type Wait = Box<dyn FnOnce() -> Result<(), String>>;

/// Asks the threads of one partition to stop; the returned function waits
/// for them.
fn exit_partition(threads: &PartitionThreads) -> Result<Wait, String> {
    let error = |error: &dyn std::fmt::Display| error.to_string();
    let (core_sender, core_receiver) = generic_channel::oneshot().ok_or("no channel")?;
    let (client_sender, client_receiver) = generic_channel::channel().ok_or("no channel")?;
    let (cache_sender, cache_receiver) = generic_channel::channel().ok_or("no channel")?;
    let (indexeddb_sender, indexeddb_receiver) = generic_channel::channel().ok_or("no channel")?;
    let (web_sender, web_receiver) = generic_channel::channel().ok_or("no channel")?;

    threads
        .resource_threads
        .send(net_traits::CoreResourceMsg::Exit(core_sender))
        .map_err(|e| error(&e))?;
    let storage = &threads.storage_threads;
    GenericSend::send(storage, ClientStorageThreadMessage::Exit(client_sender))
        .map_err(|e| error(&e))?;
    GenericSend::send(storage, CacheStorageThreadMessage::Exit(cache_sender))
        .map_err(|e| error(&e))?;
    storage
        .send(IndexedDBThreadMsg::Sync(SyncOperation::Exit(indexeddb_sender)))
        .map_err(|e| error(&e))?;
    GenericSend::send(storage, WebStorageThreadMsg::Exit(web_sender)).map_err(|e| error(&e))?;

    Ok(Box::new(move || {
        core_receiver.recv().map_err(|e| format!("{e:?}"))?;
        client_receiver.recv().map_err(|e| format!("{e:?}"))?;
        cache_receiver.recv().map_err(|e| format!("{e:?}"))?;
        indexeddb_receiver.recv().map_err(|e| format!("{e:?}"))?;
        web_receiver.recv().map_err(|e| format!("{e:?}"))?;
        Ok(())
    }))
}

#[cfg(test)]
mod tests {
    use super::valid_partition_id;

    #[test]
    fn partition_ids_are_plain_folder_names() {
        assert!(valid_partition_id("work"));
        assert!(valid_partition_id("ctx-1_A"));
        assert!(!valid_partition_id(""));
        assert!(!valid_partition_id(".."));
        assert!(!valid_partition_id("a/b"));
        assert!(!valid_partition_id("a\\b"));
        assert!(!valid_partition_id("C:"));
        assert!(!valid_partition_id(&"x".repeat(65)));
    }
}
