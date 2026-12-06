#![allow(unused_variables, dead_code, clippy::todo)] // WP0 stub: removed by the owning WP
//! Feature "fake" (dev-dependency of gd-engine tests and plugin tests).

use crate::{Chunk, HostIo, IoError, ProcId, Spawn};
use std::collections::BTreeMap;

/// Replays transcripts in the normative format of §6.7 (argv prefix → chunks, exit, files the process writes);
/// stepped clock (`now_ms` += 500 per tick); in-memory project/data files; capability and trust toggles.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FakeIo {
    now_ms: u64,
    capabilities: Vec<String>,
    project_files: BTreeMap<String, String>,
    data_files: BTreeMap<String, String>,
    storage: BTreeMap<String, String>,
}

impl FakeIo {
    pub fn from_transcripts(dir: &str) -> Self {
        todo!()
    }
}

impl HostIo for FakeIo {
    fn now_ms(&self) -> u64 {
        todo!()
    }
    fn has_capability(&self, cap: &str) -> bool {
        todo!()
    }
    fn trusted(&self, root: &str) -> bool {
        todo!()
    }
    fn spawn(&mut self, root: &str, s: &Spawn) -> Result<ProcId, IoError> {
        todo!()
    }
    fn poll(&mut self, id: ProcId) -> Result<Chunk, IoError> {
        todo!()
    }
    fn kill(&mut self, id: ProcId) -> Result<(), IoError> {
        todo!()
    }
    fn release(&mut self, id: ProcId) {
        todo!()
    }
    fn read_project_file(&mut self, root: &str, rel: &str) -> Result<String, IoError> {
        todo!()
    }
    fn project_exists(&mut self, root: &str, rel: &str) -> Result<bool, IoError> {
        todo!()
    }
    fn write_project_file(&mut self, root: &str, rel: &str, text: &str) -> Result<(), IoError> {
        todo!()
    }
    fn find_project_files(&mut self, root: &str, glob: &str, limit: u32) -> Result<Vec<String>, IoError> {
        todo!()
    }
    fn read_external(&mut self, abs: &str) -> Result<String, IoError> {
        todo!()
    }
    fn stat_external(&mut self, abs: &str) -> Result<Option<u64>, IoError> {
        todo!()
    }
    fn data_dir(&mut self) -> Result<String, IoError> {
        todo!()
    }
    fn read_data(&mut self, name: &str) -> Result<Option<String>, IoError> {
        todo!()
    }
    fn write_data(&mut self, name: &str, text: &str) -> Result<(), IoError> {
        todo!()
    }
    fn storage_get(&mut self, key: &str) -> Option<String> {
        todo!()
    }
    fn storage_set(&mut self, key: &str, value: &str) -> Result<(), IoError> {
        todo!()
    }
}
