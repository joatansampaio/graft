//! What `graft-browser-host` does differently per platform. The rest of the
//! host only calls these functions.

use anyhow::Result;
use std::fs::File;

#[cfg(unix)]
use self::unix as imp;
#[cfg(windows)]
use self::windows as imp;

/// Makes `libcef` loadable. Must run before the first CEF call.
pub fn prepare_cef_library() -> Result<()> {
    imp::prepare_cef_library()
}

/// Keeps the protocol on a private copy of stdout and points stdout at
/// stderr, so that nothing Chromium (or its subprocesses, which inherit
/// stdout) prints can corrupt the messages Graft reads.
pub fn take_protocol_output() -> Result<File> {
    imp::take_protocol_output()
}

#[cfg(unix)]
mod unix {
    use anyhow::{Context as _, Result};
    use std::{fs::File, os::fd::FromRawFd as _};

    /// The build script points the executable's rpath at the unpacked CEF
    /// distribution, so there's nothing to do at run time.
    pub fn prepare_cef_library() -> Result<()> {
        Ok(())
    }

    pub fn take_protocol_output() -> Result<File> {
        // SAFETY: plain fd manipulation on fds this process owns.
        unsafe {
            let protocol_fd = libc::fcntl(libc::STDOUT_FILENO, libc::F_DUPFD_CLOEXEC, 3);
            if protocol_fd < 0 {
                return Err(std::io::Error::last_os_error()).context("duplicating stdout");
            }
            if libc::dup2(libc::STDERR_FILENO, libc::STDOUT_FILENO) < 0 {
                return Err(std::io::Error::last_os_error()).context("redirecting stdout");
            }
            Ok(File::from_raw_fd(protocol_fd))
        }
    }
}

#[cfg(windows)]
mod windows {
    use anyhow::{Context as _, Result};
    use std::{fs::File, os::windows::io::FromRawHandle as _};

    use ::windows::{
        Win32::{
            Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE},
            System::{
                Console::{GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle},
                LibraryLoader::SetDllDirectoryW,
                Threading::GetCurrentProcess,
            },
        },
        core::HSTRING,
    };

    /// `libcef.dll` is delay-loaded (see the build script), so pointing the
    /// DLL search at the unpacked CEF distribution here, before anything calls
    /// into CEF, is the Windows counterpart of the rpath used on Unix.
    pub fn prepare_cef_library() -> Result<()> {
        let cef_dir = env!("GRAFT_CEF_DIR");
        // SAFETY: only changes this process's DLL search path.
        unsafe { SetDllDirectoryW(&HSTRING::from(cef_dir)) }
            .with_context(|| format!("adding {cef_dir} to the DLL search path"))
    }

    pub fn take_protocol_output() -> Result<File> {
        // SAFETY: duplicates and replaces standard handles this process owns;
        // the duplicate is owned by the returned `File` alone.
        unsafe {
            let stdout = GetStdHandle(STD_OUTPUT_HANDLE).context("finding stdout")?;
            let process = GetCurrentProcess();
            let mut protocol = HANDLE::default();
            // Not inheritable, like the `F_DUPFD_CLOEXEC` copy on Unix.
            DuplicateHandle(
                process,
                stdout,
                process,
                &mut protocol,
                0,
                false,
                DUPLICATE_SAME_ACCESS,
            )
            .context("duplicating stdout")?;
            let stderr = GetStdHandle(STD_ERROR_HANDLE).unwrap_or_default();
            SetStdHandle(STD_OUTPUT_HANDLE, stderr).context("redirecting stdout")?;
            // C and C++ code writes through the C runtime's fd 1, which still
            // wraps the original handle. Point it at fd 2, which also closes
            // the original; with no stderr (Graft started without a console),
            // close fd 1 so those writes go nowhere.
            if libc::dup2(2, 1) < 0 && libc::close(1) < 0 {
                return Err(std::io::Error::last_os_error()).context("redirecting stdout");
            }
            Ok(File::from_raw_handle(protocol.0))
        }
    }
}
