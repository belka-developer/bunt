//! Завершение процессов, запущенных сетевыми модулями.

use std::process::Child;

#[cfg(windows)]
use std::{os::windows::process::CommandExt, process::Command};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Завершает только процесс, принадлежащий переданному `Child`, и его потомков.
/// На Windows `Child::kill` завершает лишь непосредственный процесс, поэтому сначала
/// используется `taskkill /T` с PID именно этого экземпляра, а не имя образа.
pub(crate) fn terminate(child: &mut Child) {
    #[cfg(windows)]
    let tree_terminated = Command::new("taskkill")
        .args(["/PID", &child.id().to_string(), "/T", "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|status| status.success())
        .unwrap_or(false);

    #[cfg(not(windows))]
    let tree_terminated = false;

    if !tree_terminated {
        let _ = child.kill();
    }
    let _ = child.wait();
}
