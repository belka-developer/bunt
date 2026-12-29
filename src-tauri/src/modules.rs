//! Компоненты (запреты и другие утилиты) лежат в папке `modules` рядом с exe Бунта:
//!
//! ```text
//! <папка Бунта>\modules\state.json              какая версия каждого компонента активна
//! <папка Бунта>\modules\discord\<версия>\...    файлы компонента
//! <папка Бунта>\modules\.staging\<id>-<pid>-<n>\ временная папка одного запуска загрузки
//! ```
//!
//! Новая версия ставится рядом со старой, ничего не перезаписывается.

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

static STAGING_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static INSTALL_COMMIT_LOCK: Mutex<()> = Mutex::new(());
// Inno Setup writes directly to FPTN's final directory, so serialize that installer only.
static FPTN_INSTALL_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug)]
pub(crate) struct ArchiveLimits {
    pub(crate) max_archive_bytes: u64,
    pub(crate) max_unpacked_bytes: u64,
    pub(crate) max_file_bytes: u64,
    pub(crate) max_entries: usize,
}

const MIB: u64 = 1024 * 1024;

/// Download and extraction budgets reflect the expected size of each component's release format.
pub(crate) fn archive_limits(id: &str) -> ArchiveLimits {
    let (archive_mib, unpacked_mib, entries) = match id {
        "discord" => (128, 512, 20_000),
        "telegram" => (64, 256, 10_000),
        "fptn" => (256, 512, 2_000),
        "wg" => (512, 1_024, 20_000),
        "vless" | "proxy" => (128, 512, 5_000),
        "wintun" => (16, 64, 1_000),
        "telegram-runtime" => (64, 128, 2_000),
        _ => (128, 512, 10_000),
    };
    ArchiveLimits {
        max_archive_bytes: archive_mib * MIB,
        max_unpacked_bytes: unpacked_mib * MIB,
        max_file_bytes: unpacked_mib * MIB,
        max_entries: entries,
    }
}

fn check_content_length(total: Option<u64>, max_bytes: u64) -> Result<(), String> {
    if total.is_some_and(|size| size > max_bytes) {
        return Err(format!(
            "Размер загрузки превышает лимит {} МиБ.",
            max_bytes / MIB
        ));
    }
    Ok(())
}

fn next_download_size(current: u64, chunk_len: usize, max_bytes: u64) -> Result<u64, String> {
    let chunk_len =
        u64::try_from(chunk_len).map_err(|_| "Размер загрузки не помещается в u64".to_string())?;
    let next = current
        .checked_add(chunk_len)
        .ok_or("Переполнение размера загрузки")?;
    if next > max_bytes {
        return Err(format!(
            "Размер загрузки превышает лимит {} МиБ.",
            max_bytes / MIB
        ));
    }
    Ok(next)
}

/// Rejects Windows-specific path tricks as well as traversal before the ZIP library's platform check.
pub(crate) fn safe_zip_rel_path(name: &str) -> Result<PathBuf, String> {
    let trailing_separator = name.ends_with('/') && !name.ends_with("//");
    let normalized = if trailing_separator {
        &name[..name.len() - 1]
    } else {
        name
    };
    let parts: Vec<_> = name.split('/').collect();
    if name.is_empty()
        || name.starts_with('/')
        || name.starts_with('\\')
        || name.contains('\\')
        || parts.iter().enumerate().any(|(index, part)| {
            if part.is_empty() {
                return !(trailing_separator && index + 1 == parts.len());
            }
            if *part == ".."
                || *part == "."
                || part.contains(':')
                || part.ends_with(' ')
                || part.ends_with('.')
            {
                return true;
            }
            let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
            matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                || (stem.len() == 4
                    && (stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem.as_bytes()[3].is_ascii_digit()
                    && stem.as_bytes()[3] != b'0')
        })
    {
        return Err("В архиве обнаружен небезопасный путь.".into());
    }
    Ok(PathBuf::from(normalized))
}

/// Источники компонентов: id → (владелец, репозиторий).
pub(crate) fn source(id: &str) -> Result<(&'static str, &'static str), String> {
    match id {
        "discord" => Ok(("Flowseal", "zapret-discord-youtube")),
        "telegram" => Ok(("Flowseal", "tg-ws-proxy")),
        "fptn" => Ok(("fptn-project", "fptn")),
        "wg" => Ok(("amnezia-vpn", "amneziawg-windows-client")),
        "vless" | "proxy" => Ok(("XTLS", "Xray-core")),
        _ => Err(format!("Неизвестный компонент: {id}")),
    }
}

pub fn modules_root() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = exe.parent().ok_or("Не удалось определить папку Бунта")?;
    Ok(dir.join("modules"))
}

/// Создаёт отдельную временную папку для каждого запуска установки.
fn create_staging_dir(root: &Path, id: &str) -> Result<PathBuf, String> {
    let staging_root = root.join(".staging");
    fs::create_dir_all(&staging_root)
        .map_err(|e| format!("Нет прав на запись в {}: {e}", staging_root.display()))?;

    for _ in 0..100 {
        let sequence = STAGING_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let staging = staging_root.join(format!("{id}-{}-{sequence}", std::process::id()));
        match fs::create_dir(&staging) {
            Ok(()) => return Ok(staging),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Нет прав на запись в {}: {e}", staging.display())),
        }
    }

    Err("Не удалось создать уникальную временную папку установки.".into())
}

/// Защищает только короткую замену файлов компонента и обновление общего state.json.
fn commit_install<F>(root: &Path, id: &str, version: &str, promote: F) -> Result<(), String>
where
    F: FnOnce() -> Result<(), String>,
{
    let _guard = INSTALL_COMMIT_LOCK
        .lock()
        .map_err(|_| "Блокировка установки компонентов повреждена.".to_string())?;

    promote()?;

    let mut state = read_state(root);
    state.insert(id.to_string(), version.to_string());
    write_state(root, &state)?;

    if let Ok(entries) = fs::read_dir(root.join(id)) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let service_dir = match id {
                "telegram" => crate::telegram::is_service_dir(&name),
                "fptn" => crate::fptn::is_service_dir(&name),
                "wg" => crate::wg::is_service_dir(&name),
                "vless" | "proxy" => crate::vless::is_service_dir(&name),
                _ => false,
            };
            if name != version && !service_dir {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }

    Ok(())
}

fn promote_directory(
    root: &Path,
    id: &str,
    version: &str,
    deploy: &Path,
    target: &Path,
) -> Result<(), String> {
    commit_install(root, id, version, || {
        if target.is_dir() {
            fs::remove_dir_all(target)
                .map_err(|e| format!("Не удалось удалить старые файлы: {e}"))?;
        }
        fs::create_dir_all(target.parent().ok_or("Неверный путь")?).map_err(|e| e.to_string())?;
        fs::rename(deploy, target).map_err(|e| format!("Не удалось переместить файлы: {e}"))
    })
}

fn record_installed(root: &Path, id: &str, version: &str) -> Result<(), String> {
    let _guard = INSTALL_COMMIT_LOCK
        .lock()
        .map_err(|_| "Блокировка установки компонентов повреждена.".to_string())?;
    if !root.join(id).join(version).is_dir() {
        return Err("Компонент изменился во время операции. Повторите запрос.".into());
    }
    let mut state = read_state(root);
    state.insert(id.to_string(), version.to_string());
    write_state(root, &state)
}

type State = BTreeMap<String, String>;

fn read_state(root: &Path) -> State {
    fs::read_to_string(root.join("state.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn write_state(root: &Path, state: &State) -> Result<(), String> {
    crate::atomic_file::write_json(&root.join("state.json"), state)
}

#[derive(Deserialize, Clone)]
pub(crate) struct Release {
    pub(crate) tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    zipball_url: Option<String>,
    #[serde(default)]
    pub(crate) assets: Vec<Asset>,
}

#[derive(Deserialize, Clone)]
pub(crate) struct Asset {
    pub(crate) name: String,
    pub(crate) browser_download_url: String,
    pub(crate) size: Option<u64>,
    /// GitHub отдаёт хеш вида "sha256:..."
    pub(crate) digest: Option<String>,
}

#[derive(Serialize)]
pub struct Latest {
    version: String,
    size: Option<u64>,
}

#[derive(Serialize, Clone)]
struct Progress {
    id: String,
    downloaded: u64,
    total: Option<u64>,
    /// Что сейчас происходит (для компонентов с несколькими этапами установки)
    stage: Option<String>,
}

pub(crate) fn progress(app: &AppHandle, id: &str, downloaded: u64, total: u64, stage: &str) {
    let _ = app.emit(
        "module-progress",
        Progress {
            id: id.to_string(),
            downloaded,
            total: Some(total),
            stage: Some(stage.to_string()),
        },
    );
}

pub(crate) fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(concat!("Bunt/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

async fn fetch_release(id: &str) -> Result<Release, String> {
    let (owner, repo) = source(id)?;
    fetch_release_of(owner, repo).await
}

async fn fetch_release_of(owner: &str, repo: &str) -> Result<Release, String> {
    fetch_release_url(owner, repo, None).await
}

/// Релиз с конкретным тегом (нужен, чтобы сверить установленную версию с оригиналом).
pub(crate) async fn fetch_release_tag(id: &str, tag: &str) -> Result<Release, String> {
    let (owner, repo) = source(id)?;
    fetch_release_url(owner, repo, Some(tag)).await
}

fn archive_url(owner: &str, repo: &str, tag: &str) -> String {
    format!("https://github.com/{owner}/{repo}/archive/refs/tags/{tag}.zip")
}

fn cache(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, Release)>> {
    static C: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, Release)>>,
    > = std::sync::OnceLock::new();
    C.get_or_init(Default::default)
}

const RELEASE_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(600);
const RELEASE_CACHE_MAX_ENTRIES: usize = 128;

/// Релиз через API GitHub. Ответы кэшируются на 10 минут: лимит API без входа всего 60 запросов в час на адрес,
/// а Бунт спрашивает один и тот же релиз для версии, описания и проверок. Если лимит исчерпан (403),
/// тег берётся с обычной страницы релиза, а файлы качаются по прямой ссылке, это лимитом не считается.
async fn fetch_release_url(owner: &str, repo: &str, tag: Option<&str>) -> Result<Release, String> {
    let key = format!("{owner}/{repo}/{}", tag.unwrap_or("latest"));
    {
        let mut entries = cache().lock().unwrap();
        entries.retain(|_, (at, _)| at.elapsed() < RELEASE_CACHE_TTL);
        if let Some((_, rel)) = entries.get(&key) {
            return Ok(rel.clone());
        }
    }
    let url = match tag {
        Some(t) => format!("https://api.github.com/repos/{owner}/{repo}/releases/tags/{t}"),
        None => format!("https://api.github.com/repos/{owner}/{repo}/releases/latest"),
    };
    let resp = client()?
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("Нет связи с GitHub: {e}"))?;
    let status = resp.status();
    let rel = if status.is_success() {
        let mut rel: Release = resp
            .json()
            .await
            .map_err(|e| format!("Непонятный ответ GitHub: {e}"))?;
        // архив с обычного адреса вместо API, чтобы скачивание не тратило лимит
        rel.zipball_url = Some(archive_url(owner, repo, &rel.tag_name));
        rel
    } else if status == reqwest::StatusCode::FORBIDDEN
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        fallback_release(owner, repo, tag)
            .await
            .map_err(|e| format!("GitHub ограничил число запросов (403), попробуйте позже ({e})"))?
    } else {
        return Err(format!("GitHub ответил: {status}"));
    };
    {
        let mut entries = cache().lock().unwrap();
        entries.retain(|_, (at, _)| at.elapsed() < RELEASE_CACHE_TTL);
        if !entries.contains_key(&key) && entries.len() >= RELEASE_CACHE_MAX_ENTRIES {
            if let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(key, _)| key.clone())
            {
                entries.remove(&oldest);
            }
        }
        entries.insert(key, (std::time::Instant::now(), rel.clone()));
    }
    Ok(rel)
}

/// Релиз без API: тег из перенаправления страницы /releases/latest и архив по прямой ссылке.
async fn fallback_release(owner: &str, repo: &str, tag: Option<&str>) -> Result<Release, String> {
    let tag = match tag {
        Some(t) => t.to_string(),
        None => {
            let resp = client()?
                .get(format!("https://github.com/{owner}/{repo}/releases/latest"))
                .send()
                .await
                .map_err(|e| format!("Нет связи с GitHub: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("страница релиза: {}", resp.status()));
            }
            let path = resp.url().path().to_string();
            path.rsplit_once("/tag/")
                .map(|x| x.1.trim_end_matches('/').to_string())
                .filter(|t| !t.is_empty())
                .ok_or("релизов нет")?
        }
    };
    Ok(Release {
        draft: false,
        prerelease: false,
        zipball_url: Some(archive_url(owner, repo, &tag)),
        html_url: Some(format!(
            "https://github.com/{owner}/{repo}/releases/tag/{tag}"
        )),
        tag_name: tag,
        body: None,
        published_at: None,
        assets: Vec::new(),
    })
}

/// Архив релиза и его хеш, если GitHub его отдаёт.
/// Архив релиза для сверки: у Xray в релизе много архивов под разные системы, берём свой.
pub(crate) fn archive_for(id: &str, rel: &Release) -> Result<(String, Option<String>), String> {
    if id == "vless" || id == "proxy" {
        return xray_asset(rel)
            .map(|a| (a.browser_download_url.clone(), a.digest.clone()))
            .ok_or_else(|| "В релизе нет архива Xray-core для этого компьютера.".to_string());
    }
    pick_archive(rel)
}

pub(crate) fn pick_archive(rel: &Release) -> Result<(String, Option<String>), String> {
    match rel
        .assets
        .iter()
        .find(|a| a.name.to_lowercase().ends_with(".zip"))
    {
        Some(a) => Ok((a.browser_download_url.clone(), a.digest.clone())),
        None => Ok((rel.zipball_url.clone().ok_or("В релизе нет архива")?, None)),
    }
}

pub(crate) async fn download_bytes(url: &str, max_bytes: u64) -> Result<Vec<u8>, String> {
    // Сеть может моргнуть на любой загрузке: три попытки с растущей паузой
    let mut last = String::new();
    for attempt in 1..=3u64 {
        let one: Result<Vec<u8>, String> = async {
            let resp = client()?
                .get(url)
                .send()
                .await
                .map_err(|e| format!("Не удалось скачать: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("Скачивание: сервер ответил {}", resp.status()));
            }
            let total = resp.content_length();
            check_content_length(total, max_bytes)?;
            let mut stream = resp.bytes_stream();
            let mut bytes = Vec::new();
            let mut downloaded = 0u64;
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|e| format!("Обрыв загрузки: {e}"))?;
                downloaded = next_download_size(downloaded, chunk.len(), max_bytes)?;
                bytes.extend_from_slice(&chunk);
            }
            if total.is_some_and(|expected| expected != downloaded) {
                return Err("Скачанный файл короче указанного Content-Length.".into());
            }
            Ok(bytes)
        }
        .await;
        match one {
            Ok(b) => return Ok(b),
            Err(e) => last = e,
        }
        if attempt < 3 {
            tokio::time::sleep(std::time::Duration::from_secs(2 * attempt)).await;
        }
    }
    Err(last)
}

fn clean_version(tag: &str) -> String {
    tag.trim_start_matches(['v', 'V']).to_string()
}

/// Берём версию из тега и защищаем путь: имя папки не должно содержать ничего лишнего.
fn safe_dir_name(v: &str) -> Result<String, String> {
    if !v.is_empty()
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        && !v.ends_with('.')
    {
        Ok(v.to_string())
    } else {
        Err(format!("Странная версия в релизе: {v}"))
    }
}

#[derive(Serialize)]
pub struct ZapretVersion {
    version: String,
    prerelease: bool,
    published: Option<String>,
}

// До 1.3.0 у Flowseal ещё не было стратегий general*.bat.
fn zapret_version(rel: &Release) -> Option<String> {
    let version = safe_dir_name(&clean_version(&rel.tag_name)).ok()?;
    let mut parts = version.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    (!rel.draft && (major, minor) >= (1, 3)).then_some(version)
}

// Один список для выбора и установки. Из интерфейса принимаем только номер версии,
// сам тег, адрес архива и хеш берём из одного и того же ответа GitHub.
async fn zapret_catalog() -> Result<Arc<Vec<Release>>, String> {
    static CATALOG: Mutex<Option<(Instant, Arc<Vec<Release>>)>> = Mutex::new(None);
    if let Some((at, releases)) = CATALOG.lock().unwrap().as_ref() {
        if at.elapsed() < RELEASE_CACHE_TTL {
            return Ok(Arc::clone(releases));
        }
    }
    let (owner, repo) = source("discord")?;
    let client = client()?;
    let mut releases = Vec::new();
    for page in 1.. {
        let resp = client
            .get(format!("https://api.github.com/repos/{owner}/{repo}/releases?per_page=100&page={page}"))
            .header("Accept", "application/vnd.github+json")
            .timeout(Duration::from_secs(20))
            .send().await.map_err(|e| format!("Нет связи с GitHub: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Не удалось получить список версий с GitHub ({}). Попробуйте позже.", resp.status()));
        }
        let batch: Vec<Release> = resp.json().await.map_err(|e| format!("Непонятный ответ GitHub: {e}"))?;
        let last = batch.len() < 100;
        for mut rel in batch {
            if zapret_version(&rel).is_some() {
                rel.zipball_url = Some(archive_url(owner, repo, &rel.tag_name));
                releases.push(rel);
            }
        }
        if last { break; }
    }
    if releases.is_empty() {
        return Err("На GitHub не найдено совместимых версий Zapret.".into());
    }
    let releases = Arc::new(releases);
    *CATALOG.lock().unwrap() = Some((Instant::now(), Arc::clone(&releases)));
    Ok(releases)
}

#[tauri::command]
pub async fn zapret_versions() -> Result<Vec<ZapretVersion>, String> {
    Ok(zapret_catalog().await?.iter().map(|rel| ZapretVersion {
        version: clean_version(&rel.tag_name),
        prerelease: rel.prerelease,
        published: rel.published_at.clone(),
    }).collect())
}

fn selected_zapret(releases: &[Release], version: &str) -> Result<Release, String> {
    releases.iter()
        .find(|rel| clean_version(&rel.tag_name) == version)
        .cloned().ok_or_else(|| "Выбранная версия Zapret недоступна на GitHub.".into())
}

async fn install_release(id: &str, version: Option<&str>) -> Result<Release, String> {
    match (id, version) {
        (_, None) => fetch_release(id).await,
        ("discord", Some(v)) => selected_zapret(zapret_catalog().await?.as_slice(), v),
        _ => Err("Выбрать версию можно только для Zapret (Discord).".into()),
    }
}

/// Какие компоненты установлены: id → версия. Запись в state.json без папки игнорируется.
#[tauri::command]
pub async fn installed_components() -> Result<State, String> {
    let root = modules_root()?;
    Ok(read_state(&root)
        .into_iter()
        .filter(|(id, v)| root.join(id).join(v).is_dir())
        .collect())
}

/// Папка, куда Бунт кладёт компоненты. Показывается пользователю в интерфейсе.
#[tauri::command]
pub async fn modules_dir() -> Result<String, String> {
    Ok(modules_root()?.display().to_string())
}

/// Последняя версия компонента на GitHub. Ничего не скачивает.
#[tauri::command]
pub async fn latest_component(id: String) -> Result<Latest, String> {
    let rel = fetch_release(&id).await?;
    let asset = if id == "wg" {
        wg_asset(&rel)
    } else if id == "vless" || id == "proxy" {
        xray_asset(&rel)
    } else {
        rel.assets
            .iter()
            .find(|a| a.name.to_lowercase().ends_with(".zip"))
    };
    Ok(Latest {
        version: clean_version(&rel.tag_name),
        size: asset.and_then(|a| a.size),
    })
}

/// Копируем свои списки в подготовленную версию до остановки и удаления старой.
fn copy_user_lists(previous: &Path, next: &Path) -> io::Result<()> {
    let entries = match fs::read_dir(previous.join("lists")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().ends_with("-user.txt") || name == "ipset-all.txt.backup" {
            fs::create_dir_all(next.join("lists"))?;
            fs::copy(entry.path(), next.join("lists").join(name))?;
        }
    }
    Ok(())
}

/// Скачивает выбранный или последний релиз, проверяет хеш и кладёт в `modules\<id>\<версия>`.
/// `force`: переустановка, даже если эта версия уже стоит. Работающий winws останавливается.
#[tauri::command]
pub async fn install_component(
    app: AppHandle,
    state: tauri::State<'_, crate::zapret::Zapret>,
    id: String,
    force: Option<bool>,
    version: Option<String>,
) -> Result<String, String> {
    let force = force.unwrap_or(false);
    let rel = install_release(&id, version.as_deref()).await?;
    let version = safe_dir_name(&clean_version(&rel.tag_name))?;
    let root = modules_root()?;
    let target = root.join(&id).join(&version);
    // Первая сборка Telegram ставила exe: такая папка без исходников прокси не годится
    let broken = id == "telegram" && target.is_dir() && !target.join("proxy").is_dir();
    if id != "discord" && target.is_dir() && !force && !broken {
        record_installed(&root, &id, &version)?;
        return Ok(version);
    }

    if id == "fptn" {
        return install_fptn(&app, &rel, &version, &root, &target).await;
    }
    if id == "wg" {
        return install_wg(&app, &rel, &version, &root, &target).await;
    }
    if id == "vless" || id == "proxy" {
        return install_xray(&app, &id, &rel, &version, &root, &target).await;
    }
    let (url, digest) = pick_archive(&rel)?;
    let staging = create_staging_dir(&root, &id)?;

    let result: Result<(), String> = async {
        // Первая загрузка с нуля иногда срывается на сети: повторяем с чистой папкой
        let mut root_dir = None;
        let mut last_err = String::new();
        for attempt in 1..=3u64 {
            match download_and_extract(&app, &id, &url, digest.as_deref(), &staging).await {
                Ok(d) => {
                    root_dir = Some(d);
                    break;
                }
                Err(e) => {
                    last_err = e;
                    let _ = fs::remove_dir_all(&staging);
                    let _ = fs::create_dir_all(&staging);
                    if attempt < 3 {
                        tokio::time::sleep(std::time::Duration::from_secs(2 * attempt)).await;
                    }
                }
            }
        }
        let root_dir = root_dir.ok_or(last_err)?;
        if id == "discord" {
            crate::zapret::strategy_names(&root_dir)?;
        }
        if id == "telegram" {
            // Python и библиотеки для запуска прокси без окна
            crate::telegram::ensure_runtime(&app).await?;
            progress(&app, "telegram", 97, 100, "Записываем файлы");
        }
        // Пользовательские списки исключены из манифеста, поэтому его можно посчитать до блокировки.
        let manifest_dir = root_dir.clone();
        let _ = crate::blocking(move || crate::integrity::write_manifest(&manifest_dir)).await;
        let promote = || {
            // Свои списки читаем в критической секции, чтобы не перезаписать изменения параллельной установки
            let previous = read_state(&root).get(&id).map(|v| root.join(&id).join(v));
            if let Some(previous) = previous {
                copy_user_lists(&previous, &root_dir)
                    .map_err(|e| format!("Не удалось сохранить свои списки: {e}"))?;
            }
            if target.is_dir() {
                fs::remove_dir_all(&target)
                    .map_err(|e| format!("Не удалось удалить старые файлы: {e}"))?;
            }
            fs::create_dir_all(target.parent().ok_or("Неверный путь")?)
                .map_err(|e| e.to_string())?;
            fs::rename(&root_dir, &target)
                .map_err(|e| format!("Не удалось переместить файлы: {e}"))?;
            Ok(())
        };
        if id == "telegram" {
            let _operation_guard = crate::telegram::operation_guard().await;
            commit_install(&root, &id, &version, || {
                crate::telegram::stop_locked();
                promote()
            })
        } else {
            let _operation_guard = state.operation_guard().await;
            commit_install(&root, &id, &version, || {
                state.remove_ours_locked();
                promote()
            })
        }
    }
    .await;
    let _ = fs::remove_dir_all(&staging);
    result?;
    Ok(version)
}

/// Стирает папку с повторами: антивирус или только что остановленный драйвер могут держать файл ещё секунду.
fn remove_dir_retry(dir: &Path) -> Result<(), String> {
    let mut last = String::new();
    for i in 0..14 {
        if !dir.exists() {
            return Ok(());
        }
        match fs::remove_dir_all(dir) {
            Ok(()) => return Ok(()),
            Err(e) => last = e.to_string(),
        }
        if i < 13 {
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }
    Err(format!(
        "Не удалось удалить файлы (их держит другая программа?): {last}"
    ))
}

/// Останавливает компонент и удаляет его файлы/state под общей блокировкой promotion.
fn uninstall_component_locked<F>(id: &str, stop: F) -> Result<(), String>
where
    F: FnOnce(),
{
    let _commit_guard = INSTALL_COMMIT_LOCK
        .lock()
        .map_err(|_| "Блокировка установки компонентов повреждена.".to_string())?;
    stop();
    let root = modules_root()?;
    remove_dir_retry(&root.join(id))?;
    let mut st = read_state(&root);
    st.remove(id);
    write_state(&root, &st)
}

/// Удаляет компонент целиком: останавливает запрет и стирает папку с файлами и своими списками.
#[tauri::command]
pub async fn uninstall_component(
    state: tauri::State<'_, crate::zapret::Zapret>,
    id: String,
) -> Result<(), String> {
    source(&id)?;
    match id.as_str() {
        "fptn" => tauri::async_runtime::spawn_blocking(move || {
            let _install_guard = FPTN_INSTALL_LOCK
                .lock()
                .map_err(|_| "Блокировка установки FPTN повреждена.".to_string())?;
            let _operation_guard = crate::fptn::operation_guard()?;
            uninstall_component_locked("fptn", || {
                crate::fptn::shutdown_locked();
                if let Ok(dir) = active_dir("fptn") {
                    run_fptn_uninstaller(&dir);
                }
            })
        })
        .await
        .map_err(|e| e.to_string())?,
        "wg" => tauri::async_runtime::spawn_blocking(|| {
            let _operation_guard = crate::wg::operation_guard()?;
            uninstall_component_locked("wg", crate::wg::stop_all_locked)
        })
        .await
        .map_err(|e| e.to_string())?,
        "vless" => tauri::async_runtime::spawn_blocking(|| {
            let _operation_guard = crate::vless::operation_guard()?;
            uninstall_component_locked("vless", crate::vless::stop_all_locked)
        })
        .await
        .map_err(|e| e.to_string())?,
        "proxy" => tauri::async_runtime::spawn_blocking(|| {
            let _operation_guard = crate::proxy::operation_guard()?;
            uninstall_component_locked("proxy", crate::proxy::stop_all_locked)
        })
        .await
        .map_err(|e| e.to_string())?,
        "telegram" => {
            let _operation_guard = crate::telegram::operation_guard().await;
            uninstall_component_locked("telegram", || {
                crate::telegram::stop_locked();
                crate::telegram::set_enabled(false);
            })
        }
        _ => {
            let _operation_guard = state.operation_guard().await;
            uninstall_component_locked(&id, || {
                state.remove_ours_locked();
                crate::zapret::set_enabled(false);
            })
        }
    }
}

/// Скачивает архив, проверяет хеш и распаковывает во временную папку. Возвращает папку с файлами.
async fn download_and_extract(
    app: &AppHandle,
    id: &str,
    url: &str,
    digest: Option<&str>,
    staging: &Path,
) -> Result<PathBuf, String> {
    let limits = archive_limits(id);
    let resp = client()?
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Не удалось скачать: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Скачивание: GitHub ответил {}", resp.status()));
    }
    let total = resp.content_length();
    check_content_length(total, limits.max_archive_bytes)?;
    let zip_path = staging.join("download.zip");
    let mut file = fs::File::create(&zip_path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut downloaded = 0u64;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("Обрыв загрузки: {e}"))?;
        let next = next_download_size(downloaded, chunk.len(), limits.max_archive_bytes)?;
        hasher.update(&chunk);
        file.write_all(&chunk).map_err(|e| e.to_string())?;
        downloaded = next;
        // У Telegram загрузка файлов это первая пятая часть установки (дальше ставится Python), у FPTN три пятых
        let part = match id {
            "telegram" => Some((20, "Скачиваем файлы прокси")),
            "fptn" => Some((60, "Скачиваем установщик FPTN")),
            _ => None,
        };
        if let Some((share, label)) = part {
            if let Some(t) = total.filter(|t| *t > 0) {
                progress(app, id, downloaded.saturating_mul(share) / t, 100, label);
            }
        } else {
            let _ = app.emit(
                "module-progress",
                Progress {
                    id: id.to_string(),
                    downloaded,
                    total,
                    stage: None,
                },
            );
        }
    }
    drop(file);

    if total.is_some_and(|expected| expected != downloaded) {
        return Err("Скачанный архив короче указанного Content-Length.".into());
    }
    if let Some(expected) = digest.and_then(|d| d.strip_prefix("sha256:")) {
        let actual = hex::encode(hasher.finalize());
        if !actual.eq_ignore_ascii_case(expected) {
            return Err("Хеш скачанного архива не совпал с GitHub. Установка отменена.".into());
        }
    }

    let unpacked = staging.join("unpacked");
    crate::blocking(move || {
        extract_zip(&zip_path, &unpacked, limits)?;
        // Если всё лежит в одной вложенной папке (так делает zipball), поднимаем её содержимое.
        let entries: Vec<_> = fs::read_dir(&unpacked)
            .map_err(|e| e.to_string())?
            .flatten()
            .collect();
        Ok(if entries.len() == 1 && entries[0].path().is_dir() {
            entries[0].path()
        } else {
            unpacked
        })
    })
    .await?
}

pub(crate) fn extract_zip(
    zip_path: &Path,
    out: &Path,
    limits: ArchiveLimits,
) -> Result<(), String> {
    let archive_size = fs::metadata(zip_path).map_err(|e| e.to_string())?.len();
    check_content_length(Some(archive_size), limits.max_archive_bytes)?;
    let mut archive = zip::ZipArchive::new(fs::File::open(zip_path).map_err(|e| e.to_string())?)
        .map_err(|e| format!("Архив повреждён: {e}"))?;
    if archive.len() > limits.max_entries {
        return Err(format!(
            "В архиве слишком много файлов (лимит {}).",
            limits.max_entries
        ));
    }
    fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let mut seen = HashSet::new();
    let mut declared_total = 0u64;
    let mut actual_total = 0u64;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        // enclosed_name отбрасывает пути с «..» и абсолютные пути
        let rel_name = safe_zip_rel_path(entry.name())?;
        let Some(rel) = entry.enclosed_name() else {
            return Err("В архиве небезопасный путь. Установка отменена.".into());
        };
        if rel != rel_name {
            return Err("В архиве неоднозначный путь. Установка отменена.".into());
        }
        if !seen.insert(rel.to_string_lossy().replace('\\', "/").to_lowercase()) {
            return Err("В архиве повторяется путь файла. Установка отменена.".into());
        }
        if let Some(mode) = entry.unix_mode() {
            let kind = mode & 0o170000;
            if kind != 0 && kind != 0o100000 && kind != 0o040000 {
                return Err(
                    "В архиве обнаружена ссылка или специальный файл. Установка отменена.".into(),
                );
            }
        }
        let dest = out.join(rel);
        if entry.is_dir() {
            if entry.size() != 0 {
                return Err("В ZIP-каталоге указан неожиданный размер.".into());
            }
            fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
        } else {
            let expected_size = entry.size();
            if expected_size > limits.max_file_bytes {
                return Err(format!(
                    "Файл в архиве превышает лимит {} МиБ.",
                    limits.max_file_bytes / MIB
                ));
            }
            declared_total = declared_total
                .checked_add(expected_size)
                .ok_or("Переполнение размера распаковки")?;
            if declared_total > limits.max_unpacked_bytes {
                return Err(format!(
                    "Распаковка превысит лимит {} МиБ.",
                    limits.max_unpacked_bytes / MIB
                ));
            }
            if dest.is_dir() {
                return Err("Файл в архиве конфликтует с каталогом. Установка отменена.".into());
            }
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut f = fs::File::create(&dest).map_err(|e| e.to_string())?;
            let mut file_total = 0u64;
            let mut buf = [0u8; 64 * 1024];
            loop {
                let n = entry
                    .read(&mut buf)
                    .map_err(|e| format!("Не удалось распаковать файл: {e}"))?;
                if n == 0 {
                    break;
                }
                file_total = file_total
                    .checked_add(n as u64)
                    .ok_or("Переполнение размера файла")?;
                actual_total = actual_total
                    .checked_add(n as u64)
                    .ok_or("Переполнение размера распаковки")?;
                if file_total > expected_size
                    || file_total > limits.max_file_bytes
                    || actual_total > limits.max_unpacked_bytes
                {
                    return Err("Фактический объём распаковки превысил безопасный лимит.".into());
                }
                f.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            }
            if file_total != expected_size {
                return Err("Размер распакованного файла не совпадает с заголовком ZIP.".into());
            }
        }
    }
    Ok(())
}

fn validate_extracted_tree(root: &Path, limits: ArchiveLimits) -> Result<(), String> {
    let mut stack = vec![root.to_path_buf()];
    let mut entries = 0usize;
    let mut unpacked = 0u64;
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            entries = entries
                .checked_add(1)
                .ok_or("Переполнение количества файлов")?;
            if entries > limits.max_entries {
                return Err(format!(
                    "Распаковано слишком много файлов (лимит {}).",
                    limits.max_entries
                ));
            }
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() {
                let size = entry.metadata().map_err(|e| e.to_string())?.len();
                if size > limits.max_file_bytes {
                    return Err(format!(
                        "Распакованный файл превышает лимит {} МиБ.",
                        limits.max_file_bytes / MIB
                    ));
                }
                unpacked = unpacked
                    .checked_add(size)
                    .ok_or("Переполнение размера распаковки")?;
                if unpacked > limits.max_unpacked_bytes {
                    return Err(format!(
                        "Распаковка превысила лимит {} МиБ.",
                        limits.max_unpacked_bytes / MIB
                    ));
                }
            } else {
                return Err("После распаковки обнаружена ссылка или специальный файл.".into());
            }
        }
    }
    Ok(())
}

/// Папка активной версии компонента (`modules\<id>\<версия>`).
pub fn active_dir(id: &str) -> Result<PathBuf, String> {
    let root = modules_root()?;
    let version = read_state(&root)
        .get(id)
        .cloned()
        .ok_or("Компонент не установлен")?;
    let dir = root.join(id).join(version);
    if dir.is_dir() {
        Ok(dir)
    } else {
        Err("Файлы компонента не найдены. Установите его заново.".into())
    }
}

#[derive(Serialize)]
pub struct Notes {
    version: String,
    body: String,
    url: String,
    published: Option<String>,
}

/// Описание последнего релиза («что нового»): для самого Бунта и для компонентов.
#[tauri::command]
pub async fn release_notes(id: String) -> Result<Notes, String> {
    let (owner, repo) = match id.as_str() {
        "app" => ("belka-developer", "bunt"),
        other => source(other)?,
    };
    let rel = fetch_release_of(owner, repo).await?;
    Ok(Notes {
        version: clean_version(&rel.tag_name),
        body: rel.body.unwrap_or_default(),
        url: rel
            .html_url
            .unwrap_or_else(|| format!("https://github.com/{owner}/{repo}/releases")),
        published: rel.published_at,
    })
}

// ───────── FPTN: официальный установщик Inno Setup ─────────

fn find_installer(dir: &Path) -> Option<PathBuf> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p
                .extension()
                .map(|x| x.eq_ignore_ascii_case("exe"))
                .unwrap_or(false)
            {
                return Some(p);
            }
        }
    }
    None
}

/// Убирает окна и процессы, которые установщик запускает после себя (клиент FPTN с треем).
#[cfg_attr(not(windows), allow(dead_code))]
fn kill_fptn_in(dir: &Path) {
    for name in ["fptn-client", "fptn-client-cli"] {
        for (pid, path) in crate::zapret::list_procs(name) {
            if path
                .to_lowercase()
                .replace('/', "\\")
                .starts_with(&dir.display().to_string().to_lowercase().replace('/', "\\"))
            {
                crate::zapret::kill_pid(pid);
            }
        }
    }
}

fn run_fptn_uninstaller(dir: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let un = dir.join("unins000.exe");
        if un.is_file() {
            let _ = std::process::Command::new(un)
                .args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"])
                .creation_flags(0x0800_0000)
                .status();
        }
    }
    #[cfg(not(windows))]
    let _ = dir;
}

/// FPTN распространяется установщиком. Бунт запускает его тихо сразу в `modules\fptn\<версия>`,
/// без ярлыков, и убирает автозапуск клиента, который установщик пытается открыть.
async fn install_fptn(
    app: &AppHandle,
    rel: &Release,
    version: &str,
    root: &Path,
    target: &Path,
) -> Result<String, String> {
    if !cfg!(windows) {
        return Err("FPTN ставится только в Windows.".into());
    }
    if !crate::settings::is_admin_sync() {
        return Err("Для установки FPTN нужны права администратора.".into());
    }
    let asset = rel
        .assets
        .iter()
        .find(|a| a.name.to_lowercase().starts_with("fptnclientinstaller") && a.name.to_lowercase().ends_with(".zip"))
        .ok_or("В релизе не нашёлся установщик Windows (GitHub мог ограничить запросы, повторите позже).")?;
    let staging = create_staging_dir(root, "fptn")?;

    let result: Result<(), String> = async {
        let unpacked = download_and_extract(
            app,
            "fptn",
            &asset.browser_download_url,
            asset.digest.as_deref(),
            &staging,
        )
        .await?;
        let installer = find_installer(&unpacked).ok_or("В архиве нет установщика .exe")?;
        progress(app, "fptn", 65, 100, "Останавливаем клиент");
        progress(app, "fptn", 70, 100, "Устанавливаем FPTN (около минуты)");
        let install_target = staging.join("installed");
        let target_path = target.to_path_buf();
        let modules_root = root.to_path_buf();
        let installed_version = version.to_string();
        let stg = staging.clone();
        tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
            let _component_guard = FPTN_INSTALL_LOCK
                .lock()
                .map_err(|_| "Блокировка установки FPTN повреждена.".to_string())?;
            let _operation_guard = crate::fptn::operation_guard()?;

            crate::fptn::shutdown_locked();
            fs::create_dir_all(&install_target).map_err(|e| e.to_string())?;

            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                // Установщик каждый раз открывает окно Microsoft C++: закрываем его, а если пакета нет, ставим сами без окон
                let vc = crate::vcredist::watch(stg.clone());
                let status = std::process::Command::new(&installer)
                    .args([
                        "/VERYSILENT",
                        "/SUPPRESSMSGBOXES",
                        "/NORESTART",
                        "/NOICONS",
                        "/SP-",
                    ])
                    .raw_arg(format!("/DIR=\"{}\"", install_target.display()))
                    .creation_flags(0x0800_0000)
                    .status();
                vc.finish();
                let status = status.map_err(|e| format!("Не удалось запустить установщик: {e}"))?;
                // Установщик в конце открывает клиент с треем: закрываем его до освобождения блокировки
                std::thread::sleep(std::time::Duration::from_secs(3));
                kill_fptn_in(&install_target);
                if !status.success() {
                    return Err(format!(
                        "Установщик FPTN завершился с кодом {}",
                        status.code().unwrap_or(-1)
                    ));
                }
            }
            #[cfg(not(windows))]
            let _ = (&installer, &stg);

            if !install_target.join(crate::fptn::CLI).is_file() {
                let _ = fs::remove_dir_all(&install_target);
                return Err("После установки не нашёлся fptn-client-cli.exe".into());
            }
            if let Err(error) = validate_extracted_tree(&install_target, archive_limits("fptn")) {
                let _ = fs::remove_dir_all(&install_target);
                return Err(error);
            }
            let _ = crate::integrity::write_manifest(&install_target);
            promote_directory(
                &modules_root,
                "fptn",
                &installed_version,
                &install_target,
                &target_path,
            )
        })
        .await
        .map_err(|e| e.to_string())??;

        progress(app, "fptn", 95, 100, "Записываем хеши файлов");
        Ok(())
    }
    .await;
    let _ = fs::remove_dir_all(&staging);
    result?;
    Ok(version.to_string())
}

// ───────── WireGuard и AmneziaWG: MSI клиента AmneziaWG ─────────

fn msi_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86" => "x86",
        _ => "amd64",
    }
}

/// MSI клиента для архитектуры этого компьютера (сборки для Windows 7 не берём).
fn wg_asset(rel: &Release) -> Option<&Asset> {
    let prefix = format!("amneziawg-{}-", msi_arch());
    rel.assets.iter().find(|a| {
        let n = a.name.to_lowercase();
        n.starts_with(&prefix) && n.ends_with(".msi") && !n.contains("windows7")
    })
}

/// Скачивает файл целиком с проверкой хеша и показом хода установки (доля `share` процентов).
#[allow(clippy::too_many_arguments)] // Параметры описывают независимые метаданные одной загрузки.
async fn download_file(
    app: &AppHandle,
    id: &str,
    url: &str,
    digest: Option<&str>,
    dest: &Path,
    share: u64,
    label: &str,
    max_bytes: u64,
) -> Result<(), String> {
    let resp = client()?
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Не удалось скачать: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Скачивание: GitHub ответил {}", resp.status()));
    }
    let total = resp.content_length();
    check_content_length(total, max_bytes)?;
    let mut file = fs::File::create(dest).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut downloaded = 0u64;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("Обрыв загрузки: {e}"))?;
        let next = next_download_size(downloaded, chunk.len(), max_bytes)?;
        hasher.update(&chunk);
        file.write_all(&chunk).map_err(|e| e.to_string())?;
        downloaded = next;
        if let Some(t) = total.filter(|t| *t > 0) {
            progress(app, id, downloaded.saturating_mul(share) / t, 100, label);
        }
    }
    drop(file);
    if total.is_some_and(|expected| expected != downloaded) {
        return Err("Скачанный файл короче указанного Content-Length.".into());
    }
    if let Some(expected) = digest.and_then(|d| d.strip_prefix("sha256:")) {
        if !hex::encode(hasher.finalize()).eq_ignore_ascii_case(expected) {
            return Err("Хеш скачанного файла не совпал с GitHub. Установка отменена.".into());
        }
    }
    Ok(())
}

/// Папка, где лежит файл с таким именем (поиск вглубь).
fn find_file_dir(dir: &Path, name: &str) -> Option<PathBuf> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p
                .file_name()
                .map(|n| n.to_string_lossy().eq_ignore_ascii_case(name))
                .unwrap_or(false)
            {
                return Some(d);
            }
        }
    }
    None
}

/// Клиент AmneziaWG приходит как MSI. Бунт не ставит его в систему: msiexec только «распаковывает» пакет
/// (`/a`, административная установка) в папку, а туннели запускаются службами из этих файлов.
async fn install_wg(
    app: &AppHandle,
    rel: &Release,
    version: &str,
    root: &Path,
    target: &Path,
) -> Result<String, String> {
    if !cfg!(windows) {
        return Err("WireGuard и AmneziaWG ставятся только в Windows.".into());
    }
    if !crate::settings::is_admin_sync() {
        return Err("Для установки нужны права администратора.".into());
    }
    let arch = msi_arch();
    let (url, digest) = match wg_asset(rel) {
        Some(a) => (a.browser_download_url.clone(), a.digest.clone()),
        // Лимит API GitHub: список файлов пуст, но имя файла в релизах AmneziaWG предсказуемо
        None if rel.assets.is_empty() => (
            format!("https://github.com/amnezia-vpn/amneziawg-windows-client/releases/download/{}/amneziawg-{arch}-{version}.msi", rel.tag_name),
            None,
        ),
        None => return Err(format!("В релизе нет MSI для архитектуры {arch}.")),
    };
    let staging = create_staging_dir(root, "wg")?;

    let result: Result<(), String> = async {
        let msi = staging.join("amneziawg.msi");
        let limits = archive_limits("wg");
        download_file(
            app,
            "wg",
            &url,
            digest.as_deref(),
            &msi,
            60,
            "Скачиваем клиент AmneziaWG",
            limits.max_archive_bytes,
        )
        .await?;
        progress(app, "wg", 62, 100, "Распаковываем пакет");
        let out_dir = staging.join("msi");
        fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
        let (msi_s, out_s) = (msi.display().to_string(), out_dir.display().to_string());
        tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                let mut child = std::process::Command::new("msiexec")
                    .raw_arg(format!("/a \"{msi_s}\" /qn TARGETDIR=\"{out_s}\""))
                    .creation_flags(0x0800_0000)
                    .spawn()
                    .map_err(|e| format!("Не удалось запустить msiexec: {e}"))?;
                let status = loop {
                    if let Some(status) = child
                        .try_wait()
                        .map_err(|e| format!("Не удалось проверить msiexec: {e}"))?
                    {
                        break status;
                    }
                    if let Err(error) = validate_extracted_tree(Path::new(&out_s), limits) {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(error);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                };
                // 3010: нужна перезагрузка, для распаковки это не важно
                if !status.success() && status.code() != Some(3010) {
                    return Err(format!(
                        "msiexec не смог распаковать пакет (код {}).",
                        status.code().unwrap_or(-1)
                    ));
                }
            }
            #[cfg(not(windows))]
            {
                let _ = (msi_s, out_s, limits);
            }
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())??;
        validate_extracted_tree(&out_dir, limits)?;
        let src =
            find_file_dir(&out_dir, crate::wg::EXE).ok_or("В пакете не нашёлся amneziawg.exe")?;
        let deploy = staging.join("installed");
        fs::create_dir_all(&deploy).map_err(|e| e.to_string())?;
        for e in fs::read_dir(&src).map_err(|e| e.to_string())?.flatten() {
            if e.path().is_file() {
                fs::copy(e.path(), deploy.join(e.file_name()))
                    .map_err(|e| format!("Не удалось скопировать файлы: {e}"))?;
            }
        }
        if !deploy.join(crate::wg::EXE).is_file() {
            return Err("После распаковки не нашёлся amneziawg.exe".into());
        }
        progress(app, "wg", 95, 100, "Записываем хеши файлов");
        let manifest_dir = deploy.clone();
        let _ = crate::blocking(move || crate::integrity::write_manifest(&manifest_dir)).await;
        progress(app, "wg", 97, 100, "Останавливаем туннель");
        let root_path = root.to_path_buf();
        let target_path = target.to_path_buf();
        let installed_version = version.to_string();
        tauri::async_runtime::spawn_blocking(move || {
            let _operation_guard = crate::wg::operation_guard()?;
            crate::wg::stop_all_locked();
            promote_directory(&root_path, "wg", &installed_version, &deploy, &target_path)
        })
        .await
        .map_err(|e| e.to_string())??;
        Ok(())
    }
    .await;
    let _ = fs::remove_dir_all(&staging);
    result?;
    Ok(version.to_string())
}

// ───────── VLESS: ядро Xray-core и wintun.dll ─────────

/// Архив Xray-core для архитектуры этого компьютера.
fn xray_asset(rel: &Release) -> Option<&Asset> {
    let name = xray_zip_name();
    rel.assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(name))
}

fn xray_zip_name() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "Xray-windows-arm64-v8a.zip",
        "x86" => "Xray-windows-32.zip",
        _ => "Xray-windows-64.zip",
    }
}

const WINTUN_URL: &str = "https://www.wintun.net/builds/wintun-0.14.1.zip";

/// Xray-core: один exe плюс базы geoip и geosite. Для режима TUN рядом кладётся подписанный wintun.dll.
async fn install_xray(
    app: &AppHandle,
    id: &str,
    rel: &Release,
    version: &str,
    root: &Path,
    target: &Path,
) -> Result<String, String> {
    if !cfg!(windows) {
        return Err("Ядро Xray ставится только в Windows.".into());
    }
    let (url, digest) = match xray_asset(rel) {
        Some(a) => (a.browser_download_url.clone(), a.digest.clone()),
        None if rel.assets.is_empty() => (
            format!(
                "https://github.com/XTLS/Xray-core/releases/download/{}/{}",
                rel.tag_name,
                xray_zip_name()
            ),
            None,
        ),
        None => return Err("В релизе нет архива Xray-core для этого компьютера.".into()),
    };
    let staging = create_staging_dir(root, id)?;

    let result: Result<(), String> = async {
        let zip = staging.join("xray.zip");
        let mut last = String::new();
        let mut ok = false;
        for attempt in 1..=3u64 {
            match download_file(
                app,
                id,
                &url,
                digest.as_deref(),
                &zip,
                55,
                "Скачиваем ядро Xray-core",
                archive_limits(id).max_archive_bytes,
            )
            .await
            {
                Ok(()) => {
                    ok = true;
                    break;
                }
                Err(e) => {
                    last = e;
                    if attempt < 3 {
                        tokio::time::sleep(std::time::Duration::from_secs(2 * attempt)).await;
                    }
                }
            }
        }
        if !ok {
            return Err(last);
        }
        progress(app, id, 58, 100, "Распаковываем ядро");
        let unpacked = staging.join("xray");
        let limits = archive_limits(id);
        let src = crate::blocking(move || {
            extract_zip(&zip, &unpacked, limits)?;
            find_file_dir(&unpacked, crate::vless::EXE)
                .ok_or_else(|| "В архиве не нашёлся xray.exe".to_string())
        })
        .await??;

        // wintun.dll нужен только для режима TUN: если скачать не вышло, пробуем взять его у клиента AmneziaWG
        progress(app, id, 62, 100, "Скачиваем драйвер wintun");
        let wintun = staging.join("wintun.dll");
        let got = match download_wintun(app, id, &staging).await {
            Ok(p) => {
                let _ = fs::copy(&p, &wintun);
                true
            }
            Err(_) => active_dir("wg")
                .ok()
                .and_then(|d| find_file_dir(&d, "wintun.dll"))
                .map(|d| fs::copy(d.join("wintun.dll"), &wintun).is_ok())
                .unwrap_or(false),
        };
        let deploy = staging.join("installed");
        fs::create_dir_all(&deploy).map_err(|e| e.to_string())?;
        for e in fs::read_dir(&src).map_err(|e| e.to_string())?.flatten() {
            if e.path().is_file() {
                fs::copy(e.path(), deploy.join(e.file_name()))
                    .map_err(|e| format!("Не удалось скопировать файлы: {e}"))?;
            }
        }
        if got {
            let _ = fs::copy(&wintun, deploy.join("wintun.dll"));
        }
        if !deploy.join(crate::vless::EXE).is_file() {
            return Err("После распаковки не нашёлся xray.exe".into());
        }
        progress(app, id, 95, 100, "Записываем хеши файлов");
        let manifest_dir = deploy.clone();
        let _ = crate::blocking(move || crate::integrity::write_manifest(&manifest_dir)).await;
        progress(
            app,
            id,
            97,
            100,
            if id == "proxy" {
                "Останавливаем Proxy"
            } else {
                "Останавливаем VLESS"
            },
        );
        let root_path = root.to_path_buf();
        let target_path = target.to_path_buf();
        let installed_version = version.to_string();
        if id == "proxy" {
            tauri::async_runtime::spawn_blocking(move || {
                let _operation_guard = crate::proxy::operation_guard()?;
                crate::proxy::stop_all_locked();
                promote_directory(
                    &root_path,
                    "proxy",
                    &installed_version,
                    &deploy,
                    &target_path,
                )
            })
            .await
            .map_err(|e| e.to_string())??;
        } else {
            tauri::async_runtime::spawn_blocking(move || {
                let _operation_guard = crate::vless::operation_guard()?;
                crate::vless::stop_all_locked();
                promote_directory(
                    &root_path,
                    "vless",
                    &installed_version,
                    &deploy,
                    &target_path,
                )
            })
            .await
            .map_err(|e| e.to_string())??;
        }
        Ok(())
    }
    .await;
    let _ = fs::remove_dir_all(&staging);
    result?;
    Ok(version.to_string())
}

/// Скачивает wintun с официального сайта и берёт dll под архитектуру. Подпись WireGuard проверяется обязательно.
async fn download_wintun(app: &AppHandle, id: &str, staging: &Path) -> Result<PathBuf, String> {
    let zip = staging.join("wintun.zip");
    let limits = archive_limits("wintun");
    download_file(
        app,
        id,
        WINTUN_URL,
        None,
        &zip,
        15,
        "Скачиваем драйвер wintun",
        limits.max_archive_bytes,
    )
    .await?;
    let out = staging.join("wintun");
    let zip_for_extract = zip.clone();
    let out_for_extract = out.clone();
    crate::blocking(move || extract_zip(&zip_for_extract, &out_for_extract, limits)).await??;
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86" => "x86",
        _ => "amd64",
    };
    let dll = out.join("wintun").join("bin").join(arch).join("wintun.dll");
    if !dll.is_file() {
        return Err("В архиве wintun нет нужной dll".into());
    }
    let d = dll.clone();
    let signed =
        tauri::async_runtime::spawn_blocking(move || crate::vless::signed_by_wireguard(&d))
            .await
            .map_err(|e| e.to_string())?;
    if !signed {
        return Err("Подпись wintun.dll не подтверждена".into());
    }
    Ok(dll)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn test_root(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "bunt-modules-{name}-{}-{}",
            std::process::id(),
            STAGING_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn staging_dirs_are_unique_per_attempt() {
        let root = test_root("staging");
        let _ = fs::remove_dir_all(&root);

        let first = create_staging_dir(&root, "discord").unwrap();
        let second = create_staging_dir(&root, "discord").unwrap();

        assert_ne!(first, second);
        assert!(first.is_dir());
        assert!(second.is_dir());
        assert_eq!(first.parent(), second.parent());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn concurrent_commits_preserve_both_state_entries() {
        let root = Arc::new(test_root("commits"));
        fs::create_dir_all(root.as_ref()).unwrap();

        let workers: Vec<_> = ["discord", "telegram"]
            .into_iter()
            .map(|id| {
                let root = Arc::clone(&root);
                std::thread::spawn(move || {
                    commit_install(&root, id, "1.0.0", || {
                        let target = root.join(id).join("1.0.0");
                        fs::create_dir_all(&target).map_err(|e| e.to_string())?;
                        fs::write(target.join("installed.txt"), id).map_err(|e| e.to_string())
                    })
                    .unwrap();
                })
            })
            .collect();

        for worker in workers {
            worker.join().unwrap();
        }

        let state = read_state(&root);
        assert_eq!(state.get("discord").map(String::as_str), Some("1.0.0"));
        assert_eq!(state.get("telegram").map(String::as_str), Some("1.0.0"));
        fs::remove_dir_all(root.as_ref()).unwrap();
    }

    fn write_test_zip(path: &Path, files: &[(&str, &[u8])]) {
        let mut writer = zip::ZipWriter::new(fs::File::create(path).unwrap());
        for (name, data) in files {
            writer
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }

    fn small_limits(max_unpacked_bytes: u64, max_entries: usize) -> ArchiveLimits {
        ArchiveLimits {
            max_archive_bytes: 1024 * 1024,
            max_unpacked_bytes,
            max_file_bytes: max_unpacked_bytes,
            max_entries,
        }
    }

    #[test]
    fn download_counter_accepts_exact_limit_and_rejects_overflow() {
        assert_eq!(next_download_size(0, 4, 4).unwrap(), 4);
        assert!(next_download_size(4, 1, 4).is_err());
        assert!(next_download_size(u64::MAX, 1, u64::MAX).is_err());
        assert!(check_content_length(Some(5), 4).is_err());
        assert!(check_content_length(None, 4).is_ok());
    }

    #[test]
    fn component_archive_budgets_are_specific() {
        assert!(
            archive_limits("wintun").max_archive_bytes < archive_limits("vless").max_archive_bytes
        );
        assert!(
            archive_limits("telegram-runtime").max_entries < archive_limits("discord").max_entries
        );
        assert!(
            archive_limits("wg").max_archive_bytes > archive_limits("telegram").max_archive_bytes
        );
    }

    #[test]
    fn zip_extractor_enforces_exact_expanded_limit_and_entry_count() {
        let root = test_root("zip-limits");
        fs::create_dir_all(&root).unwrap();
        let zip_path = root.join("bundle.zip");
        write_test_zip(&zip_path, &[("one.bin", b"123"), ("two.bin", b"45")]);

        let mut limits = small_limits(5, 2);
        limits.max_archive_bytes = fs::metadata(&zip_path).unwrap().len();
        let exact = root.join("exact");
        extract_zip(&zip_path, &exact, limits).unwrap();
        assert_eq!(fs::metadata(exact.join("one.bin")).unwrap().len(), 3);
        assert_eq!(fs::metadata(exact.join("two.bin")).unwrap().len(), 2);

        let too_small = root.join("too-small");
        assert!(extract_zip(&zip_path, &too_small, small_limits(4, 2))
            .unwrap_err()
            .contains("превысит лимит"));
        let too_many = root.join("too-many");
        assert!(extract_zip(&zip_path, &too_many, small_limits(5, 1))
            .unwrap_err()
            .contains("слишком много"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn zip_bomb_is_rejected_before_expanding_the_large_member() {
        let root = test_root("zip-bomb");
        fs::create_dir_all(&root).unwrap();
        let zip_path = root.join("bomb.zip");
        let mut writer = zip::ZipWriter::new(fs::File::create(&zip_path).unwrap());
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        writer.start_file("bomb.bin", options).unwrap();
        writer.write_all(&vec![b'x'; 2 * 1024 * 1024]).unwrap();
        writer.finish().unwrap();

        let out = root.join("out");
        assert!(extract_zip(&zip_path, &out, small_limits(1024, 10))
            .unwrap_err()
            .contains("лимит"));
        assert!(!out.join("bomb.bin").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn zip_extractor_rejects_windows_path_tricks_and_duplicate_entries() {
        let root = test_root("zip-paths");
        fs::create_dir_all(&root).unwrap();
        let limits = small_limits(100, 10);
        let traversal = root.join("traversal.zip");
        write_test_zip(&traversal, &[("../outside.txt", b"x")]);
        assert!(extract_zip(&traversal, &root.join("out"), limits).is_err());
        assert!(!root.join("outside.txt").exists());

        let duplicate = root.join("duplicate.zip");
        write_test_zip(&duplicate, &[("File.txt", b"a"), ("file.txt", b"b")]);
        assert!(extract_zip(&duplicate, &root.join("duplicate-out"), limits)
            .unwrap_err()
            .contains("повторяется"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn external_installer_output_is_checked_for_total_size_and_entry_count() {
        let root = test_root("expanded-tree");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("one.bin"), b"123").unwrap();
        fs::write(root.join("two.bin"), b"45").unwrap();
        assert!(validate_extracted_tree(&root, small_limits(4, 10))
            .unwrap_err()
            .contains("превысила лимит"));
        assert!(validate_extracted_tree(&root, small_limits(5, 1))
            .unwrap_err()
            .contains("слишком много"));
        validate_extracted_tree(&root, small_limits(5, 2)).unwrap();
        let _ = fs::remove_dir_all(&root);
    }
    #[test]
    fn zapret_catalog_filters_incompatible_and_unsafe_versions() {
        let rel = |tag: &str, draft: bool| -> Release {
            serde_json::from_value(serde_json::json!({ "tag_name": tag, "draft": draft })).unwrap()
        };
        assert_eq!(zapret_version(&rel("1.3.0", false)).as_deref(), Some("1.3.0"));
        assert_eq!(zapret_version(&rel("v1.9.9d", false)).as_deref(), Some("1.9.9d"));
        assert_eq!(zapret_version(&rel("2.0.0-rc3", false)).as_deref(), Some("2.0.0-rc3"));
        assert!(zapret_version(&rel("2.0.0", true)).is_none());
        for invalid in ["", "latest", "1.2.0", ".", "..", "1.10.4.", "1.10.4/../other", "1.10.4?x"] {
            assert!(zapret_version(&rel(invalid, false)).is_none(), "{invalid}");
        }
    }

    #[test]
    fn selected_zapret_keeps_the_exact_tag_archive_and_digest() {
        let releases: Vec<Release> = serde_json::from_value(serde_json::json!([
            { "tag_name": "2.0.0", "zipball_url": "latest.zip" },
            { "tag_name": "v1.10.4", "assets": [
                { "name": "old.rar", "browser_download_url": "old.rar" },
                { "name": "old.zip", "browser_download_url": "old.zip", "digest": "sha256:abc" }
            ] }
        ])).unwrap();
        let selected = selected_zapret(&releases, "1.10.4").unwrap();
        assert_eq!(selected.tag_name, "v1.10.4");
        assert_eq!(pick_archive(&selected).unwrap(), ("old.zip".into(), Some("sha256:abc".into())));
        assert!(selected_zapret(&releases, "1.10").is_err());
        assert!(selected_zapret(&releases, "../other").is_err());
    }

    #[test]
    fn zapret_switch_copies_custom_lists_only() {
        let dir = std::env::temp_dir().join(format!("bunt-lists-{}", std::process::id()));
        let (old, new) = (dir.join("old"), dir.join("new"));
        fs::create_dir_all(old.join("lists")).unwrap();
        fs::create_dir_all(new.join("lists")).unwrap();
        fs::write(old.join("lists/list-general-user.txt"), "example.org").unwrap();
        fs::write(old.join("lists/ipset-all.txt.backup"), "192.0.2.1").unwrap();
        fs::write(old.join("lists/list-general.txt"), "old").unwrap();
        fs::write(new.join("lists/list-general.txt"), "new").unwrap();
        copy_user_lists(&old, &new).unwrap();
        assert_eq!(fs::read_to_string(new.join("lists/list-general-user.txt")).unwrap(), "example.org");
        assert_eq!(fs::read_to_string(new.join("lists/ipset-all.txt.backup")).unwrap(), "192.0.2.1");
        assert_eq!(fs::read_to_string(new.join("lists/list-general.txt")).unwrap(), "new");
        fs::remove_dir_all(dir).unwrap();
    }
}
