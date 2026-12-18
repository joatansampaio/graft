//! The file that frame pixels pass through from `graft-browser-host` to Graft.
//! Graft creates it and keeps a handle; the host opens it to write frames.
//! Neither process should leave it behind, however they exit.
//!
//! Both sides go through these functions so the platform details live in one
//! place: on Unix the host unlinks the file as soon as it has opened it; on
//! Windows, where an open file can't simply be unlinked, the file is created
//! delete-on-close, which gives the same guarantee.

use std::{fs::File, io, path::Path};

#[cfg(unix)]
use self::unix as platform;
#[cfg(windows)]
use self::windows as platform;

/// Creates the frame file for Graft to read from.
pub fn create(path: &Path) -> io::Result<File> {
    platform::create(path)
}

/// Opens the frame file Graft created, for the host to write to.
pub fn open_for_host(path: &Path) -> io::Result<File> {
    platform::open_for_host(path)
}

/// Removes the frame file's name once a process has the handle it needs, so
/// the file disappears with the processes that have it open.
pub fn release_path(path: &Path) -> io::Result<()> {
    platform::release_path(path)
}

/// Fills `buffer` from `file`, starting at `offset`.
pub fn read_exact_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<()> {
    platform::read_exact_at(file, buffer, offset)
}

/// Writes all of `buffer` to `file`, starting at `offset`.
pub fn write_all_at(file: &File, buffer: &[u8], offset: u64) -> io::Result<()> {
    platform::write_all_at(file, buffer, offset)
}

#[cfg(unix)]
mod unix {
    use std::{fs::File, io, os::unix::fs::FileExt as _, path::Path};

    pub fn create(path: &Path) -> io::Result<File> {
        File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)
    }

    pub fn open_for_host(path: &Path) -> io::Result<File> {
        File::options().write(true).open(path)
    }

    pub fn release_path(path: &Path) -> io::Result<()> {
        std::fs::remove_file(path)
    }

    pub fn read_exact_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<()> {
        file.read_exact_at(buffer, offset)
    }

    pub fn write_all_at(file: &File, buffer: &[u8], offset: u64) -> io::Result<()> {
        file.write_all_at(buffer, offset)
    }
}

#[cfg(windows)]
mod windows {
    use std::{
        fs::File,
        io,
        os::windows::fs::{FileExt as _, OpenOptionsExt as _},
        path::Path,
    };

    const FILE_SHARE_READ: u32 = 0x1;
    const FILE_SHARE_WRITE: u32 = 0x2;
    const FILE_SHARE_DELETE: u32 = 0x4;
    /// Every handle to a delete-on-close file must allow deletion.
    const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x100;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;

    /// Windows deletes the file when the last handle to it closes, including
    /// when the processes holding them are killed.
    pub fn create(path: &Path) -> io::Result<File> {
        File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .share_mode(SHARE_ALL)
            // Asks Windows to keep the pixels in memory rather than write them
            // to disk.
            .attributes(FILE_ATTRIBUTE_TEMPORARY)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
            .open(path)
    }

    pub fn open_for_host(path: &Path) -> io::Result<File> {
        File::options().write(true).share_mode(SHARE_ALL).open(path)
    }

    /// Nothing to do: the file is delete-on-close, and deleting it by name
    /// while it is open would fail.
    pub fn release_path(_path: &Path) -> io::Result<()> {
        Ok(())
    }

    /// `seek_read` can return less than asked for, so read until full. It
    /// moves the handle's cursor, which nothing here relies on.
    pub fn read_exact_at(file: &File, mut buffer: &mut [u8], mut offset: u64) -> io::Result<()> {
        while !buffer.is_empty() {
            match file.seek_read(buffer, offset) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(read) => {
                    buffer = &mut buffer[read..];
                    offset += read as u64;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    pub fn write_all_at(file: &File, mut buffer: &[u8], mut offset: u64) -> io::Result<()> {
        while !buffer.is_empty() {
            match file.seek_write(buffer, offset) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(written) => {
                    buffer = &buffer[written..];
                    offset += written as u64;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_and_the_file_goes_away() {
        let path = std::env::temp_dir().join(format!(
            "graft-frame-file-test-{}.frame",
            std::process::id()
        ));
        let graft_side = create(&path).unwrap();
        let host_side = open_for_host(&path).unwrap();
        release_path(&path).unwrap();

        let frame: Vec<u8> = (0..=255).cycle().take(64 * 48 * 4).collect();
        write_all_at(&host_side, &frame, 0).unwrap();
        let mut read = vec![0; frame.len()];
        read_exact_at(&graft_side, &mut read, 0).unwrap();
        assert_eq!(read, frame);

        // A later, smaller write overwrites the start in place.
        write_all_at(&host_side, &[7; 16], 0).unwrap();
        let mut start = [0; 16];
        read_exact_at(&graft_side, &mut start, 0).unwrap();
        assert_eq!(start, [7; 16]);

        drop(host_side);
        drop(graft_side);
        assert!(!path.exists(), "{} was left behind", path.display());
    }
}
