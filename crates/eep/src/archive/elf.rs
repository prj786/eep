//! Which libraries a program needs, read from its file — never by running
//! it (`ldd` may run the program it is asked about) — and which of them
//! this computer does not have.

use std::collections::BTreeSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const DT_NULL: i64 = 0;
const DT_NEEDED: i64 = 1;
const DT_STRTAB: i64 = 5;
/// Dynamic entries read at most (a real program has a few dozen).
const MAX_DYNAMIC: usize = 4096;
/// The longest library name read.
const MAX_NAME: usize = 255;

/// An ELF file (any kind): the first four bytes say so.
pub fn is_elf(file: &Path) -> bool {
    let mut head = [0u8; 4];
    std::fs::File::open(file)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok()
        && head == *b"\x7fELF"
}

/// The libraries a 64-bit little-endian ELF program names (`DT_NEEDED`),
/// in its order. Anything else (a script, a 32-bit or big-endian file, a
/// broken one) names none: the check is a help, not a gate.
pub fn needed(file: &Path) -> Vec<String> {
    read_needed(file).unwrap_or_default()
}

fn read_needed(file: &Path) -> Option<Vec<String>> {
    let mut f = std::fs::File::open(file).ok()?;
    let mut eh = [0u8; 64];
    f.read_exact(&mut eh).ok()?;
    // ELF, 64-bit, little-endian
    if eh[..4] != *b"\x7fELF" || eh[4] != 2 || eh[5] != 1 {
        return None;
    }
    let u16_at = |b: &[u8], o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    let u32_at = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap_or([0; 4]));
    let u64_at = |b: &[u8], o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or([0; 8]));
    let phoff = u64_at(&eh, 0x20);
    let phentsize = usize::from(u16_at(&eh, 0x36));
    let phnum = usize::from(u16_at(&eh, 0x38));
    if phentsize < 56 || phnum == 0 || phnum > 512 {
        return None;
    }
    let mut ph = vec![0u8; phentsize * phnum];
    f.seek(SeekFrom::Start(phoff)).ok()?;
    f.read_exact(&mut ph).ok()?;
    // (vaddr, offset, filesz) of each loaded segment; the dynamic section
    let mut loads: Vec<(u64, u64, u64)> = Vec::new();
    let mut dynamic: Option<(u64, u64)> = None;
    for i in 0..phnum {
        let h = &ph[i * phentsize..(i + 1) * phentsize];
        let (p_type, offset, vaddr, filesz) =
            (u32_at(h, 0), u64_at(h, 8), u64_at(h, 16), u64_at(h, 32));
        match p_type {
            PT_LOAD => loads.push((vaddr, offset, filesz)),
            PT_DYNAMIC => dynamic = Some((offset, filesz)),
            _ => {}
        }
    }
    // a static program needs nothing
    let Some((dyn_off, dyn_size)) = dynamic else {
        return Some(Vec::new());
    };
    let count = usize::try_from(dyn_size / 16).ok()?.min(MAX_DYNAMIC);
    let mut dy = vec![0u8; count * 16];
    f.seek(SeekFrom::Start(dyn_off)).ok()?;
    f.read_exact(&mut dy).ok()?;
    let mut names: Vec<u64> = Vec::new();
    let mut strtab: Option<u64> = None;
    for i in 0..count {
        let tag = i64::from_le_bytes(dy[i * 16..i * 16 + 8].try_into().ok()?);
        let val = u64_at(&dy, i * 16 + 8);
        match tag {
            DT_NULL => break,
            DT_NEEDED => names.push(val),
            DT_STRTAB => strtab = Some(val),
            _ => {}
        }
    }
    // the string table's address, where it is in the file
    let strtab = strtab?;
    let base = loads
        .iter()
        .find(|(vaddr, _, size)| strtab >= *vaddr && strtab < vaddr + size)
        .map(|(vaddr, offset, _)| strtab - vaddr + offset)?;
    let mut out = Vec::new();
    for n in names {
        f.seek(SeekFrom::Start(base.checked_add(n)?)).ok()?;
        let mut buf = vec![0u8; MAX_NAME + 1];
        let got = f.read(&mut buf).ok()?;
        let end = buf[..got].iter().position(|&b| b == 0)?;
        let name = std::str::from_utf8(&buf[..end]).ok()?;
        if !name.is_empty() && !name.contains('/') {
            out.push(name.to_owned());
        }
    }
    Some(out)
}

/// The libraries this computer has, by file name: what the dynamic loader
/// knows (`ldconfig -p`). `None` when that cannot be asked.
pub fn system_libraries() -> Option<BTreeSet<String>> {
    let ask = |prog: &str| {
        std::process::Command::new(prog)
            .arg("-p")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
    };
    let out = ask("ldconfig").or_else(|| ask("/usr/bin/ldconfig"))?;
    Some(parse_ldconfig(&String::from_utf8_lossy(&out.stdout)))
}

/// `\tlibc.so.6 (libc6,x86-64) => /usr/lib/libc.so.6` → `libc.so.6`.
/// 64-bit libraries only (the programs checked are).
pub fn parse_ldconfig(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter(|l| l.starts_with(['\t', ' ']))
        .filter(|l| l.contains("x86-64") || l.contains("AArch64") || l.contains("64bit"))
        .filter_map(|l| l.split_whitespace().next())
        .map(str::to_owned)
        .collect()
}

/// The package of Arch's repositories that has `library`, asked of
/// pacman's own package lists — no root, no network. First what packages
/// say they bring (`libgtk-3.so=0-64`); many don't (nss, the X libraries,
/// mesa), so then libraries everybody knows, then the library's own name
/// (`libX11.so.6` → `libx11`, `libnss3.so` → `nss`) — each only when such a
/// package exists. `None` when nothing fits.
pub fn package_for(library: &str) -> Option<String> {
    if let Some(p) = provides_name(library).and_then(|n| provider(&n)) {
        return Some(p);
    }
    KNOWN
        .iter()
        .find(|(l, _)| *l == library)
        .map(|(_, p)| (*p).to_owned())
        .into_iter()
        .chain(guesses(library))
        .find(|p| provider(p).as_deref() == Some(p.as_str()))
}

/// Libraries whose package neither says so nor has their name.
const KNOWN: [(&str, &str); 14] = [
    ("libsmime3.so", "nss"),
    ("libssl3.so", "nss"),
    ("libnssutil3.so", "nss"),
    ("libnss3.so", "nss"),
    ("libnspr4.so", "nspr"),
    ("libplc4.so", "nspr"),
    ("libplds4.so", "nspr"),
    ("libgbm.so.1", "mesa"),
    ("libGL.so.1", "libglvnd"),
    ("libEGL.so.1", "libglvnd"),
    ("libGLX.so.0", "libglvnd"),
    ("libOpenGL.so.0", "libglvnd"),
    ("libvulkan.so.1", "vulkan-icd-loader"),
    ("libappindicator3.so.1", "libappindicator-gtk3"),
];

/// Package names a library's own name suggests: `libXcomposite.so.1` →
/// `libxcomposite`, `xcomposite`; `libnspr4.so` → … `nspr`.
pub fn guesses(library: &str) -> Vec<String> {
    let Some(core) = library
        .strip_prefix("lib")
        .and_then(|r| r.split(".so").next())
        .filter(|c| !c.is_empty())
    else {
        return Vec::new();
    };
    let core = core.to_ascii_lowercase();
    let bare = core.trim_end_matches(|c: char| c.is_ascii_digit() || c == '-');
    let mut out: Vec<String> = Vec::new();
    for g in [
        format!("lib{core}"),
        core.clone(),
        bare.to_owned(),
        format!("lib{bare}"),
    ] {
        if !g.is_empty()
            && g.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"@._+-".contains(&b))
            && !out.contains(&g)
        {
            out.push(g);
        }
    }
    out
}

/// The package pacman would install for `target` (a name, or what a
/// package provides), by itself: `-dd` leaves its dependencies out.
fn provider(target: &str) -> Option<String> {
    let out = std::process::Command::new("pacman")
        .args(["-Sddp", "--print-format", "%n", "--", target])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .map(str::to_owned)
        .filter(|p| {
            p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"@._+-".contains(&b))
        })
}

/// `libgtk-3.so.0` → `libgtk-3.so=0-64`: how Arch's packages name the
/// libraries they bring. A library with no version after `.so` has no
/// such name.
pub fn provides_name(library: &str) -> Option<String> {
    let at = library.find(".so.")?;
    let (stem, version) = (&library[..at + 3], &library[at + 4..]);
    let plain = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
    };
    (plain(stem) && plain(version)).then(|| format!("{stem}={version}-64"))
}
