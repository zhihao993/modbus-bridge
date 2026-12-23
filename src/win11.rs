//! Windows 11 的窗口效果：云母（Mica）背景。
//!
//! 云母由系统来画，铺在窗口最底层；我们只要告诉系统「要云母」，
//! 再把自己的窗口背景设成透明，它就露出来了。

use std::ffi::c_void;

use slint::winit_030::winit::{
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::Window,
};
use windows_sys::Win32::Graphics::Dwm::{
    DWMSBT_MAINWINDOW, DWMWA_CAPTION_COLOR, DWMWA_COLOR_NONE, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_TEXT_COLOR, DwmSetWindowAttribute,
};

/// 给窗口加上云母背景。系统不支持（Win10、较早的 Win11）时返回 false。
pub fn apply_mica(window: &Window, dark: bool) -> bool {
    // 想要更通透、能看到后面窗口的「亚克力」，把 MAINWINDOW 换成 TRANSIENTWINDOW
    if !set_attribute(window, DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_MAINWINDOW as u32) {
        return false;
    }
    // 系统开了「标题栏显示主题色」时会盖住云母，这里去掉底色，并让标题文字跟随深浅色
    set_attribute(window, DWMWA_CAPTION_COLOR, DWMWA_COLOR_NONE);
    set_attribute(window, DWMWA_TEXT_COLOR, if dark { 0x00FF_FFFF } else { 0x001B_1B1B });
    true
}

fn set_attribute(window: &Window, attribute: i32, value: u32) -> bool {
    let Ok(handle) = window.window_handle() else { return false };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else { return false };
    // unsafe：调用的是 Windows 的 C 接口，编译器没法替我们检查指针。
    // 这里 value 在调用期间一直有效，长度也和它一致，所以是安全的。
    let result = unsafe {
        DwmSetWindowAttribute(
            handle.hwnd.get() as *mut c_void,
            attribute as u32,
            (&raw const value).cast(),
            size_of::<u32>() as u32,
        )
    };
    result >= 0 // 约定：负数表示失败
}
