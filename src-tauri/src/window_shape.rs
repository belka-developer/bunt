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
    fn SetWindowPos(hwnd: isize, after: isize, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
    fn RedrawWindow(hwnd: isize, rect: *const std::ffi::c_void, region: isize, flags: u32) -> i32;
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

/// После смены рамки окна просит Windows пересчитать рамку и полностью перерисовать окно.
/// Без этого на Windows 10 остаётся «призрак» старой рамки, а клики не попадают в интерфейс,
/// пока окно не сдвинуть. В обработчике размера окна не вызывать: это вызовет новое событие размера.
#[cfg(windows)]
pub fn refresh(hwnd: isize) {
    // SWP_NOSIZE | SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED
    const FRAME_CHANGED: u32 = 0x0001 | 0x0002 | 0x0004 | 0x0010 | 0x0020;
    // RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW | RDW_FRAME
    const REDRAW: u32 = 0x0001 | 0x0004 | 0x0080 | 0x0100 | 0x0400;
    unsafe {
        SetWindowPos(hwnd, 0, 0, 0, 0, 0, FRAME_CHANGED);
        RedrawWindow(hwnd, std::ptr::null(), 0, REDRAW);
    }
}
