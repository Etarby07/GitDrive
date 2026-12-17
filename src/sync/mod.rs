use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::Utc;
use tokio::sync::{RwLock, broadcast, mpsc, oneshot};
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::crypto::SecretVault;
use crate::domain::{AuthMethod, DriveConfig, SyncState};
use crate::error::{GitDriveError, Result};
use crate::git::ops::{GitEngine, SyncOutcome};
use crate::git::{lfs, trash};
use crate::storage::Storage;

/// Live events published by the background sync manager to update the UI reactively.
#[derive(Debug, Clone)]
pub enum SyncEvent {
    StateChanged {
        drive_id: Uuid,
        state: SyncState,
    },
    ContentsChanged {
        drive_id: Uuid,
    },
    Notification {
        drive_id: Uuid,
        message: String,
        is_error: bool,
    },
}

/// Serialized per-drive operation dispatched onto a repository's dedicated MPSC queue.
pub enum DriveTask {
    CreateFolder {
        parent_rel: String,
        folder_name: String,
        reply: oneshot::Sender<Result<String>>,
    },
    ImportPaths {
        target_rel_dir: String,
        sources: Vec<PathBuf>,
        reply: oneshot::Sender<Result<Vec<String>>>,
    },
    RenameEntry {
        rel_path: String,
        new_name: String,
        reply: oneshot::Sender<Result<String>>,
    },
    MoveEntry {
        rel_path: String,
        target_dir_rel: String,
        reply: oneshot::Sender<Result<String>>,
    },
    MoveToTrash {
        rel_path: String,
        reply: oneshot::Sender<Result<()>>,
    },
    RestoreFromTrash {
        trash_id: String,
        reply: oneshot::Sender<Result<String>>,
    },
    DeleteFromTrashPermanently {
        trash_id: String,
        reply: oneshot::Sender<Result<()>>,
    },
    EmptyTrash {
        reply: oneshot::Sender<Result<()>>,
    },
    RestoreVersion {
        rel_path: String,
        snapshot_id: String,
        reply: oneshot::Sender<Result<()>>,
    },
    EnableLfs {
        patterns: Vec<String>,
        reply: oneshot::Sender<Result<()>>,
    },
    SyncNow {
        reply: Option<oneshot::Sender<Result<SyncOutcome>>>,
    },
}

struct WorkerHandle {
    sender: mpsc::Sender<DriveTask>,
}

/// Coordinates per-drive serialized async task queues (`tokio::sync::mpsc`) so concurrent
/// file uploads and background syncs never corrupt a Git repository.
#[derive(Clone)]
pub struct SyncManager {
    engine: GitEngine,
    storage: Storage,
    vault: SecretVault,
    workers: Arc<RwLock<HashMap<Uuid, WorkerHandle>>>,
    states: Arc<RwLock<HashMap<Uuid, SyncState>>>,
    events: broadcast::Sender<SyncEvent>,
}

impl SyncManager {
    pub fn new(storage: Storage, vault: SecretVault) -> Self {
        let (events, _) = broadcast::channel(128);
        Self {
            engine: GitEngine::new(),
            storage,
            vault,
            workers: Arc::new(RwLock::new(HashMap::new())),
            states: Arc::new(RwLock::new(HashMap::new())),
            events,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SyncEvent> {
        self.events.subscribe()
    }

    pub fn engine(&self) -> &GitEngine {
        &self.engine
    }

    /// Ensures a dedicated serialized background worker exists for `drive`.
    pub async fn register_drive(&self, drive: DriveConfig) {
        let drive_id = drive.id;
        {
            let workers = self.workers.read().await;
            if workers.contains_key(&drive_id) {
                return;
            }
        }

        let (tx, rx) = mpsc::channel::<DriveTask>(64);
        let initial_state = SyncState::Synced {
            last_synced: drive.last_synced_at,
        };

        self.states
            .write()
            .await
            .insert(drive_id, initial_state.clone());
        self.workers
            .write()
            .await
            .insert(drive_id, WorkerHandle { sender: tx });

        let worker_ctx = WorkerContext {
            drive,
            engine: self.engine.clone(),
            storage: self.storage.clone(),
            vault: self.vault.clone(),
            states: self.states.clone(),
            events: self.events.clone(),
        };

        tokio::spawn(run_drive_worker(worker_ctx, rx));
        info!(drive_id = %drive_id, "started dedicated sync worker");
    }

    /// Removes a drive worker cleanly when the user disconnects a drive.
    pub async fn unregister_drive(&self, drive_id: Uuid) {
        self.workers.write().await.remove(&drive_id);
        self.states.write().await.remove(&drive_id);
    }

    /// Returns the latest known synchronization state for `drive_id`.
    pub async fn state_for(&self, drive_id: Uuid) -> SyncState {
        self.states
            .read()
            .await
            .get(&drive_id)
            .cloned()
            .unwrap_or(SyncState::Synced { last_synced: None })
    }

    /// Enqueues a task onto the drive's serialized queue.
    pub async fn enqueue(&self, drive_id: Uuid, task: DriveTask) -> Result<()> {
        let sender = {
            let workers = self.workers.read().await;
            workers
                .get(&drive_id)
                .map(|w| w.sender.clone())
                .ok_or_else(|| {
                    GitDriveError::NotFound("Unidad no registrada en el sincronizador".to_string())
                })?
        };

        sender
            .send(task)
            .await
            .map_err(|_| GitDriveError::SyncOperation("Cola de sincronización cerrada".to_string()))
    }

    /// Triggers an asynchronous sync across all registered drives (used by periodic timer).
    pub async fn sync_all_drives(&self) {
        let drive_ids: Vec<Uuid> = self.workers.read().await.keys().copied().collect();
        for id in drive_ids {
            let _ = self.enqueue(id, DriveTask::SyncNow { reply: None }).await;
        }
    }

    /// Spawns a periodic background sync loop on the provided Tokio runtime handle.
    pub fn start_periodic_sync(&self, handle: &tokio::runtime::Handle, interval_secs: u64) {
        let manager = self.clone();
        let secs = interval_secs.max(15);
        handle.spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(secs));
            ticker.tick().await; // skip immediate tick on startup
            loop {
                ticker.tick().await;
                manager.sync_all_drives().await;
            }
        });
    }
}

struct WorkerContext {
    drive: DriveConfig,
    engine: GitEngine,
    storage: Storage,
    vault: SecretVault,
    states: Arc<RwLock<HashMap<Uuid, SyncState>>>,
    events: broadcast::Sender<SyncEvent>,
}

impl WorkerContext {
    async fn set_state(&self, state: SyncState) {
        self.states
            .write()
            .await
            .insert(self.drive.id, state.clone());
        let _ = self.events.send(SyncEvent::StateChanged {
            drive_id: self.drive.id,
            state,
        });
    }

    fn notify(&self, message: impl Into<String>, is_error: bool) {
        let _ = self.events.send(SyncEvent::Notification {
            drive_id: self.drive.id,
            message: message.into(),
            is_error,
        });
    }

    async fn load_auth(&self) -> Result<AuthMethod> {
        self.storage
            .load_drive_auth(self.drive.id, &self.vault)
            .await
    }

    async fn refresh_cache_and_notify_ui(&self) {
        if let Ok(entries) = self.engine.list_all_entries(&self.drive.local_path)
            && let Err(err) = self
                .storage
                .replace_entry_cache(self.drive.id, &entries)
                .await
        {
            warn!(drive_id = %self.drive.id, error = %err, "failed to update SQLite metadata cache");
        }
        let _ = self.events.send(SyncEvent::ContentsChanged {
            drive_id: self.drive.id,
        });
    }

    async fn finalize_mutation(&self, commit_msg: &str) {
        self.set_state(SyncState::Uploading { pending_count: 1 }).await;
        let auth = match self.load_auth().await {
            Ok(auth) => auth,
            Err(err) => {
                self.handle_sync_error(&err).await;
                return;
            }
        };

        match self
            .engine
            .commit_and_push(
                &self.drive.local_path,
                &self.drive.remote_url,
                &self.drive.branch,
                &auth,
                commit_msg,
            )
            .await
        {
            Ok(outcome) => {
                let now = Utc::now();
                let _ = self
                    .storage
                    .update_drive_sync_timestamp(self.drive.id, now)
                    .await;
                self.set_state(SyncState::Synced {
                    last_synced: Some(now),
                })
                .await;
                if let SyncOutcome::ResolvedConflicts(copies) = outcome {
                    self.notify(
                        format!(
                            "Se conservaron {} copia(s) adicionales para evitar sobrescribir cambios.",
                            copies.len()
                        ),
                        false,
                    );
                }
                self.refresh_cache_and_notify_ui().await;
            }
            Err(err) => {
                self.handle_sync_error(&err).await;
                self.refresh_cache_and_notify_ui().await;
            }
        }
    }

    async fn handle_sync_error(&self, err: &GitDriveError) {
        error!(drive_id = %self.drive.id, error = %err, "drive sync operation failed");
        match err {
            GitDriveError::NetworkUnavailable => {
                self.set_state(SyncState::Offline {
                    reason: err.to_string(),
                })
                .await;
            }
            _ => {
                self.set_state(SyncState::Error {
                    message: err.to_string(),
                })
                .await;
            }
        }
        self.notify(err.to_string(), true);
    }
}

async fn run_drive_worker(ctx: WorkerContext, mut rx: mpsc::Receiver<DriveTask>) {
    while let Some(task) = rx.recv().await {
        match task {
            DriveTask::CreateFolder {
                parent_rel,
                folder_name,
                reply,
            } => {
                let res = ctx
                    .engine
                    .create_folder(&ctx.drive.local_path, &parent_rel, &folder_name);
                let ok_msg = res
                    .as_ref()
                    .ok()
                    .map(|rel| format!("Carpeta creada: {rel}"));
                let _ = reply.send(res);
                if let Some(msg) = ok_msg {
                    ctx.refresh_cache_and_notify_ui().await;
                    ctx.finalize_mutation(&msg).await;
                }
            }

            DriveTask::ImportPaths {
                target_rel_dir,
                sources,
                reply,
            } => {
                let res =
                    ctx.engine
                        .import_paths(&ctx.drive.local_path, &target_rel_dir, &sources);
                let ok_msg = res.as_ref().ok().map(|items| {
                    if items.len() == 1 {
                        format!("Añadido: {}", items[0])
                    } else {
                        format!("Añadidos {} elementos", items.len())
                    }
                });
                let _ = reply.send(res);
                if let Some(msg) = ok_msg {
                    ctx.refresh_cache_and_notify_ui().await;
                    ctx.finalize_mutation(&msg).await;
                }
            }

            DriveTask::RenameEntry {
                rel_path,
                new_name,
                reply,
            } => {
                let res = ctx
                    .engine
                    .rename_entry(&ctx.drive.local_path, &rel_path, &new_name);
                let ok_msg = res
                    .as_ref()
                    .ok()
                    .map(|new_rel| format!("Renombrado: {rel_path} → {new_rel}"));
                let _ = reply.send(res);
                if let Some(msg) = ok_msg {
                    ctx.refresh_cache_and_notify_ui().await;
                    ctx.finalize_mutation(&msg).await;
                }
            }

            DriveTask::MoveEntry {
                rel_path,
                target_dir_rel,
                reply,
            } => {
                let res =
                    ctx.engine
                        .move_entry(&ctx.drive.local_path, &rel_path, &target_dir_rel);
                let ok_msg = res
                    .as_ref()
                    .ok()
                    .map(|new_rel| format!("Movido: {rel_path} → {new_rel}"));
                let _ = reply.send(res);
                if let Some(msg) = ok_msg {
                    ctx.refresh_cache_and_notify_ui().await;
                    ctx.finalize_mutation(&msg).await;
                }
            }

            DriveTask::MoveToTrash { rel_path, reply } => {
                let res = trash::move_to_trash(&ctx.drive.local_path, &rel_path).map(|_| ());
                let ok = res.is_ok();
                let _ = reply.send(res);
                if ok {
                    ctx.refresh_cache_and_notify_ui().await;
                    ctx.finalize_mutation(&format!("Enviado a la papelera: {rel_path}"))
                        .await;
                }
            }

            DriveTask::RestoreFromTrash { trash_id, reply } => {
                let res = trash::restore_from_trash(&ctx.drive.local_path, &trash_id);
                let ok_msg = res
                    .as_ref()
                    .ok()
                    .map(|restored| format!("Recuperado de la papelera: {restored}"));
                let _ = reply.send(res);
                if let Some(msg) = ok_msg {
                    ctx.refresh_cache_and_notify_ui().await;
                    ctx.finalize_mutation(&msg).await;
                }
            }

            DriveTask::DeleteFromTrashPermanently { trash_id, reply } => {
                let res = trash::delete_permanently(&ctx.drive.local_path, &trash_id);
                let ok = res.is_ok();
                let _ = reply.send(res);
                if ok {
                    ctx.refresh_cache_and_notify_ui().await;
                    ctx.finalize_mutation("Elemento eliminado definitivamente de la papelera")
                        .await;
                }
            }

            DriveTask::EmptyTrash { reply } => {
                let res = trash::empty_trash(&ctx.drive.local_path);
                let ok = res.is_ok();
                let _ = reply.send(res);
                if ok {
                    ctx.refresh_cache_and_notify_ui().await;
                    ctx.finalize_mutation("Papelera vaciada").await;
                }
            }

            DriveTask::RestoreVersion {
                rel_path,
                snapshot_id,
                reply,
            } => {
                let res = ctx
                    .engine
                    .restore_file_version(&ctx.drive.local_path, &rel_path, &snapshot_id)
                    .await;
                let ok = res.is_ok();
                let _ = reply.send(res);
                if ok {
                    ctx.refresh_cache_and_notify_ui().await;
                    ctx.finalize_mutation(&format!("Versión anterior restaurada: {rel_path}"))
                        .await;
                }
            }

            DriveTask::EnableLfs { patterns, reply } => {
                let res = lfs::enable_lfs_for_patterns(&ctx.drive.local_path, &patterns).await;
                let ok = res.is_ok();
                if ok {
                    let _ = ctx
                        .storage
                        .set_drive_lfs_enabled(ctx.drive.id, true)
                        .await;
                }
                let _ = reply.send(res);
                if ok {
                    ctx.finalize_mutation("Soporte para archivos grandes activado")
                        .await;
                }
            }

            DriveTask::SyncNow { reply } => {
                ctx.set_state(SyncState::Syncing {
                    detail: "Sincronizando con la nube...".to_string(),
                })
                .await;

                let result = match ctx.load_auth().await {
                    Ok(auth) => {
                        ctx.engine
                            .sync_with_remote(
                                &ctx.drive.local_path,
                                &ctx.drive.remote_url,
                                &ctx.drive.branch,
                                &auth,
                            )
                            .await
                    }
                    Err(err) => Err(err),
                };

                match &result {
                    Ok(outcome) => {
                        let now = Utc::now();
                        let _ = ctx
                            .storage
                            .update_drive_sync_timestamp(ctx.drive.id, now)
                            .await;
                        ctx.set_state(SyncState::Synced {
                            last_synced: Some(now),
                        })
                        .await;
                        if let SyncOutcome::ResolvedConflicts(copies) = outcome {
                            ctx.notify(
                                format!(
                                    "Sincronizado: se conservaron {} copia(s) en conflicto para no perder cambios.",
                                    copies.len()
                                ),
                                false,
                            );
                        }
                        ctx.refresh_cache_and_notify_ui().await;
                    }
                    Err(err) => {
                        ctx.handle_sync_error(err).await;
                    }
                }

                if let Some(reply_tx) = reply {
                    let _ = reply_tx.send(result);
                }
            }
        }
    }
}
