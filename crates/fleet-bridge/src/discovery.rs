//! Read-only discovery of installed MT5 terminals. Portable copies are added manually.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use fleet_core::TerminalRef;

/// Find installations without launching MT5 or inspecting account data: standard ones, and
/// the portable copies `docs/MULTI-TERMINAL.md` puts under `C:\MT5`.
pub fn discover_terminals() -> Vec<TerminalRef> {
    let mut found = discover_standard();
    for t in discover_in(None, &[Path::new(r"C:\MT5")]) {
        if !found.iter().any(|f| f.key == t.key) {
            found.push(TerminalRef {
                portable: true,
                ..t
            });
        }
    }
    found
}

fn discover_standard() -> Vec<TerminalRef> {
    let data = env::var_os("APPDATA")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| path.join("MetaQuotes").join("Terminal"));
    discover_in(
        data.as_deref(),
        &[
            Path::new(r"C:\Program Files"),
            Path::new(r"C:\Program Files (x86)"),
        ],
    )
}

fn discover_in(data: Option<&Path>, program_dirs: &[&Path]) -> Vec<TerminalRef> {
    let origins = data.into_iter().flat_map(children).filter_map(|dir| {
        // An origin holds just one path. Bound reads even for a damaged file.
        const LIMIT: u64 = 128 * 1024;
        let mut bytes = Vec::new();
        fs::File::open(dir.join("origin.txt"))
            .ok()?
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > LIMIT {
            return None;
        }
        parse_origin(&bytes)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    });
    let installs = program_dirs.iter().flat_map(|root| children(root));
    let mut found = BTreeMap::new();
    for dir in origins.chain(installs) {
        let exe = dir.join("terminal64.exe");
        if !exe.is_file() {
            continue;
        }
        let (Some(path), Some(label)) = (exe.to_str(), dir.file_name().and_then(|s| s.to_str()))
        else {
            continue;
        };
        let terminal = TerminalRef::new(path, label, false);
        found.entry(terminal.key.clone()).or_insert(terminal);
    }
    let mut terminals: Vec<_> = found.into_values().collect();
    terminals.sort_by(|a, b| a.label.cmp(&b.label));
    terminals
}

// Discovery is best-effort. Missing roots, unreadable entries and stale origins
// are normal and must not hide working installations in other directories.
fn children(root: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
}

fn parse_origin(bytes: &[u8]) -> Option<String> {
    let decoded = if let Some(body) = bytes.strip_prefix(&[0xff, 0xfe]) {
        let pairs = body.chunks_exact(2);
        if !pairs.remainder().is_empty() {
            return None;
        }
        let units = pairs.map(|pair| u16::from_le_bytes([pair[0], pair[1]]));
        char::decode_utf16(units)
            .collect::<Result<String, _>>()
            .ok()?
    } else if let Some(body) = bytes.strip_prefix(b"\xef\xbb\xbf") {
        std::str::from_utf8(body).ok()?.to_owned()
    } else {
        match std::str::from_utf8(bytes) {
            Ok(text) => text.to_owned(),
            Err(_) => decode_ansi(bytes)?,
        }
    };
    let path = decoded.trim_end_matches(['\0', '\r', '\n']).trim();
    // Never resolve garbage or a relative path against the app's working directory.
    let drive_path = matches!(
        path.as_bytes(),
        [b'a'..=b'z' | b'A'..=b'Z', b':', b'\\' | b'/', ..]
    );
    if (!drive_path && !Path::new(path).is_absolute()) || path.chars().any(char::is_control) {
        return None;
    }
    Some(path.to_owned())
}

#[cfg(windows)]
fn decode_ansi(bytes: &[u8]) -> Option<String> {
    // ANSI depends on the Windows system code page (e.g. 1254 for Turkish).
    const CP_ACP: u32 = 0;
    decode_code_page(bytes, CP_ACP)
}

#[cfg(windows)]
fn decode_code_page(bytes: &[u8], code_page: u32) -> Option<String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn MultiByteToWideChar(
            code_page: u32,
            flags: u32,
            input: *const u8,
            len: i32,
            output: *mut u16,
            capacity: i32,
        ) -> i32;
    }
    const MB_ERR_INVALID_CHARS: u32 = 8;
    let len = i32::try_from(bytes.len()).ok()?;
    let mut wide = vec![0u16; bytes.len()];
    // SAFETY: input has len bytes, output has len writable UTF-16 units,
    // and both buffers stay alive and disjoint for the duration of the call.
    let written = unsafe {
        MultiByteToWideChar(
            code_page,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            len,
            wide.as_mut_ptr(),
            len,
        )
    };
    if written == 0 {
        return None;
    }
    String::from_utf16(&wide[..written as usize]).ok()
}

#[cfg(not(windows))]
fn decode_ansi(bytes: &[u8]) -> Option<String> {
    // No system ANSI code page here. Use Windows-1252 for offline fixtures.
    const C1: &str = "€\u{81}‚ƒ„…†‡ˆ‰Š‹Œ\u{8d}Ž\u{8f}\u{90}‘’“”•–—˜™š›œ\u{9d}žŸ";
    bytes
        .iter()
        .map(|&b| match b {
            0x80..=0x9f => C1.chars().nth((b - 0x80) as usize),
            _ => Some(char::from(b)),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16le(text: &str) -> Vec<u8> {
        std::iter::once(0xfeff)
            .chain(text.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    #[test]
    fn parses_utf16le_bom_and_trailing_terminators() {
        let path = r"C:\MT5\İkinci Hesap 📈";
        assert_eq!(
            parse_origin(&utf16le(&format!("{path}\r\n\0"))).as_deref(),
            Some(path)
        );
    }

    #[test]
    fn parses_utf8_with_or_without_bom() {
        let path = r"D:\Piyasa\İşlem";
        assert_eq!(parse_origin(path.as_bytes()).as_deref(), Some(path));
        assert_eq!(
            parse_origin(format!("\u{feff}{path}\n").as_bytes()).as_deref(),
            Some(path)
        );
    }

    #[cfg(windows)]
    #[test]
    fn decodes_turkish_ansi_independently_of_host_locale() {
        assert_eq!(
            decode_code_page(b"C:\\MT5\\\xdd\xfelem", 1254).as_deref(),
            Some(r"C:\MT5\İşlem")
        );
    }

    #[test]
    fn rejects_garbage_and_malformed_paths() {
        for bytes in [
            b"".as_slice(),
            b"\xff\xfe",
            b"\xff\xfeA",
            b"\xff\xfe\x00\xd8",
            b"\xff\x80\x01",
            b"not an installation",
            b"C:relative",
            b"C:\\MT\0X",
            b"C:\\MT5\r\nD:\\Other",
        ] {
            assert_eq!(parse_origin(bytes), None, "{bytes:?}");
        }
        let mut truncated = utf16le(r"C:\MT5\Acc2");
        truncated.pop();
        assert_eq!(parse_origin(&truncated), None);
    }

    #[test]
    fn discovers_only_existing_terminals_once_in_label_order() {
        // Keep the fixture beside the test binary, away from real MT5 data.
        let root = env::current_exe()
            .unwrap()
            .with_file_name(format!("discovery-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let data = root.join("Terminal");
        let programs = root.join("Program Files");
        let x86 = root.join("Program Files (x86)");
        let custom = root.join("Custom").join("Zulu");
        let alpha = programs.join("Alpha");
        let beta = x86.join("Beta");
        let nested = programs.join("Vendor").join("Nested");
        for dir in [&custom, &alpha, &beta, &nested] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("terminal64.exe"), []).unwrap();
        }
        fs::create_dir_all(programs.join("Fake").join("terminal64.exe")).unwrap();
        for (name, bytes) in [
            ("custom", utf16le(custom.to_str().unwrap())),
            ("duplicate", alpha.to_str().unwrap().as_bytes().to_vec()),
            ("stale", utf16le(root.join("Missing").to_str().unwrap())),
            ("broken", vec![0xff, 0xfe, 1]),
        ] {
            let dir = data.join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("origin.txt"), bytes).unwrap();
        }

        // On Windows the origin and the scan now spell the same path with
        // different separators. They must still produce the same account key.
        let alternate = PathBuf::from(format!("{}/Program Files", root.display()));
        let all = discover_in(Some(&data), &[&alternate, &x86]);
        let without_appdata = discover_in(None, &[&programs, &x86]);
        fs::remove_dir_all(&root).unwrap();

        let expected =
            [(&alpha, "Alpha"), (&beta, "Beta"), (&custom, "Zulu")].map(|(dir, label)| {
                TerminalRef::new(dir.join("terminal64.exe").to_str().unwrap(), label, false)
            });
        assert_eq!(all, expected);
        assert_eq!(without_appdata, expected[..2]);
    }
}
