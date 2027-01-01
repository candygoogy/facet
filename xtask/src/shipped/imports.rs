//! Import directories in the x64 PE32+ images the installer accepts. Inspect
//! delay-load descriptors too: Core uses /DELAYLOAD. Never load the image.

const NETWORK: &[&str] = &[
    "winhttp",
    "wininet",
    "ws2_32",
    "wsock32",
    "mswsock",
    "dnsapi",
    "urlmon",
    "websocket",
    "httpapi",
    "winhttpcom",
    "wininetlui",
    "iphlpapi",
    "wldap32",
    "rasapi32",
    "webservices",
    "winrnr",
    "mswsosp",
    "quic",
    "msquic",
    "libcurl",
];

/// Check both normal and delay-load PE imports of a program that must stay offline.
pub fn check(name: &str, bytes: &[u8]) -> Result<(), String> {
    let libraries =
        imports(bytes).ok_or_else(|| format!("{name}: invalid PE import directories"))?;
    for library in libraries {
        let lower = library.to_ascii_lowercase();
        let base = lower.rsplit(['/', '\\']).next().unwrap_or_default();
        let dll = base.strip_suffix(".dll").unwrap_or(base);
        if NETWORK.contains(&dll)
            || dll.starts_with("api-ms-win-net-")
            || dll.starts_with("ext-ms-win-wininet-")
            || dll.starts_with("ext-ms-win-winhttp-")
            || dll.starts_with("libcurl-")
        {
            return Err(format!("{name} imports networking library {library}"));
        }
    }
    Ok(())
}

fn word(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?) as usize)
}

fn dword(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize)
}

fn imports(bytes: &[u8]) -> Option<Vec<&str>> {
    let pe = bytes.get(dword(bytes, 0x3c)?..)?;
    if !bytes.starts_with(b"MZ") || !pe.starts_with(b"PE\0\0\x64\x86") {
        return None;
    }
    let end = 24 + word(pe, 20)?;
    let optional = pe.get(24..end)?;
    if word(optional, 0)? != 0x20b || dword(optional, 108)? < 14 {
        return None;
    }
    let sections = pe.get(end..end + 40 * word(pe, 6)?)?;
    // Relative virtual address to bytes in that section on disk.
    let resolve = |rva: usize| {
        sections.as_chunks::<40>().0.iter().find_map(|s| {
            let offset = rva.checked_sub(dword(s, 12)?)?;
            let start = dword(s, 20)?;
            let raw = dword(s, 16)?;
            (offset < raw).then_some(())?;
            bytes.get(start + offset..start + raw)
        })
    };
    let mut names = Vec::new();
    for (index, stride, name_at) in [(1, 20, 12), (13, 32, 4)] {
        let entry = 112 + index * 8;
        let (rva, size) = (dword(optional, entry)?, dword(optional, entry + 4)?);
        if index == 13 && (rva, size) == (0, 0) {
            continue;
        }
        let mut table = resolve(rva)?.get(..size)?.chunks_exact(stride);
        loop {
            let descriptor = table.next()?;
            if descriptor.iter().all(|&b| b == 0) {
                break;
            }
            if index == 13 && dword(descriptor, 0)? != 1 {
                return None; // PE32+ delay imports must use RVAs.
            }
            let name = resolve(dword(descriptor, name_at)?)?;
            let end = name.iter().position(|&b| b == 0)?;
            if end == 0 || !name[..end].is_ascii() {
                return None;
            }
            names.push(std::str::from_utf8(&name[..end]).ok()?);
        }
    }
    (!names.is_empty()).then_some(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_direct_and_delay_imports_but_ignores_unreferenced_strings() {
        let mut b = [0; 1024];
        b[..2].copy_from_slice(b"MZ");
        b[0x3c] = 64;
        b[64..70].copy_from_slice(b"PE\0\0\x64\x86");
        b[70] = 1;
        b[84] = 240;
        b[88..90].copy_from_slice(&0x20bu16.to_le_bytes());
        b[88 + 108] = 16;
        let mut set = |at, value: u32| b[at..at + 4].copy_from_slice(&value.to_le_bytes());
        set(88 + 120, 0x1000);
        set(88 + 124, 40);
        set(88 + 216, 0x1040);
        set(88 + 220, 64);
        set(328 + 12, 0x1000);
        set(328 + 16, 512);
        set(328 + 20, 512);
        set(512 + 12, 0x1080);
        set(576, 1);
        set(576 + 4, 0x1080);
        b[640..652].copy_from_slice(b"kernel32.dll");
        b[672..683].copy_from_slice(b"WiNhTtP.dLl");
        assert_eq!(check("facet", &b), Ok(()));
        for offset in [524, 580] {
            b[offset] = 0xa0;
            assert_eq!(
                check("facet", &b),
                Err("facet imports networking library WiNhTtP.dLl".into())
            );
            b[offset] = 0x80;
        }
        assert!(check("facet", &b[..670]).is_err());
    }
}
