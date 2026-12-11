//! What the installer carries: files appended to its own executable after
//! it was built (see `tools/package.ps1`), so that one file holds the
//! program and the driver, and the installer alone, cut off before them, is
//! what stays behind as the uninstaller.
//!
//! The end of the executable reads, from the back: the 8 bytes `LMXSETUP`,
//! where the files start (u64), how many there are (u32). Each file is its
//! name's length (u16), the name in UTF-8, its length (u64), its bytes.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const MAGIC: &[u8; 8] = b"LMXSETUP";
const TRAILER: u64 = 8 + 8 + 4;

/// One file the installer carries.
pub struct Carried {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// The files carried by the executable at `exe`, and the installer without
/// them: the uninstaller. `None` if it carries none.
///
/// The file is read once, here, as the installer starts. The uninstaller
/// used to be read from the same path again when the work began, minutes
/// later: started as an update, the installer lies in the folder for
/// temporary files, and by then LineMix, which held the file, had been
/// asked to leave, so that another file put there in its place would have
/// gone into Program Files as `uninstall.exe`.
pub fn read(exe: &Path) -> Option<(Vec<Carried>, Vec<u8>)> {
    let mut whole = std::fs::read(exe).ok()?;
    let mut file = std::io::Cursor::new(&whole);
    let length = whole.len() as u64;
    if length < TRAILER {
        return None;
    }
    file.seek(SeekFrom::Start(length - TRAILER)).ok()?;
    let mut trailer = [0u8; TRAILER as usize];
    file.read_exact(&mut trailer).ok()?;
    if &trailer[12..20] != MAGIC {
        return None;
    }
    let count = u32::from_le_bytes(trailer[0..4].try_into().ok()?);
    let start = u64::from_le_bytes(trailer[4..12].try_into().ok()?);
    if start >= length || count > 64 {
        return None;
    }
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut files = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let mut short = [0u8; 2];
        file.read_exact(&mut short).ok()?;
        let mut name = vec![0u8; u16::from_le_bytes(short) as usize];
        file.read_exact(&mut name).ok()?;
        let mut long = [0u8; 8];
        file.read_exact(&mut long).ok()?;
        let size = u64::from_le_bytes(long);
        if size > length {
            return None;
        }
        let mut bytes = vec![0u8; size as usize];
        file.read_exact(&mut bytes).ok()?;
        files.push(Carried { name: String::from_utf8(name).ok()?, bytes });
    }
    whole.truncate(start as usize);
    Some((files, whole))
}

/// Append `files` to the executable `exe`. The packaging script
/// (`tools/package.ps1`) writes the same layout; this is its reference.
#[cfg(test)]
pub fn pack(exe: &Path, files: &[(String, Vec<u8>)]) -> std::io::Result<()> {
    let mut bytes = std::fs::read(exe)?;
    let start = bytes.len() as u64;
    for (name, data) in files {
        bytes.extend_from_slice(&(name.len() as u16).to_le_bytes());
        bytes.extend_from_slice(name.as_bytes());
        bytes.extend_from_slice(&(data.len() as u64).to_le_bytes());
        bytes.extend_from_slice(data);
    }
    bytes.extend_from_slice(&(files.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&start.to_le_bytes());
    bytes.extend_from_slice(MAGIC);
    std::fs::write(exe, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_packed_onto_an_executable_come_back_and_the_bare_one_is_as_before() {
        let dir = std::env::temp_dir().join(format!("linemix-payload-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("setup.exe");
        std::fs::write(&exe, b"MZ the installer itself").unwrap();
        assert!(read(&exe).is_none());
        pack(&exe, &[("linemix.exe".into(), b"program".to_vec()), ("driver.exe".into(), vec![7; 1000])]).unwrap();
        let (files, bare) = read(&exe).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!((files[0].name.as_str(), files[0].bytes.as_slice()), ("linemix.exe", &b"program"[..]));
        assert_eq!(files[1].bytes, vec![7; 1000]);
        assert_eq!(bare, b"MZ the installer itself");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_uninstaller_is_the_installer_as_it_was_read_whatever_lies_at_its_path_later() {
        let dir = std::env::temp_dir().join(format!("linemix-payload-later-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("setup.exe");
        std::fs::write(&exe, b"MZ the installer itself").unwrap();
        pack(&exe, &[("linemix.exe".into(), b"program".to_vec())]).unwrap();
        let (_, bare) = read(&exe).unwrap();
        // Another file under the installer's name, with files of its own.
        std::fs::write(&exe, b"MZ somebody else's program").unwrap();
        pack(&exe, &[("linemix.exe".into(), b"program".to_vec())]).unwrap();
        assert_eq!(bare, b"MZ the installer itself");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
