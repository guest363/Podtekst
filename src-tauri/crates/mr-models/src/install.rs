use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::download::{download_with_resume, file_matches, tmp_dir, DownloadLock, ProgressEvent};
use crate::manifest::{ModelEntry, ModelFile, ModelsManifest};
use crate::state::{
    load_state_in, save_state_in, update_state, InstalledFile, InstalledInfo, StateLock,
};
use crate::status::record_conflicts;
use crate::{is_placeholder_sha, models_dir, sha256_of_file, ModelsError, Result};

const STAGING_SUFFIX: &str = ".new";
const OLD_MARK: &str = ".old-";
/// Докачка, брошенная больше месяца назад, вряд ли продолжится: Range с чужого
/// смещения бесполезен, а место файл занимает.
const PART_MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Запас сверх двух полных наборов: манифест, логи и WAV-заголовки записи.
const SPACE_RESERVE_BYTES: u64 = 512 * 1024 * 1024;

/// Одновременно в процессе идёт максимум одна установка: иначе два потока
/// качают набор в один staging и публикуют его по очереди.
static INSTALL_SLOT: Mutex<()> = Mutex::new(());

/// Тесты миграции (`get_models_status`) и `download_or_update_model*` делят глобальный `INSTALL_SLOT`.
#[cfg(test)]
pub(crate) static INSTALL_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Забытый лок проявился бы как случайный WouldBlock в параллельном прогоне;
/// паника делает нарушение детерминированным и сразу называет виновника.
#[cfg(test)]
fn assert_install_test_lock_held() {
    if INSTALL_TEST_LOCK.try_lock().is_ok() {
        panic!("тест зовёт установку модели без INSTALL_TEST_LOCK");
    }
}

/// Межпроцессный замок установки на файле: ОС снимает его сама при падении,
/// поэтому второй экземпляр приложения не должен «восстанавливать» чужой staging.
pub(crate) struct InstallLock {
    _file: fs::File,
}

fn lock_install(root: &Path) -> Option<InstallLock> {
    fs::create_dir_all(root).ok()?;
    let file = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(root.join(".install.lock"))
        .ok()?;
    match file.try_lock() {
        Ok(()) => Some(InstallLock { _file: file }),
        Err(_) => None,
    }
}

fn begin_install(root: &Path) -> Result<(std::sync::MutexGuard<'static, ()>, InstallLock)> {
    #[cfg(test)]
    assert_install_test_lock_held();
    let slot = match INSTALL_SLOT.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            return Err(ModelsError::Other("установка модели уже идёт".to_string()));
        }
    };
    let lock = lock_install(root).ok_or_else(|| {
        ModelsError::Other("установка модели уже идёт в другом экземпляре приложения".to_string())
    })?;
    Ok((slot, lock))
}

/// Скачивать набор нужно с запасом на второй экземпляр только при обновлении:
/// старый каталог живёт до успешной публикации нового.
pub(crate) fn required_space(total_bytes: u64, replacing: bool) -> u64 {
    let copies = if replacing { 2 } else { 1 };
    total_bytes
        .saturating_mul(copies)
        .saturating_add(SPACE_RESERVE_BYTES)
}

pub fn check_space(root: &Path, total_bytes: u64, replacing: bool) -> Result<()> {
    let need = required_space(total_bytes, replacing);
    let free = fs2::available_space(root).unwrap_or(u64::MAX);
    if free < need {
        return Err(ModelsError::NoSpace {
            need_bytes: need,
            free_bytes: free,
        });
    }
    Ok(())
}

/// Убрать следы прерванной установки: недокачанный staging (`<id>.new`) и
/// вернуть на место каталог, унесённый в `<id>.old-<pid>`. Недокачанные
/// `.part` в `<id>/.tmp` переживают перезапуск: докачка продолжается по Range.
///
/// Вызывается один раз при первом обращении к статусу (UI спрашивает его сразу
/// после старта) и перед каждой установкой: посреди работающей установки
/// восстановление уничтожило бы staging, поэтому его пропускают.
pub(crate) fn recover_interrupted(root: &Path) -> Result<()> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let mut first_err: Option<std::io::Error> = None;
    let mut olds: Vec<(SystemTime, PathBuf)> = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                first_err.get_or_insert(error);
                continue;
            }
        };
        let name = entry.file_name().to_string_lossy().to_string();
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if name.ends_with(STAGING_SUFFIX) {
            if let Err(error) = fs::remove_dir_all(&path) {
                first_err.get_or_insert(error);
            }
        } else if name.contains(OLD_MARK) {
            let at = fs::metadata(&path)
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            olds.push((at, path));
        } else {
            remove_stale_parts(&path);
        }
    }
    // Самый свежий каталог восстанавливаем первым: он и есть последняя версия.
    olds.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    for (_, old) in olds {
        let Some(base) = old
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .and_then(|name| name.split_once(OLD_MARK).map(|(base, _)| base.to_string()))
        else {
            continue;
        };
        let target = root.join(base);
        let res = if target.exists() {
            fs::remove_dir_all(&old)
        } else {
            fs::rename(&old, &target)
        };
        if let Err(error) = res {
            first_err.get_or_insert(error);
        }
    }
    if let Some(error) = first_err {
        return Err(error.into());
    }
    Ok(())
}

fn remove_stale_parts(model_dir: &Path) {
    let Ok(entries) = fs::read_dir(tmp_dir(model_dir)) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().ends_with(".part") {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .map(|at| now.duration_since(at).is_ok_and(|age| age > PART_MAX_AGE))
            .unwrap_or(false);
        if stale {
            let _ = fs::remove_file(entry.path());
        }
    }
}

pub(crate) fn ensure_recovered(root: &Path) {
    static RECOVERED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    let recovered = RECOVERED.get_or_init(|| Mutex::new(HashSet::new()));
    if recovered
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(root)
    {
        return;
    }
    // Чужой процесс ставит модель: восстановление уничтожило бы его staging.
    // Корень помечаем выполненным только после успешной работы, иначе ошибка
    // ФС навсегда скрыла бы восстановление для этого каталога.
    let Some(_lock) = lock_install(root) else {
        return;
    };
    #[cfg(test)]
    assert_install_test_lock_held();
    let _slot = match INSTALL_SLOT.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return,
    };
    if recover_interrupted(root).is_ok() {
        recovered
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(root.to_path_buf());
    }
}

const RENAMED_IDS: [(&str, &str); 2] = [
    ("asr-gigaam-v3-rnnt-int8", "asr-gigaam-v4-rnnt-int8"),
    ("asr-gigaam-v3-e2e-ctc-int8", "asr-gigaam-v4-e2e-ctc-int8"),
];

pub(crate) fn migrate_renamed(root: &Path, manifest: &ModelsManifest) {
    let pending = RENAMED_IDS
        .iter()
        .any(|(old_id, new_id)| root.join(old_id).is_dir() && !root.join(new_id).exists());
    if !pending {
        return;
    }
    let Some(_install) = lock_install(root) else {
        return;
    };
    #[cfg(test)]
    assert_install_test_lock_held();
    let Ok(_slot) = INSTALL_SLOT.try_lock() else {
        return;
    };
    let Ok(_state_lock) = StateLock::acquire(root) else {
        return;
    };
    let mut state = load_state_in(root);
    let mut dirty = false;
    for (old_id, new_id) in RENAMED_IDS {
        let old_dir = root.join(old_id);
        let new_dir = root.join(new_id);
        if !old_dir.is_dir() || new_dir.exists() {
            continue;
        }
        let Some(spec) = manifest.models.iter().find(|m| m.id == new_id) else {
            continue;
        };
        let Some(old_info) = state.installed.get(old_id) else {
            continue;
        };
        if old_info.files.is_empty() || record_conflicts(spec, old_info) {
            continue;
        }
        let files_ok = !spec.files.is_empty()
            && spec.files.iter().all(|f| {
                old_dir
                    .join(&f.filename)
                    .metadata()
                    .is_ok_and(|md| md.is_file() && (f.size_bytes == 0 || md.len() == f.size_bytes))
            });
        if !files_ok || fs::rename(&old_dir, &new_dir).is_err() {
            continue;
        }
        if let Some(mut info) = state.installed.remove(old_id) {
            info.version = spec.version.clone();
            info.order = Some(spec.order);
            info.source_revision = Some(spec.upstream.revision.clone()).filter(|r| !r.is_empty());
            state.installed.insert(new_id.to_string(), info);
            dirty = true;
        }
    }
    if dirty {
        let _ = save_state_in(root, &state);
    }
}

/// Определяет, есть ли в каталоге модели что-то кроме `.tmp` от прерванной загрузки.
fn has_installed_files(dir: &Path) -> bool {
    match fs::read_dir(dir) {
        Ok(mut entries) => entries.any(|entry| match entry {
            Ok(entry) => entry.file_name() != ".tmp",
            Err(_) => true,
        }),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

pub fn download_or_update_model(
    app_data: &Path,
    manifest: &ModelsManifest,
    model_id: &str,
    on_progress: &dyn Fn(ProgressEvent),
) -> Result<()> {
    download_or_update_model_cancellable(app_data, manifest, model_id, &|| false, on_progress)
}

pub fn download_or_update_model_cancellable(
    app_data: &Path,
    manifest: &ModelsManifest,
    model_id: &str,
    should_abort: &dyn Fn() -> bool,
    on_progress: &dyn Fn(ProgressEvent),
) -> Result<()> {
    let spec = manifest
        .models
        .iter()
        .find(|m| m.id == model_id)
        .ok_or_else(|| ModelsError::NotFound(model_id.to_string()))?;
    if should_abort() {
        return Err(ModelsError::Cancelled);
    }
    // Путь строим из id манифеста: даже при коллизии входа инвариант не зависит от порядка.
    crate::manifest::check_id(&spec.id).map_err(ModelsError::Other)?;
    for file in &spec.files {
        crate::manifest::check_filename(&spec.id, &file.filename).map_err(ModelsError::Other)?;
    }
    let root = models_dir(app_data);
    let _install = begin_install(&root)?;
    recover_interrupted(&root)?;
    let total: u64 = spec.files.iter().map(|f| f.size_bytes).sum();
    check_space(&root, total, has_installed_files(&root.join(&spec.id)))?;
    // `.tmp` живёт в рабочем каталоге модели, а не в staging: перезапуск
    // удаляет staging, но обязан сохранить `.part` и уже проверенные файлы.
    let tmp = tmp_dir(&root.join(&spec.id));
    fs::create_dir_all(&tmp)?;
    for file in &spec.files {
        if should_abort() {
            return Err(ModelsError::Cancelled);
        }
        fetch_file(&tmp, file, should_abort, on_progress)?;
    }
    if should_abort() {
        return Err(ModelsError::Cancelled);
    }
    let staging = root.join(format!("{}{STAGING_SUFFIX}", spec.id));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging)?;
    for file in &spec.files {
        fs::rename(tmp.join(&file.filename), staging.join(&file.filename))?;
    }
    publish(&root, &staging, &spec.id)?;
    let info = installed_info(spec);
    update_state(&root, |state| {
        state.installed.insert(spec.id.clone(), info);
    })
}

/// Удаляет установленный каталог модели и очищает её запись в `state.json`.
pub fn remove_model(app_data: &Path, model_id: &str) -> Result<()> {
    crate::manifest::check_id(model_id).map_err(ModelsError::Other)?;
    let root = models_dir(app_data);
    let _guards = begin_install(&root)?;
    let old_prefix = format!("{model_id}{OLD_MARK}");
    let staging_name = format!("{model_id}{STAGING_SUFFIX}");
    if let Ok(entries) = fs::read_dir(&root) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name == staging_name || name.starts_with(&old_prefix) {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
    let target = root.join(model_id);
    if target.exists() {
        fs::remove_dir_all(&target)?;
    }
    update_state(&root, |state| {
        state.installed.remove(model_id);
    })
}

fn installed_info(spec: &ModelEntry) -> InstalledInfo {
    InstalledInfo {
        version: spec.version.clone(),
        order: Some(spec.order),
        files: spec
            .files
            .iter()
            .map(|f| InstalledFile {
                filename: f.filename.clone(),
                sha256: f.sha256.to_ascii_lowercase(),
                size_bytes: f.size_bytes,
            })
            .collect(),
        source_revision: Some(spec.upstream.revision.clone()).filter(|r| !r.is_empty()),
        embedding_space: spec.embedding_space.clone(),
        installed_at: now_secs(),
    }
}

fn now_secs() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs().to_string())
        .unwrap_or_default()
}

fn fetch_file(
    tmp: &Path,
    file: &ModelFile,
    should_abort: &dyn Fn() -> bool,
    on_progress: &dyn Fn(ProgressEvent),
) -> Result<()> {
    if should_abort() {
        return Err(ModelsError::Cancelled);
    }
    let target = tmp.join(&file.filename);
    if target.is_file() && file_matches(&target, file.size_bytes, &file.sha256) {
        return Ok(());
    }
    let part = tmp.join(format!("{}.part", file.filename));
    let _lock = DownloadLock::acquire(tmp, &file.filename)?;
    if part.is_file() && file_matches(&part, file.size_bytes, &file.sha256) {
        fs::rename(&part, &target)?;
        return Ok(());
    }
    let mut last: Option<ModelsError> = None;
    for url in std::iter::once(&file.url_hf)
        .chain(file.mirrors.iter())
        .filter(|u| !u.is_empty())
    {
        if should_abort() {
            return Err(ModelsError::Cancelled);
        }
        match download_with_resume(url, &part, file.size_bytes, should_abort, on_progress) {
            Ok(()) => match verify_file(&part, file) {
                Ok(()) => {
                    fs::rename(&part, &target)?;
                    return Ok(());
                }
                Err(error) => {
                    let _ = fs::remove_file(&part);
                    last = Some(error);
                }
            },
            Err(ModelsError::Cancelled) => return Err(ModelsError::Cancelled),
            Err(error) => last = Some(error),
        }
    }
    Err(last.unwrap_or_else(|| ModelsError::Other(format!("не удалось скачать {}", file.filename))))
}

fn verify_file(path: &Path, file: &ModelFile) -> Result<()> {
    let len = fs::metadata(path)?.len();
    if file.size_bytes > 0 && len != file.size_bytes {
        return Err(ModelsError::Net(format!(
            "{}: {} из {} байт",
            file.filename, len, file.size_bytes
        )));
    }
    if is_placeholder_sha(&file.sha256) {
        return Err(ModelsError::Other(format!(
            "{}: отсутствует контрольная сумма SHA-256",
            file.filename
        )));
    }
    let actual = sha256_of_file(path)?;
    if !actual.eq_ignore_ascii_case(&file.sha256) {
        return Err(ModelsError::ShaMismatch {
            file: file.filename.clone(),
            expected: file.sha256.clone(),
            actual,
        });
    }
    Ok(())
}

/// Публикация набора: рабочий каталог уносится в `<id>.old-<pid>`, staging
/// встаёт на его место. Пока новая версия не встала, старая остаётся целой.
fn publish(root: &Path, staging: &Path, id: &str) -> Result<()> {
    let target = root.join(id);
    let old = root.join(format!("{id}{OLD_MARK}{}", std::process::id()));
    if target.exists() {
        fs::rename(&target, &old)?;
    }
    match fs::rename(staging, &target) {
        Ok(()) => {
            let _ = fs::remove_dir_all(&old);
            Ok(())
        }
        Err(error) => {
            if old.exists() {
                let _ = fs::rename(&old, &target);
            }
            Err(error.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir;

    fn model_file(name: &str) -> ModelFile {
        ModelFile {
            filename: name.to_string(),
            url_hf: "https://example.invalid/x".to_string(),
            mirrors: vec![],
            size_bytes: 0,
            sha256: "0".repeat(64),
            optional: false,
        }
    }

    #[test]
    fn staging_is_removed_and_part_survives_crash_on_second_file() {
        let tmp = testdir::TempDir::new("recover-new");
        let root = models_dir(&tmp);
        let model = root.join("m");
        fs::create_dir_all(model.join(".tmp")).unwrap();
        fs::write(model.join("a.onnx"), b"old").unwrap();
        // Крах посреди скачивания: staging с первым файлом и `.part` второго.
        let staging = root.join("m.new");
        fs::create_dir_all(staging.join(".tmp")).unwrap();
        fs::write(staging.join("a.onnx"), b"new").unwrap();
        fs::write(model.join(".tmp/b.onnx.part"), b"part").unwrap();
        recover_interrupted(&root).unwrap();
        assert!(!staging.exists(), "недокачанный staging удалён");
        assert_eq!(fs::read(model.join("a.onnx")).unwrap(), b"old".to_vec());
        assert!(
            model.join(".tmp/b.onnx.part").is_file(),
            "недокачанный .part переживает перезапуск"
        );
    }

    #[test]
    fn ensure_recovered_memoizes_each_root_separately() {
        let _lock = INSTALL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp1 = testdir::TempDir::new("ensure-root1");
        let root1 = models_dir(&tmp1);
        let tmp2 = testdir::TempDir::new("ensure-root2");
        let root2 = models_dir(&tmp2);
        fs::create_dir_all(root1.join("m.new")).unwrap();
        fs::create_dir_all(root2.join("m.new")).unwrap();
        ensure_recovered(&root1);
        ensure_recovered(&root2);
        assert!(!root1.join("m.new").exists(), "первый корень восстановлен");
        assert!(
            !root2.join("m.new").exists(),
            "второй корень не должен прятаться за глобальным флагом"
        );

        fs::create_dir_all(root1.join("again.new")).unwrap();
        ensure_recovered(&root1);
        assert!(
            root1.join("again.new").exists(),
            "уже обработанный корень повторно не сканируется"
        );
    }

    #[test]
    fn stale_parts_are_removed_and_fresh_kept() {
        let tmp = testdir::TempDir::new("recover-parts");
        let root = models_dir(&tmp);
        let parts = root.join("m/.tmp");
        fs::create_dir_all(&parts).unwrap();
        let stale = parts.join("old.onnx.part");
        let fresh = parts.join("new.onnx.part");
        fs::write(&stale, b"old").unwrap();
        fs::write(&fresh, b"new").unwrap();
        fs::File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_modified(SystemTime::now() - (PART_MAX_AGE + Duration::from_secs(1)))
            .unwrap();
        recover_interrupted(&root).unwrap();
        assert!(!stale.exists(), "протухший .part удалён");
        assert!(fresh.is_file(), "свежий .part сохранён для докачки");
    }

    #[cfg(unix)]
    #[test]
    fn restart_resumes_part_by_range() {
        use sha2::{Digest, Sha256};
        use std::io::{Read, Write};

        let tmp = testdir::TempDir::new("resume");
        let root = models_dir(&tmp);
        let model = root.join("m");
        fs::create_dir_all(model.join(".tmp")).unwrap();
        let body = b"0123456789abcdef".to_vec();
        let prefix = 6;
        fs::write(model.join(".tmp/a.onnx.part"), &body[..prefix]).unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a.onnx", listener.local_addr().unwrap());
        let expected = body.clone();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().ok()?;
            let mut head = [0u8; 4096];
            let n = stream.read(&mut head).ok()?;
            let request = String::from_utf8_lossy(&head[..n]).to_string();
            let range = format!("range: bytes={prefix}-");
            if !request
                .lines()
                .any(|line| line.eq_ignore_ascii_case(&range))
            {
                return None;
            }
            let rest = &expected[prefix..];
            let response = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                rest.len(),
                prefix,
                expected.len() - 1,
                expected.len()
            );
            stream.write_all(response.as_bytes()).ok()?;
            stream.write_all(rest).ok()?;
            Some(request)
        });

        recover_interrupted(&root).unwrap();
        assert!(
            model.join(".tmp/a.onnx.part").is_file(),
            "докачка сохранена"
        );
        let file = ModelFile {
            filename: "a.onnx".to_string(),
            url_hf: url,
            mirrors: vec![],
            size_bytes: body.len() as u64,
            sha256: crate::hex::encode(Sha256::digest(&body)),
            optional: false,
        };
        fetch_file(&model.join(".tmp"), &file, &|| false, &|_| {}).expect("докачка");
        assert_eq!(fs::read(model.join(".tmp/a.onnx")).unwrap(), body);
        assert!(!model.join(".tmp/a.onnx.part").exists());
        assert!(server.join().unwrap().is_some(), "запрос Range");
    }

    #[test]
    fn failed_publish_keeps_previous_version() {
        let tmp = testdir::TempDir::new("publish-fail");
        let root = models_dir(&tmp);
        fs::create_dir_all(root.join("m")).unwrap();
        fs::write(root.join("m/a.onnx"), b"old").unwrap();
        // Без нового каталога rename невозможен — откат к старой версии.
        assert!(publish(&root, &root.join("m.new"), "m").is_err());
        assert_eq!(fs::read(root.join("m/a.onnx")).unwrap(), b"old".to_vec());
    }

    #[test]
    fn newest_old_copy_is_restored_when_model_dir_is_gone() {
        let tmp = testdir::TempDir::new("recover-old");
        let root = models_dir(&tmp);
        for (pid, payload) in [(10, b"older".as_slice()), (20, b"newest".as_slice())] {
            let dir = root.join(format!("m.old-{pid}"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("a.onnx"), payload).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        recover_interrupted(&root).unwrap();
        assert_eq!(
            fs::read(root.join("m").join("a.onnx")).unwrap(),
            b"newest".to_vec(),
            "восстановлен самый свежий каталог"
        );
        assert!(!root.join("m.old-10").exists());
        assert!(!root.join("m.old-20").exists());
    }

    #[test]
    fn extra_old_copies_are_dropped_when_model_dir_exists() {
        let tmp = testdir::TempDir::new("recover-extra");
        let root = models_dir(&tmp);
        fs::create_dir_all(root.join("m")).unwrap();
        fs::create_dir_all(root.join("m.old-1")).unwrap();
        recover_interrupted(&root).unwrap();
        assert!(root.join("m").is_dir());
        assert!(!root.join("m.old-1").exists());
    }

    #[test]
    fn unknown_model_errors() {
        let _lock = INSTALL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = testdir::TempDir::new("nf");
        let r = download_or_update_model(&tmp, crate::bundled(), "no-such-model", &|_| {});
        assert!(matches!(r, Err(ModelsError::NotFound(_))));
    }

    #[test]
    fn verify_file_rejects_truncated_and_placeholder_sha() {
        let tmp = testdir::TempDir::new("verify");
        let path = tmp.join("a.onnx");
        fs::write(&path, b"12345678").unwrap();
        let valid_sha = sha256_of_file(&path).unwrap();

        let mut file = model_file("a.onnx");
        file.size_bytes = 8;
        file.sha256 = String::new();
        assert!(verify_file(&path, &file).is_err(), "пустой sha отклонён");
        file.sha256 = "REPLACE_ME".to_string();
        assert!(verify_file(&path, &file).is_err(), "заглушка sha отклонена");

        file.sha256 = valid_sha;
        fs::write(&path, b"123").unwrap();
        assert!(verify_file(&path, &file).is_err(), "недокачанный файл");
        fs::write(&path, b"12345678").unwrap();
        verify_file(&path, &file).expect("размер и sha сошлись");
    }

    #[test]
    fn cancelled_download_stops_without_touching_mirrors() {
        use std::io::Write;
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, Ordering};

        let _lock = INSTALL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let make_manifest = |primary_url: String, mirror_url: String| {
            let mut file = model_file("a.onnx");
            file.url_hf = primary_url;
            file.mirrors = vec![mirror_url];
            file.size_bytes = 20;
            let mut spec = crate::manifest::test_entry(1);
            spec.files = vec![file];
            ModelsManifest {
                manifest_version: 2,
                updated_at: String::new(),
                models: vec![spec],
            }
        };

        let primary = TcpListener::bind("127.0.0.1:0").unwrap();
        primary.set_nonblocking(true).unwrap();
        let mirror = TcpListener::bind("127.0.0.1:0").unwrap();
        mirror.set_nonblocking(true).unwrap();
        let manifest = make_manifest(
            format!("http://{}/a.onnx", primary.local_addr().unwrap()),
            format!("http://{}/a.onnx", mirror.local_addr().unwrap()),
        );
        let tmp1 = testdir::TempDir::new("cancel-pre");
        let err = download_or_update_model_cancellable(&tmp1, &manifest, "m", &|| true, &|_| {})
            .unwrap_err();
        assert!(matches!(err, ModelsError::Cancelled), "{err}");
        assert_eq!(
            primary.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert_eq!(
            mirror.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );

        let primary2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let primary2_url = format!("http://{}/a.onnx", primary2.local_addr().unwrap());
        let mirror2 = TcpListener::bind("127.0.0.1:0").unwrap();
        mirror2.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            use std::io::Read;
            let (mut stream, _) = primary2.accept().unwrap();
            let mut req = [0u8; 1024];
            let _ = stream.read(&mut req);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\nConnection: close\r\n\r\n0123456789",
            );
        });
        let manifest2 = make_manifest(
            primary2_url,
            format!("http://{}/a.onnx", mirror2.local_addr().unwrap()),
        );
        let tmp2 = testdir::TempDir::new("cancel-mid");
        let aborted = AtomicBool::new(false);
        let err = download_or_update_model_cancellable(
            &tmp2,
            &manifest2,
            "m",
            &|| aborted.load(Ordering::SeqCst),
            &|_| {
                aborted.store(true, Ordering::SeqCst);
            },
        )
        .unwrap_err();
        assert!(matches!(err, ModelsError::Cancelled), "{err}");
        assert_eq!(
            mirror2.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        server.join().unwrap();
    }

    #[test]
    fn remove_model_deletes_dir_and_state() {
        let _lock = INSTALL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = testdir::TempDir::new("remove");
        let root = models_dir(&tmp);
        fs::create_dir_all(root.join("sum-test")).unwrap();
        fs::write(root.join("sum-test").join("w.gguf"), b"weights").unwrap();
        update_state(&root, |state| {
            state
                .installed
                .insert("sum-test".to_string(), InstalledInfo::default());
        })
        .unwrap();

        remove_model(&tmp, "sum-test").unwrap();
        assert!(!root.join("sum-test").exists());
        assert!(!load_state_in(&root).installed.contains_key("sum-test"));
        assert!(remove_model(&tmp, "../escape").is_err());
    }

    #[test]
    fn recover_interrupted_errors_when_root_is_not_a_dir() {
        let tmp = testdir::TempDir::new("recover-err");
        recover_interrupted(&tmp.join("missing")).unwrap();
        let file = tmp.join("not-a-dir");
        fs::write(&file, b"x").unwrap();
        assert!(recover_interrupted(&file).is_err());
    }

    #[test]
    fn has_installed_files_ignores_tmp_only_dir() {
        let tmp = testdir::TempDir::new("has-installed");
        let model = tmp.join("m");
        assert!(!has_installed_files(&model));
        fs::create_dir_all(model.join(".tmp")).unwrap();
        fs::write(model.join(".tmp/a.part"), b"part").unwrap();
        assert!(!has_installed_files(&model));
        fs::write(model.join("a.onnx"), b"weights").unwrap();
        assert!(has_installed_files(&model));
    }
}
