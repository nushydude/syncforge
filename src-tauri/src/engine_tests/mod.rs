use super::*;
use crate::hashing;
use std::sync::Mutex;
use tempfile::TempDir;

const TEMP_SUFFIX: &str = ".syncforge.tmp";

fn temp_copy_path(dest: &Path) -> PathBuf {
    let name =
        dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    dest.with_file_name(format!("{name}{TEMP_SUFFIX}"))
}

fn prepared_for_test(
    db: &dyn DatabaseHandle,
    pair: &FolderPair,
    plan: SyncPlan,
    left: Vec<FileEntry>,
    right: Vec<FileEntry>,
) -> PreparedPlan {
    let root_keys =
        fs_identity::pair_root_keys(Path::new(&pair.left_path), Path::new(&pair.right_path))
            .unwrap();
    let baseline = db.load_sync_baseline(pair, &root_keys).unwrap();
    PreparedPlan {
        plan,
        preconditions: PlanPreconditions { left, right },
        root_keys,
        baseline_generation: baseline.generation,
        baseline_revision: baseline.baseline.map(|b| b.revision),
    }
}

fn dir_child_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read_dir")
        .map(|entry| entry.expect("dir entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn make_pair(
    left_dir: &Path,
    right_dir: &Path,
    mode: crate::models::SyncMode,
    policy: crate::models::ConflictPolicy,
) -> FolderPair {
    FolderPair {
        id: crate::persistence::new_pair_id(),
        name: "CaseTest".into(),
        left_path: left_dir.to_string_lossy().into_owned(),
        right_path: right_dir.to_string_lossy().into_owned(),
        mode,
        filters: crate::models::Filters::default(),
        conflict_policy: policy,
        enabled: true,
        continue_on_error: true,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 2,
    }
}

fn try_create_symlink_file(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(target, link) {
            Ok(()) => true,
            Err(err) if err.raw_os_error() == Some(1314) => false,
            Err(err) => panic!("unexpected symlink_file error: {err}"),
        }
    }
}

mod case_renames;
mod fresh_and_reviewed;
mod fs_and_preconditions;
mod integration;
