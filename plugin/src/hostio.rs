//! `SdkHostIo`: `impl gd_engine::HostIo` over `openidea_plugin::host` (docs/DESIGN.md §3.4; 13c).
//! WP0 stub: every call fails with `IoError::Failed` until 13c implements the mapping.
#![allow(unused_variables, dead_code)] // WP0 stub: removed by 13c

use gd_engine::{Chunk, HostIo, IoError, ProcId, Spawn};

fn unimplemented_io() -> IoError {
    IoError::Failed("SdkHostIo: not implemented yet (13c)".to_string())
}

/// Process handles live here between calls (≤ 8 host slots).
#[derive(Default)]
pub struct SdkHostIo {}

impl HostIo for SdkHostIo {
    fn now_ms(&self) -> u64 {
        0
    }
    fn has_capability(&self, cap: &str) -> bool {
        false
    }
    fn trusted(&self, root: &str) -> bool {
        false
    }
    fn spawn(&mut self, root: &str, s: &Spawn) -> Result<ProcId, IoError> {
        Err(unimplemented_io())
    }
    fn poll(&mut self, id: ProcId) -> Result<Chunk, IoError> {
        Err(unimplemented_io())
    }
    fn kill(&mut self, id: ProcId) -> Result<(), IoError> {
        Err(unimplemented_io())
    }
    fn release(&mut self, id: ProcId) {}
    fn read_project_file(&mut self, root: &str, rel: &str) -> Result<String, IoError> {
        Err(unimplemented_io())
    }
    fn project_exists(&mut self, root: &str, rel: &str) -> Result<bool, IoError> {
        Err(unimplemented_io())
    }
    fn write_project_file(&mut self, root: &str, rel: &str, text: &str) -> Result<(), IoError> {
        Err(unimplemented_io())
    }
    fn find_project_files(&mut self, root: &str, glob: &str, limit: u32) -> Result<Vec<String>, IoError> {
        Err(unimplemented_io())
    }
    fn read_external(&mut self, abs: &str) -> Result<String, IoError> {
        Err(unimplemented_io())
    }
    fn stat_external(&mut self, abs: &str) -> Result<Option<u64>, IoError> {
        Err(unimplemented_io())
    }
    fn data_dir(&mut self) -> Result<String, IoError> {
        Err(unimplemented_io())
    }
    fn read_data(&mut self, name: &str) -> Result<Option<String>, IoError> {
        Err(unimplemented_io())
    }
    fn write_data(&mut self, name: &str, text: &str) -> Result<(), IoError> {
        Err(unimplemented_io())
    }
    fn storage_get(&mut self, key: &str) -> Option<String> {
        None
    }
    fn storage_set(&mut self, key: &str, value: &str) -> Result<(), IoError> {
        Err(unimplemented_io())
    }
}
