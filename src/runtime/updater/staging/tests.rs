use super::*;
use crate::host::updater::{InstallCapability, UpdateAvailabilityKind, UpdateChannel};

fn stage(data_dir: &Path, suffix: &str) -> StagedUpdateMeta {
    let name = format!("xiaomi-interconnect-1.2.3-{suffix}");
    let payload = b"fixture";
    let dir = staging_dir(data_dir);
    std::fs::create_dir_all(&dir).unwrap();
    let staged_path = dir.join(&name);
    std::fs::write(&staged_path, payload).unwrap();
    let meta = StagedUpdateMeta {
        target: AvailableUpdate {
            channel: UpdateChannel::Release,
            availability: UpdateAvailabilityKind::Upgrade,
            release_version: "1.2.3".into(),
            base_version: "1.2.3".into(),
            build_id: "shared-build".into(),
            git_sha: String::new(),
            published_at: String::new(),
            html_url: String::new(),
            release_notes: Vec::new(),
            asset_name: name,
            asset_url: String::new(),
            asset_sha256: hex::encode(Sha256::digest(payload)),
            asset_size: payload.len() as u64,
            capability: InstallCapability::InAppRestart,
        },
        staged_path,
        install_command_hint: None,
    };
    persist(data_dir, &meta);
    meta
}

#[test]
fn arm64_appimage_restores_only_matching_architecture_and_format() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mode = PlatformInstallMode::LinuxAppImage {
        appimage_path: dir.join("fixture.AppImage"),
    };
    let restore_arm = || restore(dir, "installed", "linux-arm64", &mode);
    stage(dir, "linux-amd64.AppImage");
    assert!(restore_arm().is_none());
    stage(dir, "linux-arm64.tar.gz");
    assert!(restore_arm().is_none());
    let mut meta = stage(dir, "linux-arm64.AppImage");
    assert!(matches!(
        restore_arm(),
        Some(UpdaterPhase::ReadyToInstall { .. })
    ));
    assert!(restore(dir, "shared-build", "linux-arm64", &mode).is_none());

    meta.staged_path = staging_dir(dir).join("xiaomi-interconnect-1.2.3-linux-amd64.AppImage");
    persist(dir, &meta);
    assert!(restore_arm().is_none());
}

#[test]
fn same_build_does_not_reuse_another_architecture_or_changed_digest() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mode = PlatformInstallMode::LinuxUserTarball {
        install_dir: dir.join("fixture"),
    };
    let amd = stage(dir, "linux-amd64.tar.gz");
    let ready = restore(dir, "installed", "linux-amd64", &mode).unwrap();
    let arm = stage(dir, "linux-arm64.tar.gz");
    assert!(!can_reuse(&ready, &arm.target));
    assert!(can_reuse(&ready, &amd.target));
    let mut replaced = amd.target.clone();
    replaced.asset_sha256 = "ff".repeat(32);
    assert!(!can_reuse(&ready, &replaced));
    std::fs::remove_file(amd.staged_path).unwrap();
    assert!(!can_reuse(&ready, &amd.target));
}

#[test]
fn modified_payload_returns_to_download_and_cannot_be_restored() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mode = PlatformInstallMode::LinuxAppImage {
        appimage_path: dir.join("fixture.AppImage"),
    };
    let meta = stage(dir, "linux-arm64.AppImage");
    let inner = Mutex::new(UpdaterInner {
        phase: restore(dir, "installed", "linux-arm64", &mode).unwrap(),
        last_checked_unix_ms: None,
        checking: false,
        downloading: false,
        cancel_tx: None,
    });
    assert_eq!(verified_path(&inner, dir).unwrap(), meta.staged_path);
    std::fs::write(&meta.staged_path, b"changed").unwrap();
    assert!(verified_path(&inner, dir).is_err());
    assert_eq!(
        inner.into_inner().unwrap().phase,
        UpdaterPhase::Available(meta.target)
    );
    assert!(restore(dir, "installed", "linux-arm64", &mode).is_none());
}
