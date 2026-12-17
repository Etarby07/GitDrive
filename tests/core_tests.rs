use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::Utc;
use gitdrive::crypto::SecretVault;
use gitdrive::domain::{AppSettings, AuthKind, AuthMethod, DriveConfig, ProviderKind, ThemeMode, ViewMode};
use gitdrive::error::GitDriveError;
use gitdrive::git::export::export_entry;
use gitdrive::git::ops::{GitEngine, SyncOutcome, resolve_git_binary};
use gitdrive::git::path_guard::{
    GITKEEP_NAME, build_conflict_copy_path, is_hidden_entry, safe_resolve_path, validate_entry_name,
};
use gitdrive::git::trash;
use gitdrive::storage::Storage;
use gitdrive::sync::{DriveTask, SyncManager};
use tempfile::TempDir;
use tokio::sync::oneshot;
use uuid::Uuid;
use zeroize::Zeroizing;

fn init_bare_remote(path: &Path) {
    let status = Command::new(resolve_git_binary())
        .args(["init", "--bare", "-b", "main"])
        .arg(path)
        .status()
        .expect("git init --bare must succeed in test environment");
    assert!(status.success());
}

fn init_seeded_remote() -> (TempDir, PathBuf) {
    let tmp = TempDir::new().expect("tempdir");
    let bare = tmp.path().join("remote.git");
    init_bare_remote(&bare);

    let seed = tmp.path().join("seed");
    assert!(
        Command::new(resolve_git_binary())
            .args(["clone"])
            .arg(&bare)
            .arg(&seed)
            .status()
            .expect("clone seed")
            .success()
    );
    assert!(
        Command::new(resolve_git_binary())
            .current_dir(&seed)
            .args(["config", "user.name", "Test Seed"])
            .status()
            .expect("config name")
            .success()
    );
    assert!(
        Command::new(resolve_git_binary())
            .current_dir(&seed)
            .args(["config", "user.email", "seed@test.local"])
            .status()
            .expect("config email")
            .success()
    );
    fs::write(seed.join("bienvenida.txt"), "Hola GitDrive").expect("write seed file");
    assert!(
        Command::new(resolve_git_binary())
            .current_dir(&seed)
            .args(["add", "-A"])
            .status()
            .expect("add")
            .success()
    );
    assert!(
        Command::new(resolve_git_binary())
            .current_dir(&seed)
            .args(["commit", "-m", "Archivo inicial"])
            .status()
            .expect("commit")
            .success()
    );
    assert!(
        Command::new(resolve_git_binary())
            .current_dir(&seed)
            .args(["push", "-u", "origin", "main"])
            .status()
            .expect("push")
            .success()
    );

    (tmp, bare)
}

#[test]
fn aes_gcm_encrypt_decrypt_roundtrip_and_tamper_detection() {
    let vault_a = SecretVault::from_raw_key([0x11; 32]);
    let vault_b = SecretVault::from_raw_key([0x22; 32]);

    let auth = AuthMethod::PersonalAccessToken {
        username: Some("alice".to_string()),
        token: Zeroizing::new("ghp_super_secret_token_12345".to_string()),
    };

    // Debug output must never leak secrets
    let debug_str = format!("{auth:?}");
    assert!(!debug_str.contains("ghp_super_secret_token_12345"));
    assert!(debug_str.contains("REDACTED"));

    let enc1 = vault_a.encrypt_auth(&auth).expect("encrypt 1");
    let enc2 = vault_a.encrypt_auth(&auth).expect("encrypt 2");
    assert_ne!(enc1, enc2, "fresh random nonces must yield distinct ciphertexts");

    let dec = vault_a.decrypt_auth(&enc1).expect("decrypt");
    match dec {
        AuthMethod::PersonalAccessToken { username, token } => {
            assert_eq!(username.as_deref(), Some("alice"));
            assert_eq!(token.as_str(), "ghp_super_secret_token_12345");
        }
        other => panic!("unexpected auth variant: {other:?}"),
    }

    // Wrong key must fail
    assert!(vault_b.decrypt_auth(&enc1).is_err());

    // Tampered ciphertext must fail authentication tag check
    let mut tampered = enc1.into_bytes();
    let mid = tampered.len() / 2;
    tampered[mid] = if tampered[mid] == b'A' { b'B' } else { b'A' };
    let tampered_str = String::from_utf8(tampered).expect("utf8");
    assert!(vault_a.decrypt_auth(&tampered_str).is_err());
}

#[test]
fn path_traversal_and_name_validation_block_escapes() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path().join("drive");
    fs::create_dir_all(root.join("wallpapers")).expect("mkdir");

    // Valid paths resolve inside root
    let ok = safe_resolve_path(&root, "wallpapers/neon.png").expect("valid path");
    assert!(ok.starts_with(root.canonicalize().expect("canon")));

    let root_ok = safe_resolve_path(&root, "").expect("root path");
    assert_eq!(root_ok, root.canonicalize().expect("canon"));

    // Traversal & sensitive paths must be rejected
    let forbidden = [
        "../outside.txt",
        "wallpapers/../../outside.txt",
        "/etc/passwd",
        "\\windows\\system32",
        ".git/config",
        ".GIT/HEAD",
        "foo\0bar.txt",
    ];
    for attack in forbidden {
        let res = safe_resolve_path(&root, attack);
        assert!(
            matches!(res, Err(GitDriveError::PathTraversal)),
            "expected PathTraversal for {attack:?}, got {res:?}"
        );
    }

    // Entry name validation
    assert!(validate_entry_name("Mi Carpeta 2026").is_ok());
    assert!(validate_entry_name(".zshrc").is_ok());
    for bad in ["", ".", "..", ".git", ".gitkeep", ".gitdrive-trash", "a/b", "a\\b", "bad:file"] {
        assert!(
            validate_entry_name(bad).is_err(),
            "expected InvalidName for {bad:?}"
        );
    }

    assert!(is_hidden_entry(".git"));
    assert!(is_hidden_entry(".gitkeep"));
    assert!(is_hidden_entry(".gitdrive-trash"));
    assert!(!is_hidden_entry(".zshrc"));
}

#[tokio::test]
async fn git_engine_folder_gitkeep_commits_and_history_restore() {
    let (tmp, bare) = init_seeded_remote();
    let local_drive = tmp.path().join("drive_a");
    let remote_url = bare.to_string_lossy().to_string();
    let engine = GitEngine::new();

    let branch = engine
        .clone_drive(&remote_url, &local_drive, &AuthMethod::None)
        .await
        .expect("clone_drive");
    assert_eq!(branch, "main");

    // Create empty folder -> must write .gitkeep internally but hide it in UI listing
    let rel = engine
        .create_folder(&local_drive, "", "Wallpapers")
        .expect("create folder");
    assert_eq!(rel, "Wallpapers");
    assert!(local_drive.join("Wallpapers").join(GITKEEP_NAME).exists());

    let root_entries = engine.list_entries(&local_drive, "").expect("list root");
    assert!(root_entries.iter().any(|e| e.name == "Wallpapers" && e.is_dir));
    assert!(!root_entries.iter().any(|e| e.name == ".git"));

    let wallpaper_entries = engine
        .list_entries(&local_drive, "Wallpapers")
        .expect("list Wallpapers");
    assert!(
        wallpaper_entries.is_empty(),
        ".gitkeep must never appear in UI listing"
    );

    engine
        .commit_and_push(
            &local_drive,
            &remote_url,
            &branch,
            &AuthMethod::None,
            "Carpeta creada: Wallpapers",
        )
        .await
        .expect("push folder");

    // Modify a file twice and verify version history & restore
    let notes_path = local_drive.join("notas.md");
    fs::write(&notes_path, "# Version 1\nContenido original").expect("v1");
    engine
        .commit_and_push(
            &local_drive,
            &remote_url,
            &branch,
            &AuthMethod::None,
            "Añadido: notas.md",
        )
        .await
        .expect("push v1");

    fs::write(&notes_path, "# Version 2\nEditado mas tarde").expect("v2");
    engine
        .commit_and_push(
            &local_drive,
            &remote_url,
            &branch,
            &AuthMethod::None,
            "Actualizado: notas.md",
        )
        .await
        .expect("push v2");

    let history = engine
        .file_history(&local_drive, "notas.md", 10)
        .await
        .expect("file history");
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].summary, "Actualizado: notas.md");
    assert_eq!(history[1].summary, "Añadido: notas.md");

    // Restore older version (history[1])
    engine
        .restore_file_version(&local_drive, "notas.md", &history[1].snapshot_id)
        .await
        .expect("restore v1");
    let restored_content = fs::read_to_string(&notes_path).expect("read restored");
    assert_eq!(restored_content, "# Version 1\nContenido original");
}

#[tokio::test]
async fn git_engine_resolves_conflicts_automatically_keeping_both_versions() {
    let (tmp, bare) = init_seeded_remote();
    let remote_url = bare.to_string_lossy().to_string();
    let engine = GitEngine::new();

    let peer_a = tmp.path().join("peer_a");
    let peer_b = tmp.path().join("peer_b");

    let branch = engine
        .clone_drive(&remote_url, &peer_a, &AuthMethod::None)
        .await
        .expect("clone A");
    engine
        .clone_drive(&remote_url, &peer_b, &AuthMethod::None)
        .await
        .expect("clone B");

    // Peer A modifies `bienvenida.txt` and pushes first
    fs::write(peer_a.join("bienvenida.txt"), "Version desde equipo A").expect("write A");
    engine
        .commit_and_push(
            &peer_a,
            &remote_url,
            &branch,
            &AuthMethod::None,
            "Actualizado por A",
        )
        .await
        .expect("push A");

    // Peer B modifies the SAME file offline before syncing
    fs::write(peer_b.join("bienvenida.txt"), "Version desde equipo B").expect("write B");

    // Sync on Peer B must resolve conflict automatically without failing
    let outcome = engine
        .sync_with_remote(&peer_b, &remote_url, &branch, &AuthMethod::None)
        .await
        .expect("sync B with conflict resolution");

    match outcome {
        SyncOutcome::ResolvedConflicts(copies) => {
            assert_eq!(copies.len(), 1);
            assert_eq!(copies[0], "bienvenida (copia en conflicto).txt");
        }
        other => panic!("expected ResolvedConflicts, got {other:?}"),
    }

    // Both versions must coexist cleanly on disk
    let cloud_content = fs::read_to_string(peer_b.join("bienvenida.txt")).expect("read main");
    let conflict_copy_content =
        fs::read_to_string(peer_b.join("bienvenida (copia en conflicto).txt"))
            .expect("read conflict copy");

    assert_eq!(cloud_content, "Version desde equipo A");
    assert_eq!(conflict_copy_content, "Version desde equipo B");

    // Conflict copy path helper test for subsequent collisions
    let next_copy = build_conflict_copy_path(&peer_b.join("bienvenida.txt"));
    assert_eq!(
        next_copy.file_name().and_then(|n| n.to_str()),
        Some("bienvenida (copia en conflicto 2).txt")
    );
}

#[test]
fn trash_and_zip_export_work_and_exclude_git_metadata() {
    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("drive");
    fs::create_dir_all(repo.join("docs")).expect("mkdir");
    fs::write(repo.join("docs").join("plan.txt"), "Plan 2026").expect("write");
    fs::write(repo.join("docs").join(GITKEEP_NAME), "").expect("gitkeep");

    // Export folder as zip
    let zip_dest = tmp.path().join("docs_export.zip");
    let out_zip = export_entry(&repo, "docs", &zip_dest).expect("export zip");
    let archive_file = fs::File::open(&out_zip).expect("open zip");
    let mut archive = zip::ZipArchive::new(archive_file).expect("read zip");
    assert_eq!(archive.len(), 1, ".gitkeep must be excluded from zip");
    assert_eq!(archive.by_index(0).expect("entry").name(), "plan.txt");

    // Move file to trash and restore
    let trashed = trash::move_to_trash(&repo, "docs/plan.txt").expect("trash");
    assert!(!repo.join("docs").join("plan.txt").exists());
    let trash_list = trash::list_trash(&repo).expect("list trash");
    assert_eq!(trash_list.len(), 1);
    assert_eq!(trash_list[0].display_name, "plan.txt");

    let restored_rel = trash::restore_from_trash(&repo, &trashed.trash_id).expect("restore");
    assert_eq!(restored_rel, "docs/plan.txt");
    assert_eq!(
        fs::read_to_string(repo.join("docs").join("plan.txt")).expect("read restored"),
        "Plan 2026"
    );
}

#[tokio::test]
async fn sqlite_storage_and_serialized_sync_queue() {
    let (tmp, bare) = init_seeded_remote();
    let local_drive = tmp.path().join("queued_drive");
    let remote_url = bare.to_string_lossy().to_string();
    let engine = GitEngine::new();
    let branch = engine
        .clone_drive(&remote_url, &local_drive, &AuthMethod::None)
        .await
        .expect("clone");

    let storage = Storage::open_in_memory().await.expect("in-memory db");
    let vault = SecretVault::from_raw_key([0x5A; 32]);

    let settings = AppSettings {
        theme: ThemeMode::Light,
        view_mode: ViewMode::List,
        sync_interval_secs: 45,
        last_drive_id: None,
    };
    storage.save_settings(&settings).await.expect("save settings");
    let loaded_settings = storage.load_settings().await.expect("load settings");
    assert_eq!(loaded_settings.theme, ThemeMode::Light);
    assert_eq!(loaded_settings.view_mode, ViewMode::List);

    let drive = DriveConfig {
        id: Uuid::new_v4(),
        name: "Mis Recursos".to_string(),
        provider: ProviderKind::Generic,
        remote_url,
        branch,
        local_path: local_drive.clone(),
        auth_kind: AuthKind::None,
        lfs_enabled: false,
        created_at: Utc::now(),
        last_synced_at: None,
    };
    storage
        .save_drive(&drive, &AuthMethod::None, &vault)
        .await
        .expect("save drive");

    let drives = storage.list_drives().await.expect("list drives");
    assert_eq!(drives.len(), 1);
    assert_eq!(drives[0].name, "Mis Recursos");

    // Enqueue 4 concurrent folder creations on the same drive -> must serialize without lock errors
    let manager = SyncManager::new(storage, vault);
    manager.register_drive(drive.clone()).await;

    let mut receivers = Vec::new();
    for idx in 1..=4 {
        let (tx, rx) = oneshot::channel();
        manager
            .enqueue(
                drive.id,
                DriveTask::CreateFolder {
                    parent_rel: String::new(),
                    folder_name: format!("Carpeta_{idx}"),
                    reply: tx,
                },
            )
            .await
            .expect("enqueue");
        receivers.push(rx);
    }

    for rx in receivers {
        assert!(rx.await.expect("oneshot").is_ok());
    }

    let final_entries = engine.list_entries(&local_drive, "").expect("list");
    for idx in 1..=4 {
        let expected = format!("Carpeta_{idx}");
        assert!(final_entries.iter().any(|e| e.name == expected));
    }
}
