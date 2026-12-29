//! Запуск запрета для Discord и YouTube.
//!
//! Каждая стратегия Flowseal это bat-файл с одной командой запуска `winws.exe`.
//! Бунт читает этот файл из установленной версии, подставляет пути и запускает
//! `winws.exe` сам, без cmd и без окна. Поэтому работают все стратегии, в том числе
//! новые, а отдельной конвертации в другой формат не нужно.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::Duration,
};
use tauri::Emitter;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Default)]
pub struct Zapret(Mutex<Option<Child>>, tokio::sync::Mutex<()>);

impl Zapret {
    pub(crate) async fn operation_guard(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.1.lock().await
    }

    fn operation_guard_blocking(&self) -> tokio::sync::MutexGuard<'_, ()> {
        loop {
            if let Ok(guard) = self.1.try_lock() {
                return guard;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Останавливает запущенный запрет. Вызывается и при выходе из приложения.
    pub fn stop(&self) {
        let _operation_guard = self.operation_guard_blocking();
        self.stop_locked();
    }

    pub(crate) fn stop_locked(&self) {
        if let Some(mut child) = self.0.lock().unwrap().take() {
            crate::process_tree::terminate(&mut child);
        }
        // winws, оставшийся от прошлого запуска Бунта (например, при обновлении)
        for pid in our_pids() {
            kill_pid(pid);
        }
    }

    pub(crate) fn remove_ours_locked(&self) {
        self.stop_locked();
        if service_exists("zapret")
            && service_binary("zapret")
                .map(|p| is_ours(&p))
                .unwrap_or(false)
        {
            stop_service("zapret");
            let _ = sc(&["delete", "zapret"]);
        }
        for _ in 0..10 {
            let pids = our_pids();
            if pids.is_empty() {
                break;
            }
            for pid in pids {
                kill_pid(pid);
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        for name in ["WinDivert", "WinDivert14"] {
            if service_exists(name) && service_binary(name).map(|p| is_ours(&p)).unwrap_or(false) {
                stop_service(name);
                let _ = sc(&["delete", name]);
            }
        }
    }

    pub fn shutdown(&self) {
        CANCEL.store(true, Ordering::SeqCst);
        let _operation_guard = self.operation_guard_blocking();
        self.stop_locked();
    }
}

/// Путь к файлу службы из `sc qc`: без кавычек и префикса `\??\`, который есть у драйверов.
pub(crate) fn service_binary(name: &str) -> Option<String> {
    // `sc qc` без прав администратора отвечает «доступ запрещён», а ImagePath в реестре читается всегда
    if let Some(p) = sc(&["qc", name]).and_then(|t| parse_binary_path(&t)) {
        return Some(p);
    }
    service_image_path(name)
}

/// Путь к файлу службы из реестра (`ImagePath`).
fn service_image_path(name: &str) -> Option<String> {
    #[cfg(windows)]
    {
        let key = format!(r"HKLM\SYSTEM\CurrentControlSet\Services\{name}");
        let t = crate::settings::run_hidden("reg", &["query", &key, "/v", "ImagePath"])?;
        let v = crate::integrity::reg_value(&t)?;
        Some(crate::integrity::image_path(&v)).filter(|p| !p.is_empty())
    }
    #[cfg(not(windows))]
    {
        let _ = name;
        None
    }
}

pub(crate) fn parse_binary_path(text: &str) -> Option<String> {
    let line = text.lines().find(|l| l.contains("BINARY_PATH_NAME"))?;
    let v = line.split_once(':')?.1.trim();
    let v = v.trim_start_matches('"');
    let v = v.trim_start_matches("\\??\\");
    // у служб после пути идут аргументы: берём путь до .exe или .sys
    let low = v.to_lowercase();
    let end = [".exe", ".sys"]
        .iter()
        .filter_map(|e| low.find(e).map(|i| i + e.len()))
        .min()
        .unwrap_or(v.len());
    Some(v[..end].to_string())
}

/// Останавливает службу и ждёт, пока она остановится (до пяти секунд).
fn stop_service(name: &str) {
    let _ = sc(&["stop", name]);
    for _ in 0..10 {
        match sc(&["query", name]) {
            Some(s) if !s.contains("STOPPED") => std::thread::sleep(Duration::from_millis(500)),
            _ => break,
        }
    }
}

/// Значения переменных, которые стратегия Flowseal берёт из service.bat.
pub struct BatVars<'a> {
    pub bin: &'a str,
    pub lists: &'a str,
    pub lua: &'a str,
    pub game: &'a str,
    pub game_tcp: &'a str,
    pub game_udp: &'a str,
    pub ws_options: &'a str,
    pub ws_profile: &'a str,
}

/// Результат разбора bat-файла: какую программу запускать (winws.exe или winws2.exe) и с какими аргументами.
pub struct Parsed {
    pub exe: String,
    pub args: Vec<String>,
}

/// Разбирает bat-файл стратегии в имя программы и список аргументов. Понимает winws2.exe (Lua-стратегии) и старый winws.exe.
pub fn parse_bat(text: &str, v: &BatVars) -> Result<Parsed, String> {
    let text = text.trim_start_matches('\u{feff}');
    let mut collected = String::new();
    let mut exe = "";
    for line in text.lines() {
        let line = line.trim_end();
        if exe.is_empty() {
            let lower = line.to_lowercase();
            let found = ["winws2.exe", "winws.exe"]
                .into_iter()
                .find_map(|e| lower.find(e).map(|pos| (e, pos)));
            let Some((e, pos)) = found else { continue };
            exe = e;
            collected.push_str(&line[pos + e.len()..]);
        } else {
            // пустые строки между частями команды cmd пропускает, как и service.bat у Flowseal
            if line.trim().is_empty() {
                continue;
            }
            collected.push(' ');
            collected.push_str(line);
        }
        if collected.ends_with('^') {
            collected.pop();
        } else {
            break;
        }
    }
    if exe.is_empty() {
        return Err("В файле стратегии нет запуска winws.exe или winws2.exe".into());
    }

    let mut s = collected.trim_start_matches('"').to_string();
    let vars = [
        ("%BIN%", v.bin),
        ("%LISTS%", v.lists),
        ("%LUA%", v.lua),
        ("%GameFilterTCP%", v.game_tcp),
        ("%GameFilterUDP%", v.game_udp),
        ("%GameFilter%", v.game),
        ("%YoutubeWSOptions%", v.ws_options),
        ("%YoutubeWSProfile%", v.ws_profile),
    ];
    for (name, value) in vars {
        s = replace_ci(&s, name, value);
    }
    if s.contains('%') {
        return Err("В стратегии осталась неизвестная переменная. Обновите Бунт.".into());
    }
    Ok(Parsed {
        exe: exe.to_string(),
        args: split_args(&s),
    })
}

/// Допустимый режим YouTube WS из текста: неизвестное значение выключает режим.
fn clean_ws_mode(v: &str) -> String {
    match v.trim().to_lowercase().as_str() {
        m @ ("ws-fake" | "ws-disorder" | "ws-disorder2") => m.to_string(),
        _ => "disabled".into(),
    }
}

/// Режим из `utils/youtube_ws.enabled` (так же, как в service.bat): по умолчанию ws-disorder.
fn youtube_ws_mode_file(dir: &Path) -> String {
    let Ok(text) = fs::read_to_string(dir.join("utils").join("youtube_ws.enabled")) else {
        return "ws-disorder".into();
    };
    clean_ws_mode(
        text.lines()
            .find_map(|l| l.trim().strip_prefix("mode="))
            .unwrap_or(""),
    )
}

/// Режим YouTube WS: выбранный в Бунте, иначе из файла Flowseal, иначе ws-disorder.
pub(crate) fn youtube_ws_mode(dir: Option<&Path>) -> String {
    if let Some(m) = crate::zapret_tools::meta()
        .get("youtube_ws")
        .and_then(|v| v.as_str())
    {
        return clean_ws_mode(m);
    }
    dir.map(youtube_ws_mode_file)
        .unwrap_or_else(|| "ws-disorder".into())
}

/// Значения `%YoutubeWSOptions%` и `%YoutubeWSProfile%` для выбранного режима. `lua`: папка со скриптами, с `\` на конце.
pub fn youtube_ws(mode: &str, lua: &str) -> (String, String) {
    let (actions, extra) = match mode {
        "ws-fake" => ("--lua-desync=fake:blob=gz:tcp_seq=-10000:tcp_ack=-66000:ip_id=zero:repeats=5 --lua-desync=multidisorder:pos=1,midsld:ip_id=zero", "--blob=gz:0x00000000"),
        "ws-disorder" => ("--lua-desync=multidisorder:pos=1,midsld-1:ip_id=zero", ""),
        "ws-disorder2" => ("--lua-desync=multidisorder:pos=1,sld+2,midsld+2,endhost-3:ip_id=zero", ""),
        _ => return (String::new(), String::new()),
    };
    let mut options = format!("--wf-tcp-empty=1 --ipcache-hostname=1 --lua-init=@\"{lua}wssize-compensate.lua\" --lua-init=@\"{lua}wssize-retry.lua\"");
    if !extra.is_empty() {
        options.push(' ');
        options.push_str(extra);
    }
    let profile = format!("--name=GooglevideoWS --filter-tcp=443 --hostlist-domains=googlevideo.com --payload=all --in-range=-s1 --lua-desync=wssize_first_retry --lua-desync=wssize_compensate --in-range=x --lua-desync=wssize:wsize=1:scale=1 --payload=tls_client_hello {actions} --new");
    (options, profile)
}

/// Разбирает стратегию из папки компонента со всеми путями и режимом YouTube WS.
pub(crate) fn parse_strategy(
    dir: &Path,
    bat: &str,
    tcp: &str,
    udp: &str,
    game_filter: &str,
) -> Result<Parsed, String> {
    let bin = format!("{}\\", dir.join("bin").display());
    let lists = format!("{}\\", dir.join("lists").display());
    let lua = format!("{}\\", dir.join("lua").display());
    let (ws_options, ws_profile) = youtube_ws(&youtube_ws_mode(Some(dir)), &lua);
    let mut parsed = parse_bat(
        bat,
        &BatVars {
            bin: &bin,
            lists: &lists,
            lua: &lua,
            game: game_filter,
            game_tcp: tcp,
            game_udp: udp,
            ws_options: &ws_options,
            ws_profile: &ws_profile,
        },
    )?;
    // В ранних релизах пути к спискам относительны корню релиза. Бунт запускает
    // процесс из bin, а у службы Windows рабочая папка может быть совсем другой.
    for arg in &mut parsed.args {
        if let Some((key, file)) = arg.split_once('=') {
            if matches!(key, "--hostlist" | "--hostlist-exclude" | "--ipset" | "--ipset-exclude")
                && !file.contains(['/', '\\', ':']) && dir.join(file).is_file()
            {
                *arg = format!("{key}={}", dir.join(file).display());
            }
        }
    }
    Ok(parsed)
}

fn replace_ci(s: &str, from: &str, to: &str) -> String {
    let (ls, lf) = (s.to_lowercase(), from.to_lowercase());
    // Нижний регистр может менять длину только у редких символов; в bat-файлах их нет.
    if ls.len() != s.len() {
        return s.replace(from, to);
    }
    let mut out = String::new();
    let mut i = 0;
    while let Some(pos) = ls[i..].find(&lf) {
        out.push_str(&s[i..i + pos]);
        out.push_str(to);
        i += pos + from.len();
    }
    out.push_str(&s[i..]);
    out
}

/// Делит строку по пробелам, как cmd: кавычки группируют и убираются.
fn split_args(s: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut has = false;
    for c in s.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                has = true;
            }
            c if c.is_whitespace() && !quoted => {
                if has {
                    args.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        args.push(cur);
    }
    args
}

pub(crate) fn write_if_missing(path: &Path, text: &str) {
    if !path.exists() {
        let _ = fs::write(path, text);
    }
}

pub(crate) fn prepare_lists(dir: &Path, ipset: &str) -> Result<(), String> {
    let lists = dir.join("lists");
    fs::create_dir_all(&lists).map_err(|e| e.to_string())?;
    write_if_missing(&lists.join("ipset-exclude-user.txt"), "203.0.113.113/32\n");
    write_if_missing(
        &lists.join("list-general-user.txt"),
        "# Never leave this file empty\ndomain.example.abc\n",
    );
    write_if_missing(&lists.join("list-exclude-user.txt"), "domain.example.abc\n");
    let target = lists.join("ipset-all.txt");
    match ipset {
        "any" => fs::write(&target, "").map_err(|e| e.to_string())?,
        "loaded" => {
            let backup = lists.join("ipset-all.txt.backup");
            if backup.exists() {
                fs::copy(&backup, &target).map_err(|e| e.to_string())?;
            }
        }
        _ => fs::write(&target, "203.0.113.113/32\n").map_err(|e| e.to_string())?,
    }
    Ok(())
}

/// Все запущенные winws.exe и winws2.exe: (PID, путь к файлу).
fn list_winws() -> Vec<(u32, String)> {
    list_procs("winws,winws2")
}

/// Запущенные процессы с этим именем (без .exe): (PID, путь к файлу).
pub(crate) fn list_procs(name: &str) -> Vec<(u32, String)> {
    crate::procs::list(name)
}

fn norm(p: &str) -> String {
    let p = p.trim().trim_matches('"').replace('/', "\\");
    p.trim_start_matches("\\\\?\\")
        .trim_start_matches("\\??\\")
        .to_lowercase()
}

/// Лежит ли файл внутри папки: сравнение по целым именам папок («modules» не совпадёт с «modules2»).
pub(crate) fn is_under(path: &str, root: &str) -> bool {
    let (p, r) = (norm(path), norm(root));
    let r = r.trim_end_matches('\\');
    !r.is_empty() && p.len() > r.len() && p.starts_with(r) && p.as_bytes()[r.len()] == b'\\'
}

/// Запущен ли этот файл из папки modules Бунта.
pub(crate) fn is_ours(path: &str) -> bool {
    match crate::modules::modules_root() {
        Ok(root) => is_under(path, &root.display().to_string()),
        Err(_) => false,
    }
}

/// Точно не из Бунта. Пустой путь значит «Windows не отдала путь процесса» (так бывает без прав администратора),
/// такой процесс чужим не считаем, иначе собственный запрет Бунта выглядит посторонним.
pub(crate) fn is_foreign(path: &str) -> bool {
    !path.trim().is_empty() && !is_ours(path)
}

/// PID процессов winws.exe из нашей папки (чужие, например от службы Flowseal, не трогаем).
pub(crate) fn our_pids() -> Vec<u32> {
    list_winws()
        .into_iter()
        .filter(|(_, p)| is_ours(p))
        .map(|(id, _)| id)
        .collect()
}

#[cfg(windows)]
pub(crate) fn sc(args: &[&str]) -> Option<String> {
    Command::new("sc")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
}
#[cfg(not(windows))]
pub(crate) fn sc(_args: &[&str]) -> Option<String> {
    None
}

pub(crate) fn service_exists(name: &str) -> bool {
    sc(&["query", name]).is_some()
}

/// Служба zapret, поставленная Бунтом из своей папки.
pub(crate) fn our_service() -> bool {
    service_exists("zapret")
        && service_binary("zapret")
            .map(|p| is_ours(&p))
            .unwrap_or(false)
}

/// Служба zapret, которую поставили не из Бунта (например, service.bat из Flowseal).
pub(crate) fn foreign_service() -> bool {
    service_exists("zapret") && !our_service()
}

/// Что подставить в `%GameFilterTCP%` и `%GameFilterUDP%`: порт 12 означает «не трогать».
pub(crate) fn game_ports(game: &str, p: &Ports) -> (String, String) {
    match game {
        "all" => (p.tcp.clone(), p.udp.clone()),
        "tcp" => (p.tcp.clone(), "12".into()),
        "udp" => ("12".into(), p.udp.clone()),
        _ => ("12".into(), "12".into()),
    }
}

/// Значение `%GameFilter%` из service.bat: диапазон TCP (режимы all и tcp), UDP (режим udp) или заглушка 12.
pub(crate) fn game_filter_value(game: &str, p: &Ports) -> String {
    match game {
        "all" | "tcp" => p.tcp.clone(),
        "udp" => p.udp.clone(),
        _ => "12".into(),
    }
}

/// Порты для Game Filter: числа и диапазоны через запятую, например `1024-65535` или `3478,50000-50100`.
pub fn valid_ports(s: &str) -> bool {
    let s = s.trim();
    if s.is_empty() || s.len() > 120 {
        return false;
    }
    s.split(',').all(|part| {
        let port = |x: &str| {
            x.parse::<u32>()
                .map(|n| (1..=65535).contains(&n))
                .unwrap_or(false)
        };
        match part.split_once('-') {
            Some((a, b)) => {
                port(a) && port(b) && a.parse::<u32>().unwrap() <= b.parse::<u32>().unwrap()
            }
            None => port(part),
        }
    })
}

pub(crate) fn kill_pid(pid: u32) {
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    #[cfg(not(windows))]
    let _ = pid;
}

pub(crate) fn foreign_winws() -> Vec<String> {
    list_winws()
        .into_iter()
        .filter(|(_, p)| is_foreign(p))
        .map(|(_, p)| p)
        .collect()
}

fn tail(path: &Path) -> String {
    let text = fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().rev().take(4).collect();
    lines.into_iter().rev().collect::<Vec<_>>().join(" | ")
}

/// Проверяем и распакованный архив до замены, и уже установленную версию.
pub(crate) fn strategy_names(dir: &Path) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
        let Ok(name) = entry.file_name().into_string() else { continue };
        if !name.starts_with("general") || !name.to_lowercase().ends_with(".bat") || name.contains("..") {
            continue;
        }
        let Ok(bat) = fs::read_to_string(entry.path()) else { continue };
        let Ok(parsed) = parse_strategy(dir, &bat, "12", "12", "12") else { continue };
        if dir.join("bin").join(parsed.exe).is_file() {
            names.push(name[..name.len() - 4].to_string());
        }
    }
    if names.is_empty() {
        return Err("Не найдено совместимых стратегий general*.bat и файлов winws.exe или winws2.exe. Проверьте версию Zapret и карантин антивируса.".into());
    }
    names.sort();
    Ok(names)
}

#[tauri::command]
pub async fn zapret_strategies() -> Result<Vec<String>, String> {
    strategy_names(&crate::modules::active_dir("discord")?)
}

/// Запускает winws со стратегией. `game`: disabled | all | tcp | udp. `ipset`: none | loaded | any.
#[tauri::command]
pub async fn zapret_start(
    state: tauri::State<'_, Zapret>,
    strategy: String,
    game: String,
    ipset: String,
    game_tcp: Option<String>,
    game_udp: Option<String>,
) -> Result<(), String> {
    let ports = Ports::new(game_tcp, game_udp);
    let _operation_guard = state.operation_guard().await;
    start_inner_locked(&state, &strategy, &game, &ipset, &ports).await
}

/// Порты Game Filter: отдельно TCP и UDP.
#[derive(Clone)]
pub struct Ports {
    tcp: String,
    udp: String,
}

impl Ports {
    pub fn new(tcp: Option<String>, udp: Option<String>) -> Self {
        let ok = |v: Option<String>| {
            v.map(|x| x.trim().to_string())
                .filter(|x| valid_ports(x))
                .unwrap_or_else(|| "1024-65535".into())
        };
        Ports {
            tcp: ok(tcp),
            udp: ok(udp),
        }
    }
}

async fn start_inner_locked(
    state: &Zapret,
    strategy: &str,
    game: &str,
    ipset: &str,
    ports: &Ports,
) -> Result<(), String> {
    if strategy.contains(['/', '\\']) || strategy.contains("..") || !strategy.starts_with("general")
    {
        return Err("Неверное имя стратегии".into());
    }
    if !crate::settings::is_admin_sync() {
        return Err(
            "Нужны права администратора. Нажмите «Дать права» в верхней части окна Бунта.".into(),
        );
    }
    if our_service() {
        // Служба сама держит winws. Выключенную можно запустить, а стратегию службы меняют переустановкой.
        if !our_pids().is_empty() {
            return Err("Запрет работает как служба Windows. Чтобы сменить стратегию или настройки, нажмите «Переустановить» в блоке «Служба Windows».".into());
        }
        let _ = sc(&["start", "zapret"]);
        tokio::time::sleep(Duration::from_millis(1500)).await;
        return if our_pids().is_empty() {
            Err("Служба zapret не запустилась".into())
        } else {
            Ok(())
        };
    }
    state.stop_locked();
    if !foreign_winws().is_empty() || foreign_service() {
        return Err("Запрет уже запущен не из Бунта (служба zapret или другой winws.exe). Остановите его, и Бунт сможет запустить свой.".into());
    }

    let dir: PathBuf = crate::modules::active_dir("discord")?;
    let bat = fs::read_to_string(dir.join(format!("{strategy}.bat")))
        .map_err(|_| format!("Не найден файл стратегии {strategy}.bat"))?;
    prepare_lists(&dir, ipset)?;
    crate::zapret_tools::apply_saved_fakes(&dir);

    let (tcp, udp) = game_ports(game, ports);
    let parsed = parse_strategy(&dir, &bat, &tcp, &udp, &game_filter_value(game, ports))?;
    let (exe_name, args) = (parsed.exe, parsed.args);

    let log_path = dir.join("winws.log");
    let log = fs::File::create(&log_path).map_err(|e| e.to_string())?;
    let log2 = log.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(dir.join("bin").join(&exe_name));
    cmd.args(&args)
        .current_dir(dir.join("bin"))
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log2));
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Не удалось запустить {exe_name}: {e}"))?;

    // Если winws сразу завершился, это ошибка (нет прав, антивирус, неверные параметры).
    tokio::time::sleep(Duration::from_millis(1200)).await;
    if let Ok(Some(status)) = child.try_wait() {
        let info = tail(&log_path);
        return Err(format!("{exe_name} сразу завершился ({status}). {info}"));
    }
    *state.0.lock().unwrap() = Some(child);
    if let Ok(root) = crate::modules::modules_root() {
        let mut last: serde_json::Value = fs::read_to_string(root.join("zapret.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        last["strategy"] = strategy.into();
        last["game"] = game.into();
        last["ipset"] = ipset.into();
        last["game_tcp"] = ports.tcp.clone().into();
        last["game_udp"] = ports.udp.clone().into();
        last["enabled"] = true.into();
        let _ = crate::atomic_file::write_json(&root.join("zapret.json"), &last);
    }
    Ok(())
}

/// Запоминает, включил ли пользователь запрет: при следующем запуске Бунта он поднимется сам.
pub(crate) fn set_enabled(on: bool) {
    let Ok(root) = crate::modules::modules_root() else {
        return;
    };
    let path = root.join("zapret.json");
    let mut v: serde_json::Value = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    v["enabled"] = serde_json::Value::Bool(on);
    let _ = crate::atomic_file::write_json(&path, &v);
}

/// Останавливает запрет.
#[tauri::command]
pub async fn zapret_stop(state: tauri::State<'_, Zapret>) -> Result<(), String> {
    let _operation_guard = state.operation_guard().await;
    if our_service() {
        // Службу не удаляем: она снова запустится вместе с Windows
        let _ = sc(&["stop", "zapret"]);
        for _ in 0..10 {
            if our_pids().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }
    state.stop_locked();
    set_enabled(false);
    Ok(())
}

#[derive(serde::Serialize)]
pub struct Status {
    running: bool,
    /// Пользователь оставил запрет включённым при последнем выходе
    enabled: bool,
    strategy: Option<String>,
    game: Option<String>,
    ipset: Option<String>,
    game_tcp: Option<String>,
    game_udp: Option<String>,
    /// Запрет установлен службой Windows из папки Бунта
    service: bool,
}

/// Работает ли winws из папки Бунта и с какими настройками он был запущен.
/// Нужно при старте: после обновления Бунта запрет продолжает работать, и интерфейс должен это показать.
#[tauri::command]
pub async fn zapret_status(state: tauri::State<'_, Zapret>) -> Result<Status, String> {
    let own = {
        let mut guard = state.0.lock().unwrap();
        match guard.as_mut() {
            Some(c) => matches!(c.try_wait(), Ok(None)),
            None => false,
        }
    };
    let (found, service) = crate::blocking(|| (!our_pids().is_empty(), our_service())).await?;
    let running = own || found;
    let last: serde_json::Value = crate::modules::modules_root()
        .ok()
        .and_then(|r| fs::read_to_string(r.join("zapret.json")).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let get = |k: &str| last.get(k).and_then(|v| v.as_str()).map(String::from);
    Ok(Status {
        running,
        enabled: last
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        strategy: get("strategy"),
        game: get("game"),
        ipset: get("ipset"),
        game_tcp: get("game_tcp"),
        game_udp: get("game_udp"),
        service,
    })
}

#[derive(serde::Serialize)]
pub struct Foreign {
    /// Установлена служба zapret (Flowseal)
    service: bool,
    /// Пути к чужим winws.exe
    procs: Vec<String>,
}

/// Запущен ли запрет не из Бунта: служба zapret или winws.exe из другой папки.
#[tauri::command]
pub async fn zapret_foreign() -> Result<Foreign, String> {
    crate::blocking(|| Foreign {
        service: foreign_service(),
        procs: foreign_winws(),
    })
    .await
}

/// Останавливает чужой запрет: службу zapret (с удалением, чтобы не вернулась после перезагрузки),
/// чужие winws.exe и остатки драйвера WinDivert. Файлы Flowseal на диске не трогает.
#[tauri::command]
pub async fn zapret_take_over(state: tauri::State<'_, Zapret>) -> Result<(), String> {
    state.stop();
    if foreign_service() {
        let _ = sc(&["stop", "zapret"]);
        for _ in 0..10 {
            match sc(&["query", "zapret"]) {
                Some(s) if !s.contains("STOPPED") => std::thread::sleep(Duration::from_millis(500)),
                _ => break,
            }
        }
        let _ = sc(&["delete", "zapret"]);
    }
    for (pid, path) in list_winws() {
        if is_foreign(&path) {
            kill_pid(pid);
        }
    }
    std::thread::sleep(Duration::from_millis(600));
    if !foreign_winws().is_empty() {
        return Err("Не удалось остановить чужой winws.exe. Закройте его вручную.".into());
    }
    for name in ["WinDivert", "WinDivert14"] {
        if service_exists(name) {
            let _ = sc(&["stop", name]);
            let _ = sc(&["delete", name]);
        }
    }
    Ok(())
}

// ───────────────────────── Проверка стратегий и сервисов ─────────────────────────

/// Что проверяем: (id, название, хост). Достаточно получить любой HTTPS-ответ: если DPI режет соединение,
/// рукопожатие TLS не завершится и запрос упадёт по таймауту или сбросу.
const TARGETS: [(&str, &str, &str); 6] = [
    ("discord", "Discord", "discord.com"),
    ("gateway", "Discord: чат и голос", "gateway.discord.gg"),
    ("cdn", "Discord: картинки", "cdn.discordapp.com"),
    ("youtube", "YouTube", "www.youtube.com"),
    ("ytimg", "YouTube: превью", "i.ytimg.com"),
    ("video", "YouTube: видео", "redirector.googlevideo.com"),
];

static BUSY: AtomicBool = AtomicBool::new(false);
static CANCEL: AtomicBool = AtomicBool::new(false);

#[derive(serde::Serialize, Clone, Debug, PartialEq)]
pub struct Check {
    id: String,
    label: String,
    host: String,
    ok: bool,
    ms: Option<u64>,
}

async fn probe_one(client: &reqwest::Client, id: String, label: String, host: String) -> Check {
    let t = std::time::Instant::now();
    let ok = client.get(format!("https://{host}/")).send().await.is_ok();
    let ms = t.elapsed().as_millis() as u64;
    Check {
        id,
        label,
        host,
        ok,
        ms: if ok { Some(ms) } else { None },
    }
}

/// Все адреса для проверки: встроенные и добавленные пользователем.
fn all_targets() -> Vec<(String, String, String)> {
    let mut v: Vec<(String, String, String)> = TARGETS
        .iter()
        .map(|&(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
        .collect();
    for h in crate::zapret_tools::custom_targets() {
        v.push((format!("custom:{h}"), h.clone(), h));
    }
    v
}

/// Проверяет все сервисы одновременно. Системный прокси не используем: проверяем сам канал.
async fn probe_all() -> Result<Vec<Check>, String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(6))
        .redirect(reqwest::redirect::Policy::none())
        .pool_max_idle_per_host(0)
        .build()
        .map_err(|e| e.to_string())?;
    Ok(futures_util::future::join_all(
        all_targets()
            .into_iter()
            .map(|(id, label, host)| probe_one(&client, id, label, host)),
    )
    .await)
}

fn failed_checks() -> Vec<Check> {
    all_targets()
        .into_iter()
        .map(|(id, label, host)| Check {
            id,
            label,
            host,
            ok: false,
            ms: None,
        })
        .collect()
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn results_path() -> Result<PathBuf, String> {
    Ok(crate::modules::modules_root()?.join("zapret-test.json"))
}

fn component_version() -> String {
    crate::modules::active_dir("discord")
        .ok()
        .and_then(|d| d.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_default()
}

/// Добавляет результат стратегии в сохранённые. Если версия компонента сменилась, старые результаты неактуальны.
fn merge_store(
    old: serde_json::Value,
    version: &str,
    at: u64,
    name: &str,
    checks: &[Check],
    error: Option<&str>,
) -> serde_json::Value {
    let mut results = if old.get("version").and_then(|v| v.as_str()) == Some(version) {
        old.get("results")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}))
    } else {
        serde_json::json!({})
    };
    results[name] = serde_json::json!({ "at": at, "checks": checks, "error": error });
    serde_json::json!({ "version": version, "results": results })
}

fn save_result(name: &str, checks: &[Check], error: Option<&str>) {
    let Ok(path) = results_path() else { return };
    let old = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let v = merge_store(old, &component_version(), now_secs(), name, checks, error);
    let _ = crate::atomic_file::write_json(&path, &v);
}

/// Сохранённые результаты проверки для установленной версии (пусто, если версия другая).
#[tauri::command]
pub async fn zapret_results() -> serde_json::Value {
    let v: serde_json::Value = results_path()
        .ok()
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if v.get("version").and_then(|x| x.as_str()) == Some(component_version().as_str()) {
        v
    } else {
        serde_json::json!({ "version": component_version(), "results": {} })
    }
}

#[derive(serde::Serialize)]
pub struct Probe {
    /// Какая стратегия сейчас работает; пусто, если запрет выключен
    strategy: Option<String>,
    checks: Vec<Check>,
    at: u64,
}

/// Быстрая проверка доступности сервисов через текущий канал. Если запрет работает, результат
/// запоминается за его стратегией.
#[tauri::command]
pub async fn zapret_probe(state: tauri::State<'_, Zapret>) -> Result<Probe, String> {
    if BUSY.load(Ordering::SeqCst) {
        return Err("Сейчас идёт проверка стратегий".into());
    }
    let own = {
        let mut g = state.0.lock().unwrap();
        g.as_mut()
            .map(|c| matches!(c.try_wait(), Ok(None)))
            .unwrap_or(false)
    };
    let running = own || !our_pids().is_empty();
    let strategy = if running {
        results_last().and_then(|l| l.get("strategy").and_then(|v| v.as_str()).map(String::from))
    } else {
        None
    };
    let checks = probe_all().await?;
    if let Some(name) = &strategy {
        save_result(name, &checks, None);
    }
    Ok(Probe {
        strategy,
        checks,
        at: now_secs(),
    })
}

fn results_last() -> Option<serde_json::Value> {
    let root = crate::modules::modules_root().ok()?;
    serde_json::from_str(&fs::read_to_string(root.join("zapret.json")).ok()?).ok()
}

#[derive(serde::Serialize, Clone)]
struct TestProgress {
    index: usize,
    total: usize,
    name: String,
    /// start: запускаем стратегию, done: получен результат
    phase: &'static str,
    ok_count: Option<usize>,
}

/// Проверяет стратегии по очереди: запускает, ждёт, опрашивает сервисы. Если `stop_on_full`, останавливается на
/// первой, где доступно всё. После проверки возвращает запрет в прежнее состояние (был включён, работает дальше
/// с прежней стратегией; был выключен, остаётся выключенным).
#[tauri::command]
#[allow(clippy::too_many_arguments)] // Параметры этой команды составляют контракт Tauri invoke.
pub async fn zapret_test(
    app: tauri::AppHandle,
    state: tauri::State<'_, Zapret>,
    strategies: Vec<String>,
    game: String,
    ipset: String,
    stop_on_full: bool,
    game_tcp: Option<String>,
    game_udp: Option<String>,
) -> Result<serde_json::Value, String> {
    if !crate::settings::is_admin_sync() {
        return Err(
            "Нужны права администратора. Нажмите «Дать права» в верхней части окна Бунта.".into(),
        );
    }
    if BUSY.swap(true, Ordering::SeqCst) {
        return Err("Проверка уже идёт".into());
    }
    CANCEL.store(false, Ordering::SeqCst);
    let ports = Ports::new(game_tcp, game_udp);
    let result = run_test(
        &app,
        &state,
        &strategies,
        &game,
        &ipset,
        &ports,
        stop_on_full,
    )
    .await;
    BUSY.store(false, Ordering::SeqCst);
    result?;
    Ok(zapret_results().await)
}

async fn run_test(
    app: &tauri::AppHandle,
    state: &Zapret,
    strategies: &[String],
    game: &str,
    ipset: &str,
    ports: &Ports,
    stop_on_full: bool,
) -> Result<(), String> {
    let _operation_guard = state.operation_guard().await;
    if our_service() {
        return Err("Запрет установлен как служба Windows. Удалите службу в блоке «Служба Windows», чтобы проверять стратегии.".into());
    }
    if !foreign_winws().is_empty() || foreign_service() {
        return Err("Запрет уже запущен не из Бунта (служба zapret или другой winws.exe). Остановите его, и Бунт сможет проверить стратегии.".into());
    }
    let prev_raw = crate::modules::modules_root()
        .ok()
        .and_then(|r| fs::read_to_string(r.join("zapret.json")).ok());
    let prev: serde_json::Value = prev_raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    let was_running = {
        let own = state
            .0
            .lock()
            .unwrap()
            .as_mut()
            .map(|c| matches!(c.try_wait(), Ok(None)))
            .unwrap_or(false);
        own || !our_pids().is_empty()
    };

    let total = strategies.len();
    for (i, name) in strategies.iter().enumerate() {
        if CANCEL.load(Ordering::SeqCst) {
            break;
        }
        let _ = app.emit(
            "zapret-test",
            TestProgress {
                index: i,
                total,
                name: name.clone(),
                phase: "start",
                ok_count: None,
            },
        );
        let (checks, error) = match start_inner_locked(state, name, game, ipset, ports).await {
            Ok(()) => {
                tokio::time::sleep(Duration::from_millis(800)).await;
                match probe_all().await {
                    Ok(c) => (c, None),
                    Err(e) => (failed_checks(), Some(e)),
                }
            }
            Err(e) => (failed_checks(), Some(e)),
        };
        state.stop_locked();
        let ok_count = checks.iter().filter(|c| c.ok).count();
        save_result(name, &checks, error.as_deref());
        let _ = app.emit(
            "zapret-test",
            TestProgress {
                index: i,
                total,
                name: name.clone(),
                phase: "done",
                ok_count: Some(ok_count),
            },
        );
        if stop_on_full && ok_count == checks.len() {
            break;
        }
    }

    // Возвращаем как было.
    state.stop_locked();
    if let Ok(root) = crate::modules::modules_root() {
        let path = root.join("zapret.json");
        match &prev_raw {
            Some(raw) => {
                let _ = crate::atomic_file::write(&path, raw.as_bytes());
            }
            None => {
                let _ = fs::remove_file(&path);
            }
        }
    }
    if was_running {
        let s = |k: &str, d: &str| {
            prev.get(k)
                .and_then(|v| v.as_str())
                .unwrap_or(d)
                .to_string()
        };
        let strategy = s("strategy", "");
        if !strategy.is_empty() {
            let _ = start_inner_locked(
                state,
                &strategy,
                &s("game", "disabled"),
                &s("ipset", "none"),
                &Ports::new(Some(s("game_tcp", "")), Some(s("game_udp", ""))),
            )
            .await;
        }
    }
    Ok(())
}

/// Прерывает проверку стратегий после текущей.
#[tauri::command]
pub fn zapret_test_cancel() {
    CANCEL.store(true, Ordering::SeqCst);
}

// ───────────────────────── Автопроверка по расписанию ─────────────────────────

/// Настройка автопроверки: через сколько часов проверять (0 выключено) и когда проверяли в последний раз.
#[derive(serde::Serialize, serde::Deserialize, Default, Clone, Debug, PartialEq)]
pub struct ScanCfg {
    #[serde(default)]
    hours: u64,
    #[serde(default)]
    last: u64,
}

fn scan_path() -> Result<PathBuf, String> {
    Ok(crate::modules::modules_root()?.join("zapret-scan.json"))
}

#[tauri::command]
pub async fn zapret_scan_get() -> ScanCfg {
    scan_path()
        .ok()
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Сохраняет то, что передано: интервал в часах (не больше 30 суток) и/или время последней проверки.
#[tauri::command]
pub async fn zapret_scan_set(hours: Option<u64>, last: Option<u64>) -> Result<ScanCfg, String> {
    let mut cfg = zapret_scan_get().await;
    if let Some(h) = hours {
        cfg.hours = h.min(720);
    }
    if let Some(l) = last {
        cfg.last = l;
    }
    crate::atomic_file::write_json(&scan_path()?, &cfg).map_err(|e| e.to_string())?;
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_paths() {
        let svc = "SERVICE_NAME: zapret\r\n        BINARY_PATH_NAME   : \"C:\\Program Files\\Bunt\\modules\\discord\\1.2\\bin\\winws.exe\" --wf-tcp=80\r\n";
        assert_eq!(
            parse_binary_path(svc).unwrap(),
            "C:\\Program Files\\Bunt\\modules\\discord\\1.2\\bin\\winws.exe"
        );
        let drv = "        BINARY_PATH_NAME   : \\??\\C:\\x\\bin\\WinDivert64.sys\r\n";
        assert_eq!(
            parse_binary_path(drv).unwrap(),
            "C:\\x\\bin\\WinDivert64.sys"
        );
        assert!(parse_binary_path("nothing").is_none());
    }

    fn vars<'a>(ws_options: &'a str, ws_profile: &'a str) -> BatVars<'a> {
        BatVars {
            bin: "C:\\P F\\bin\\",
            lists: "C:\\P F\\lists\\",
            lua: "C:\\P F\\lua\\",
            game: "12",
            game_tcp: "12",
            game_udp: "12",
            ws_options,
            ws_profile,
        }
    }

    /// Стратегия нового Flowseal: winws2.exe, Lua-скрипты, пустые строки между частями команды.
    const NEW_BAT: &str = include_str!("../tests/general_winws2.bat");

    #[test]
    fn is_under_matches_whole_folders() {
        let root = "C:\\Program Files\\Bunt\\modules";
        assert!(is_under(
            "C:\\Program Files\\Bunt\\modules\\discord\\bin\\winws2.exe",
            root
        ));
        assert!(is_under(
            "c:/program files/bunt/modules/discord/bin/winws.exe",
            root
        ));
        assert!(is_under(
            "\\??\\C:\\Program Files\\Bunt\\modules\\discord\\bin\\WinDivert64.sys",
            root
        ));
        assert!(is_under(
            "\"C:\\Program Files\\Bunt\\modules\\x.exe\"",
            root
        ));
        assert!(!is_under("C:\\Program Files\\Bunt\\modules2\\x.exe", root));
        assert!(!is_under("C:\\Flowseal\\bin\\winws.exe", root));
        assert!(!is_under("C:\\Program Files\\Bunt\\modules", root));
        assert!(!is_under("", root));
        assert!(!is_under("C:\\x.exe", ""));
    }

    #[test]
    fn unreadable_path_is_not_foreign() {
        assert!(!is_foreign(""));
        assert!(!is_foreign("   "));
        assert!(is_foreign("C:\\Flowseal\\bin\\winws.exe"));
    }

    #[test]
    fn parses_winws2_bat() {
        let (opt, prof) = youtube_ws("ws-disorder", "C:\\P F\\lua\\");
        let p = parse_bat(NEW_BAT, &vars(&opt, &prof)).unwrap();
        assert_eq!(p.exe, "winws2.exe");
        assert!(p.args[0].starts_with("--wf-tcp-out=80,443"));
        assert!(p
            .args
            .iter()
            .any(|a| a == "--lua-init=@C:\\P F\\lua\\blobs.lua"));
        assert!(p
            .args
            .iter()
            .any(|a| a == "--lua-init=@C:\\P F\\lua\\wssize-retry.lua"));
        assert!(p.args.iter().any(|a| a == "--name=GooglevideoWS"));
        assert!(p
            .args
            .iter()
            .any(|a| a == "--lua-desync=multidisorder:pos=1,midsld-1:ip_id=zero"));
        assert!(p
            .args
            .iter()
            .any(|a| a == "--hostlist=C:\\P F\\lists\\list-general-user.txt"));
        assert!(p.args.iter().any(|a| a == "--name=GameFilter UDP"));
        assert!(!p
            .args
            .iter()
            .any(|a| a.contains('%') || a.contains('^') || a.contains('"')));
        // команда не оборвана на пустых строках: последним идёт Game Filter UDP
        assert!(p
            .args
            .last()
            .unwrap()
            .starts_with("--lua-desync=fake:blob=ACTIVE_GAME"));
    }

    #[test]
    fn youtube_ws_disabled_drops_profile() {
        let (opt, prof) = youtube_ws("disabled", "L\\");
        assert!(opt.is_empty() && prof.is_empty());
        let p = parse_bat(NEW_BAT, &vars(&opt, &prof)).unwrap();
        assert!(!p
            .args
            .iter()
            .any(|a| a.contains("GooglevideoWS") || a.contains("wssize")));
        assert!(p.args.iter().any(|a| a == "--name=Domain Quic"));
        let (o2, p2) = youtube_ws("ws-fake", "L\\");
        assert!(o2.ends_with("--blob=gz:0x00000000") && p2.contains("blob=gz:tcp_seq=-10000"));
    }

    #[test]
    fn youtube_ws_mode_from_file() {
        let d = std::env::temp_dir().join(format!("bunt-ws-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        assert_eq!(youtube_ws_mode_file(&d), "ws-disorder");
        fs::create_dir_all(d.join("utils")).unwrap();
        fs::write(d.join("utils/youtube_ws.enabled"), "mode=ws-fake\r\n").unwrap();
        assert_eq!(youtube_ws_mode_file(&d), "ws-fake");
        fs::write(d.join("utils/youtube_ws.enabled"), "mode=disabled").unwrap();
        assert_eq!(youtube_ws_mode_file(&d), "disabled");
        fs::write(d.join("utils/youtube_ws.enabled"), "mode=что-то").unwrap();
        assert_eq!(youtube_ws_mode_file(&d), "disabled");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn game_filter_follows_service_bat() {
        let p = Ports::new(Some("1024-2000".into()), Some("3000-4000".into()));
        assert_eq!(game_filter_value("all", &p), "1024-2000");
        assert_eq!(game_filter_value("tcp", &p), "1024-2000");
        assert_eq!(game_filter_value("udp", &p), "3000-4000");
        assert_eq!(game_filter_value("disabled", &p), "12");
    }

    #[test]
    fn old_winws_bat_still_parses() {
        let old = "@echo off\r\nstart \"zapret: %~n0\" /min \"%BIN%winws.exe\" --wf-tcp=80,443,%GameFilterTCP% ^\r\n--hostlist=\"%LISTS%list-general.txt\" ^\r\n--dpi-desync=fake\r\n";
        let p = parse_bat(old, &vars("", "")).unwrap();
        assert_eq!(p.exe, "winws.exe");
        assert_eq!(p.args[0], "--wf-tcp=80,443,12");
        assert!(p.args.iter().any(|a| a == "--dpi-desync=fake"));
        assert!(parse_bat("@echo off\r\necho hi", &vars("", "")).is_err());
    }

    #[test]
    fn strategies_require_a_matching_binary_and_resolve_legacy_lists() {
        let dir = std::env::temp_dir().join(format!("bunt-strategies-{}", std::process::id()));
        fs::create_dir_all(dir.join("bin")).unwrap();
        let old = r#"start "" "%BIN%winws.exe" --hostlist="list-general.txt""#;
        fs::write(dir.join("general.bat"), old).unwrap();
        fs::write(dir.join("general (ALT14).bat"), NEW_BAT).unwrap();
        fs::write(dir.join("service.bat"), old).unwrap();
        fs::write(dir.join("list-general.txt"), "example.org").unwrap();
        assert!(strategy_names(&dir).is_err());
        fs::write(dir.join("bin/winws.exe"), []).unwrap();
        assert_eq!(strategy_names(&dir).unwrap(), ["general"]);
        let parsed = parse_strategy(&dir, old, "12", "12", "12").unwrap();
        assert_eq!(parsed.args, [format!("--hostlist={}", dir.join("list-general.txt").display())]);
        fs::write(dir.join("bin/winws2.exe"), []).unwrap();
        assert_eq!(strategy_names(&dir).unwrap(), ["general", "general (ALT14)"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn every_strategy_parses() {
        // стратегии Flowseal, если рядом есть их копия (в CI её нет, тогда проверяются только тесты выше)
        let Some(dir) = ["/tmp/claude-0/fs/zdy", "/home/claude/flowseal/zdy"]
            .into_iter()
            .find(|d| Path::new(d).is_dir())
        else {
            return;
        };
        let (opt, prof) = youtube_ws("ws-disorder", "L\\");
        let mut n = 0;
        for e in fs::read_dir(dir).unwrap().flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("general") && name.ends_with(".bat") {
                let text = fs::read_to_string(e.path()).unwrap();
                let p = parse_bat(&text, &vars(&opt, &prof))
                    .unwrap_or_else(|er| panic!("{name}: {er}"));
                assert!(p.args.len() > 10, "{name}: слишком мало аргументов");
                n += 1;
            }
        }
        assert!(n >= 20, "найдено только {n}");
    }

    #[test]
    fn merge_keeps_same_version_only() {
        let c = vec![Check {
            id: "discord".into(),
            label: "Discord".into(),
            host: "discord.com".into(),
            ok: true,
            ms: Some(80),
        }];
        let a = merge_store(serde_json::Value::Null, "1.0", 10, "general", &c, None);
        let b = merge_store(a.clone(), "1.0", 20, "general (ALT)", &c, None);
        assert_eq!(b["results"].as_object().unwrap().len(), 2);
        assert_eq!(b["results"]["general"]["at"], 10);
        let n = merge_store(b, "2.0", 30, "general", &c, Some("ошибка"));
        assert_eq!(n["results"].as_object().unwrap().len(), 1);
        assert_eq!(n["results"]["general"]["error"], "ошибка");
        assert_eq!(n["version"], "2.0");
    }

    #[test]
    fn targets_are_unique() {
        let mut ids: Vec<_> = TARGETS.iter().map(|t| t.0).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), TARGETS.len());
        assert_eq!(failed_checks().len(), 6);
    }

    #[test]
    fn scan_cfg_defaults_and_partial_json() {
        assert_eq!(ScanCfg::default(), ScanCfg { hours: 0, last: 0 });
        let c: ScanCfg = serde_json::from_str("{\"hours\":6}").unwrap();
        assert_eq!(c, ScanCfg { hours: 6, last: 0 });
    }
}
