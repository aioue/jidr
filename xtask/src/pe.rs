//! The DLLs a Windows executable loads, read from its import table, so the
//! release can refuse one that needs the Visual C++ Redistributable (#188).
//! `dumpbin` would say the same but needs a Visual Studio environment.

use std::path::Path;

use anyhow::{Context, Result, bail};

/// A data directory that lists DLLs: its index, the size of one entry and
/// where in it the DLL's name is.
struct Directory {
    index: usize,
    entry: usize,
    name: usize,
}

const IMPORT: Directory = Directory {
    index: 1,
    entry: 20,
    name: 12,
};
const DELAY_IMPORT: Directory = Directory {
    index: 13,
    entry: 32,
    name: 4,
};

/// The start of the names of the Visual C++ runtime's DLLs, which Windows
/// doesn't have by itself. (The Universal CRT is part of Windows.)
const VC_RUNTIME: [&str; 5] = ["vcruntime", "msvcp", "concrt", "vccorlib", "vcomp"];

fn u16_at(pe: &[u8], at: usize) -> Option<usize> {
    let bytes = pe.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes(bytes.try_into().ok()?).into())
}

fn u32_at(pe: &[u8], at: usize) -> Option<usize> {
    let bytes = pe.get(at..at.checked_add(4)?)?;
    usize::try_from(u32::from_le_bytes(bytes.try_into().ok()?)).ok()
}

/// The DLLs the executable `pe` names in its import tables, the ones it
/// loads on first use too. `None`: it isn't a whole PE file.
pub fn imports(pe: &[u8]) -> Option<Vec<String>> {
    if !pe.starts_with(b"MZ") {
        return None;
    }
    let header = u32_at(pe, 0x3c)?;
    if pe.get(header..header.checked_add(4)?)? != b"PE\0\0" {
        return None;
    }
    let sections = u16_at(pe, header + 6)?;
    let optional = header + 24;
    let table = optional + u16_at(pe, header + 20)?;
    let directories = optional
        + match u16_at(pe, optional)? {
            0x20b => 112, // PE32+, 64-bit
            0x10b => 96,
            _ => return None,
        };
    let count = u32_at(pe, directories - 4)?;
    // Where the byte at a virtual address is in the file.
    let offset = |address: usize| -> Option<usize> {
        (0..sections).find_map(|i| {
            let section = table + i * 40;
            let into = address.checked_sub(u32_at(pe, section + 12)?)?;
            (into < u32_at(pe, section + 16)?).then_some(into + u32_at(pe, section + 20)?)
        })
    };
    let mut dlls = Vec::new();
    for dir in [IMPORT, DELAY_IMPORT] {
        if dir.index >= count {
            continue;
        }
        let address = u32_at(pe, directories + dir.index * 8)?;
        if address == 0 {
            continue;
        }
        let mut entry = offset(address)?;
        // The list ends with an entry of zeros.
        loop {
            let name = u32_at(pe, entry + dir.name)?;
            if name == 0 {
                break;
            }
            let text = pe.get(offset(name)?..)?.split(|b| *b == 0).next()?;
            dlls.push(String::from_utf8_lossy(text).into_owned());
            entry += dir.entry;
        }
    }
    Some(dlls)
}

/// Fails when the executable at `path` needs the Visual C++ Redistributable,
/// which a fresh Windows lacks: running it on a machine with Visual Studio,
/// as every CI runner is, wouldn't show it.
pub fn refuse_vc_runtime(path: &Path) -> Result<()> {
    let pe = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let dlls =
        imports(&pe).with_context(|| format!("{} isn't a Windows executable", path.display()))?;
    let needed: Vec<&str> = dlls
        .iter()
        .map(String::as_str)
        .filter(|dll| {
            let dll = dll.to_ascii_lowercase();
            VC_RUNTIME.iter().any(|start| dll.starts_with(start))
        })
        .collect();
    if !needed.is_empty() {
        bail!(
            "{} needs {}: build with +crt-static (.cargo/config.toml)",
            path.display(),
            needed.join(", ")
        );
    }
    println!("xtask: {} loads {}", path.display(), dlls.join(", "));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 64-bit PE with one section at address 0x1000 that imports `dlls`
    /// and loads `delayed` on first use; `text` is in the section too.
    fn pe(dlls: &[&str], delayed: &[&str], text: &str) -> Vec<u8> {
        const ADDRESS: usize = 0x1000;
        const RAW: usize = 0x200;
        let put = |b: &mut Vec<u8>, at: usize, v: usize| {
            b[at..at + 4].copy_from_slice(&u32::try_from(v).unwrap().to_le_bytes());
        };
        // The section: both lists (with their entry of zeros), then the names.
        let delay_at = (dlls.len() + 1) * IMPORT.entry;
        let mut section = vec![0u8; delay_at + (delayed.len() + 1) * DELAY_IMPORT.entry];
        for (dir, start, names) in [(IMPORT, 0, dlls), (DELAY_IMPORT, delay_at, delayed)] {
            for (i, name) in names.iter().enumerate() {
                let at = section.len();
                put(&mut section, start + i * dir.entry + dir.name, ADDRESS + at);
                section.extend(name.as_bytes());
                section.push(0);
            }
        }
        section.extend(text.as_bytes());

        let mut b = vec![0u8; RAW];
        b[..2].copy_from_slice(b"MZ");
        put(&mut b, 0x3c, 0x40);
        b[0x40..0x44].copy_from_slice(b"PE\0\0");
        b[0x46] = 1; // one section
        b[0x54] = 240; // the optional header's size
        let optional = 0x58;
        b[optional..optional + 2].copy_from_slice(&0x20b_u16.to_le_bytes());
        put(&mut b, optional + 108, 16);
        put(&mut b, optional + 112 + IMPORT.index * 8, ADDRESS);
        let delay = optional + 112 + DELAY_IMPORT.index * 8;
        put(&mut b, delay, ADDRESS + delay_at);
        let header = optional + 240;
        put(&mut b, header + 12, ADDRESS);
        put(&mut b, header + 16, section.len());
        put(&mut b, header + 20, RAW);
        b.extend(section);
        b
    }

    #[test]
    fn imports_are_read_from_both_tables() {
        let b = pe(&["KERNEL32.dll", "ntdll.dll"], &["dwmapi.dll"], "");
        assert_eq!(
            imports(&b).unwrap(),
            ["KERNEL32.dll", "ntdll.dll", "dwmapi.dll"]
        );
        assert_eq!(imports(&pe(&[], &[], "")).unwrap(), Vec::<String>::new());
        assert_eq!(imports(b"\x7fELF"), None);
        assert_eq!(imports(b"MZ"), None, "cut short");
        assert_eq!(imports(&b[..b.len() - 60]), None, "cut short");
    }

    /// Regression (#188): the check searched the whole file for the names, so
    /// any text with one in it failed the release.
    #[test]
    fn only_an_import_of_the_vc_runtime_is_refused() {
        let dir = std::env::temp_dir().join(format!("jidr-pe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.exe");
        let check = |b: Vec<u8>| {
            std::fs::write(&file, b).unwrap();
            refuse_vc_runtime(&file)
        };
        let clean = check(pe(&["KERNEL32.dll"], &[], "looks for VCRUNTIME140.dll"));
        let imported = check(pe(&["KERNEL32.dll", "VCRUNTIME140.dll"], &[], ""));
        let delayed = check(pe(&["KERNEL32.dll"], &["msvcp140.dll"], ""));
        let not_a_pe = check(b"#!/bin/sh".to_vec());
        std::fs::remove_dir_all(&dir).unwrap();
        clean.unwrap();
        let e = imported.unwrap_err().to_string();
        assert!(e.contains("needs VCRUNTIME140.dll"), "{e}");
        assert!(delayed.is_err());
        assert!(not_a_pe.is_err());
    }

    /// A real executable: this test's own.
    #[cfg(windows)]
    #[test]
    fn this_test_imports_kernel32() {
        let me = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        let dlls = imports(&me).unwrap();
        assert!(
            dlls.iter().any(|d| d.eq_ignore_ascii_case("kernel32.dll")),
            "{dlls:?}"
        );
    }
}
