#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![deny(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;

use directories::ProjectDirs;
use gpui::{
    App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size,
};
use gpui_platform::application;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

use gitdrive::assets::EmbeddedAssets;
use gitdrive::crypto::SecretVault;
use gitdrive::domain::{AppSettings, DriveConfig};
use gitdrive::storage::Storage;
use gitdrive::sync::SyncManager;
use gitdrive::ui::{AppServices, GitDriveApp, bind_text_input_keys};

fn init_logging() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("gitdrive=info,warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .try_init();
}

fn resolve_data_dir() -> PathBuf {
    if let Some(dirs) = ProjectDirs::from("io", "gitdrive", "GitDrive") {
        return dirs.data_local_dir().to_path_buf();
    }
    PathBuf::from(".gitdrive-data")
}

fn main() {
    init_logging();

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            error!(error = %err, "failed to initialize Tokio runtime");
            return;
        }
    };

    let data_dir = resolve_data_dir();
    let db_path = data_dir.join("gitdrive.db");
    let drives_root = data_dir.join("drives");
    let vault_dir = data_dir.join("security");

    if let Err(err) = std::fs::create_dir_all(&drives_root) {
        error!(error = %err, path = %drives_root.display(), "failed to create drives directory");
        return;
    }

    let vault = match SecretVault::load_or_create(&vault_dir) {
        Ok(v) => Arc::new(v),
        Err(err) => {
            error!(error = %err, "failed to initialize AES-256 credential vault");
            return;
        }
    };

    let bootstrap: Result<(Storage, AppSettings, Vec<DriveConfig>), gitdrive::error::GitDriveError> =
        runtime.block_on(async {
            let storage = Storage::open(&db_path).await?;
            let settings = storage.load_settings().await?;
            let drives = storage.list_drives().await?;
            Ok((storage, settings, drives))
        });

    let (storage, settings, drives) = match bootstrap {
        Ok(state) => state,
        Err(err) => {
            error!(error = %err, "failed to bootstrap local storage");
            return;
        }
    };

    let sync_manager = SyncManager::new(storage.clone(), (*vault).clone());
    runtime.block_on(async {
        for drive in &drives {
            sync_manager.register_drive(drive.clone()).await;
        }
    });
    sync_manager.start_periodic_sync(runtime.handle(), settings.sync_interval_secs);

    let services = AppServices {
        tokio: runtime.handle().clone(),
        storage,
        vault,
        sync: sync_manager,
        drives_root,
    };

    info!(drive_count = drives.len(), "launching GitDrive native UI");

    // Keep `_runtime` alive for the lifetime of the GUI event loop
    let _runtime_guard = runtime;

    application()
        .with_assets(EmbeddedAssets)
        .run(move |cx: &mut App| {
            bind_text_input_keys(cx);

            let bounds = Bounds::centered(None, size(px(1240.0), px(780.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("GitDrive".into()),
                    ..Default::default()
                }),
                window_min_size: Some(size(px(900.0), px(580.0))),
                ..Default::default()
            };

            let services_clone = services.clone();
            let settings_clone = settings.clone();
            let drives_clone = drives.clone();

            cx.open_window(options, move |_window, cx| {
                cx.new(|cx| GitDriveApp::new(services_clone, settings_clone, drives_clone, cx))
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
