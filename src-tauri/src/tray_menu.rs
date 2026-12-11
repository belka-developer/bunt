//! Меню трея в стиле Бунта.
//!
//! Вместо системного меню Windows по правому щелчку на значке показывается небольшое окно без
//! рамки (страница `ui/tray.html`) с теми же пунктами. Окно создаётся при первом открытии меню
//! и дальше только прячется, поэтому до первого щелчка оно не занимает память.

use serde::Serialize;
use std::sync::{
    atomic::{AtomicU64, AtomicU8, Ordering},
    Mutex,
};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindowBuilder};

pub const LABEL: &str = "tray";
/// Ширина окна в логических пикселях вместе с полями под тень.
const WIDTH: f64 = 300.0;
const START_HEIGHT: f64 = 420.0;
/// Поле вокруг меню под тень, должно совпадать с `body { padding }` в tray.css.
const PAD: f64 = 10.0;
/// Минимальный отступ от края экрана.
const MARGIN: f64 = 8.0;
/// Разделы, на которые можно перейти из меню.
const PAGES: &[&str] = &[
    "discord", "telegram", "vless", "proxy", "wg", "dns", "fptn", "updates", "settings",
];

#[derive(Default)]
pub struct TrayState {
    /// 0 — пока неизвестно, 1 — запрет выключен, 2 — включён.
    discord: AtomicU8,
    /// Куда нажали на значок трея (физические пиксели экрана).
    click: Mutex<(f64, f64)>,
    /// Когда меню спряталось в последний раз (мс). Нужен, чтобы щелчок по значку, из-за которого
    /// меню потеряло фокус, не открывал его заново.
    hidden_at: AtomicU64,
}

impl TrayState {
    pub fn set_discord(&self, on: bool) {
        self.discord.store(if on { 2 } else { 1 }, Ordering::Relaxed);
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayInfo {
    admin: bool,
    discord: Option<bool>,
    version: String,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Создаёт скрытое окно меню. Страница сама попросит показать его, когда загрузится.
fn create_window(app: &AppHandle) -> tauri::Result<()> {
    WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App("tray.html".into()))
        .title("Бунт: меню")
        .inner_size(WIDTH, START_HEIGHT)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible(false)
        .focused(false)
        .build()?;
    Ok(())
}

/// Правый щелчок по значку трея: `x` и `y` — позиция курсора на экране в физических пикселях.
pub fn open(app: &AppHandle, x: f64, y: f64) {
    let state = app.state::<TrayState>();
    // Щелчок, из-за которого меню только что спряталось, повторно его не открывает
    if now_ms().saturating_sub(state.hidden_at.load(Ordering::Relaxed)) < 250 {
        return;
    }
    *state.click.lock().unwrap() = (x, y);
    match app.get_webview_window(LABEL) {
        Some(window) => {
            let _ = window.eval("window.trayShow && window.trayShow()");
        }
        None => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = create_window(&app) {
                    eprintln!("не удалось создать меню трея: {e}");
                }
            });
        }
    }
}

/// Прячет меню.
pub fn hide(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = window.hide();
    }
    app.state::<TrayState>().hidden_at.store(now_ms(), Ordering::Relaxed);
}

/// Действие пункта меню (то же, что делало системное меню).
fn run_action(app: &AppHandle, id: &str) {
    match id {
        "open" => crate::show_main(app),
        "elevate" => {
            crate::show_main(app);
            let _ = app.emit("navigate", "home");
            tauri::async_runtime::spawn(async {
                let _ = crate::settings::relaunch_as_admin().await;
            });
        }
        "quit" => app.exit(0),
        other => {
            if let Some(page) = other.strip_prefix("go:") {
                if PAGES.contains(&page) {
                    crate::go_page(app, page);
                }
            }
        }
    }
}

/// Данные для отрисовки меню: права администратора, состояние запрета Discord, версия.
#[tauri::command(async)]
pub fn tray_state(app: AppHandle) -> TrayInfo {
    let discord = match app.state::<TrayState>().discord.load(Ordering::Relaxed) {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    };
    TrayInfo {
        admin: crate::settings::is_admin_sync(),
        discord,
        version: app.package_info().version.to_string(),
    }
}

/// Страница меню сообщает свою высоту, и окно показывается у значка трея.
#[tauri::command(async)]
pub fn tray_present(app: AppHandle, height: f64) -> Result<(), String> {
    let window = app
        .get_webview_window(LABEL)
        .ok_or_else(|| "окно меню не создано".to_string())?;
    let (cx, cy) = *app.state::<TrayState>().click.lock().unwrap();

    // Экран, на котором нажали на значок
    let monitors = app.available_monitors().map_err(|e| e.to_string())?;
    let monitor = monitors
        .iter()
        .find(|m| {
            let (p, s) = (m.position(), m.size());
            cx >= p.x as f64 && cx < p.x as f64 + s.width as f64 && cy >= p.y as f64 && cy < p.y as f64 + s.height as f64
        })
        .or_else(|| monitors.first());
    let (left, top, right, bottom, scale) = match monitor {
        Some(m) => {
            let (p, s) = (m.position(), m.size());
            (p.x as f64, p.y as f64, p.x as f64 + s.width as f64, p.y as f64 + s.height as f64, m.scale_factor())
        }
        None => (cx - 4000.0, cy - 4000.0, cx + 4000.0, cy + 4000.0, window.scale_factor().unwrap_or(1.0)),
    };

    let w = (WIDTH * scale).round();
    let h = (height.max(80.0) * scale).round();
    let pad = PAD * scale;
    let margin = MARGIN * scale;

    // Как у системного меню: левый край у курсора, у правого края экрана меню раскрывается влево
    let mut x = cx - pad;
    if x + w > right - margin {
        x = cx - w + pad;
    }
    x = x.max(left + margin).min((right - w - margin).max(left + margin));
    // Панель задач обычно снизу: меню растёт вверх от курсора, а у верхней панели вниз
    let mut y = cy - h + pad;
    if y < top + margin {
        y = cy - pad;
    }
    y = y.max(top + margin).min((bottom - h - margin).max(top + margin));

    window.set_size(PhysicalSize::new(w as u32, h as u32)).map_err(|e| e.to_string())?;
    window.set_position(PhysicalPosition::new(x as i32, y as i32)).map_err(|e| e.to_string())?;
    window.show().map_err(|e| e.to_string())?;
    window.set_focus().map_err(|e| e.to_string())?;
    Ok(())
}

/// Нажатие на пункт меню.
#[tauri::command]
pub fn tray_action(app: AppHandle, id: String) {
    hide(&app);
    run_action(&app, &id);
}

/// Меню закрыто (Esc).
#[tauri::command]
pub fn tray_hide(app: AppHandle) {
    hide(&app);
}
