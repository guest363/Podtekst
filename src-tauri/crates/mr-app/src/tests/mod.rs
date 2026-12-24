use crate::cli::{Cli, CtcMode};
use crate::http;
use crate::recording;
use clap::Parser;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

/// Сериализует тесты, которым нужны переменные окружения или глобальное
/// состояние процесса (`summary::is_active`, очередь расшифровки, флаги записи).
pub(crate) static TEST_ENV_LOCK: Mutex<()> = Mutex::new(());

pub(crate) struct TempDataDir {
    dir: PathBuf,
    prev_env: Vec<(&'static str, Option<OsString>)>,
    _lock: MutexGuard<'static, ()>,
}

impl TempDataDir {
    pub(crate) fn new(tag: &str) -> Self {
        let lock = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("mr-{tag}-{}-{nanos}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut this = Self {
            dir,
            prev_env: Vec::new(),
            _lock: lock,
        };
        let path = this.dir.clone();
        this.set_var("MEETING_RECORDER_DATA_DIR", &path);
        this
    }

    pub(crate) fn path(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn set_var(&mut self, key: &'static str, val: impl AsRef<std::ffi::OsStr>) {
        if !self.prev_env.iter().any(|(k, _)| *k == key) {
            self.prev_env.push((key, std::env::var_os(key)));
        }
        std::env::set_var(key, val);
    }

    pub(crate) fn remove_var(&mut self, key: &'static str) {
        if !self.prev_env.iter().any(|(k, _)| *k == key) {
            self.prev_env.push((key, std::env::var_os(key)));
        }
        std::env::remove_var(key);
    }

    pub(crate) fn with_save_dir(self, subdir: &str) -> (Self, PathBuf) {
        let save = if subdir.is_empty() {
            self.dir.clone()
        } else {
            self.dir.join(subdir)
        };
        std::fs::create_dir_all(&save).unwrap();
        std::fs::write(
            self.dir.join("config.json"),
            serde_json::to_vec(&json!({"save_dir": save})).unwrap(),
        )
        .unwrap();
        (self, save)
    }
}

impl Drop for TempDataDir {
    fn drop(&mut self) {
        for (key, prev) in self.prev_env.drain(..).rev() {
            match prev {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

mod cli_and_recording;
mod live_api_tests;
