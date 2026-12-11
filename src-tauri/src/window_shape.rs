//! Форма окна Бунта в кастомном стиле заголовка: небольшое скругление углов.
//!
//! Windows 11 умеет скруглять углы сама (DWM), достаточно попросить. На Windows 10 такой
//! возможности нет, поэтому окно обрезается по скруглённому прямоугольнику.

/// Радиус скругления на Windows 10 в логических пикселях (на Windows 11 радиус задаёт система).
#[cfg(windows)]
const RADIUS: f64 = 6.0;

#[cfg(windows)]
#[link(name = "dwmapi")]
extern "system" {
    fn DwmSetWindowAttribute(hwnd: isize, attr: u32, value: *const u32, size: u32) -> i32;
}

#[cfg(windows)]
#[link(name = "gdi32")]
extern "system" {
    fn CreateRoundRectRgn(left: i32, top: i32, right: i32, bottom: i32, width: i32, height: i32) -> isize;
}

#[cfg(windows)]
#[link(name = "user32")]
extern "system" {
    fn SetWindowRgn(hwnd: isize, region: isize, redraw: i32) -> i32;
}

/// Скругляет углы окна (`rounded = true`) или возвращает обычную форму.
/// `width` и `height` — внешний размер окна в физических пикселях.
#[cfg(windows)]
pub fn apply(hwnd: isize, width: u32, height: u32, scale: f64, rounded: bool) {
    // 33 = DWMWA_WINDOW_CORNER_PREFERENCE: 0 — решает система, 3 — небольшое скругление
    let preference: u32 = if rounded { 3 } else { 0 };
    let dwm_ok = unsafe { DwmSetWindowAttribute(hwnd, 33, &preference, 4) } == 0;

    if rounded && !dwm_ok && width > 0 && height > 0 {
        // Windows 10: DWM отвечает ошибкой, режем окно по контуру сами
        let diameter = (RADIUS * 2.0 * scale).round() as i32;
        unsafe {
            let region = CreateRoundRectRgn(0, 0, width as i32 + 1, height as i32 + 1, diameter, diameter);
            if region != 0 {
                // После успешного вызова регионом владеет система, удалять его не нужно
                SetWindowRgn(hwnd, region, 1);
            }
        }
    } else {
        // Обычная форма: на Windows 11 углы уже скруглил DWM
        unsafe { SetWindowRgn(hwnd, 0, 1) };
    }
}
