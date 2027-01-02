use super::*;
use crate::duplicates::{
    self, DuplicateMatchMode, DuplicateScanJob, DuplicateScanPhase, DuplicateScanStatus,
};
use crate::models::Filters;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

fn temp_db() -> (tempfile::TempDir, Database) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("test.db");
    let db = Database::open(&path).expect("open db");
    (dir, db)
}

mod baselines_and_pairs;
mod duplicate_scans;
mod runs_and_retention;
