//! The icons in the Start menu and on the desktop.

use anyhow::Result;
use std::path::Path;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::core::{HSTRING, Interface};

/// Puts `Atlas.lnk` into each of `folders`. One that is there already stays: it may be another program's.
pub fn create(exe: &Path, start_in: &Path, folders: &[&Path]) -> Result<()> {
    // SAFETY: plain COM calls on objects made here, whose strings outlive the call. Initialising COM again on a thread
    // that has it is allowed.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe))?;
        link.SetWorkingDirectory(&HSTRING::from(start_in))?;
        link.SetDescription(&HSTRING::from(
            "Where does a feature live: across your repositories and release branches",
        ))?;
        for folder in folders {
            let file = folder.join("Atlas.lnk");
            if !file.exists() {
                std::fs::create_dir_all(folder)?;
                link.cast::<IPersistFile>()?.Save(&HSTRING::from(file.as_path()), true)?;
            }
        }
    }
    Ok(())
}
