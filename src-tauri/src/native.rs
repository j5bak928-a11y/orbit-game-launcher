//! Orbit's local game and operating-system operations.
//! The database owns session records. This module owns only process handles and
//! reports completed sessions/checkpoints for the database to persist.
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, DirEntry};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const MAX_ENTRIES: usize = 6_000;
const MAX_ROOTS: usize = 64;
const MANIFEST_BYTES: u64 = 3 * 1024 * 1024;
const MAX_SESSIONS: usize = 128;
const MAX_STORE_RECORDS: usize = 2_048;

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn safe_text(text: &str, limit: usize) -> bool {
    !text.trim().is_empty() && text.len() <= limit && !text.chars().any(char::is_control)
}

fn require_absolute_file(text: &str) -> Result<PathBuf, String> {
    if !safe_text(text, 4_000) {
        return Err("Choose an executable file on this computer.".into());
    }
    let path = PathBuf::from(text);
    if !path.is_absolute() {
        return Err("Executable path must be absolute.".into());
    }
    if !path.is_file() {
        return Err(
            "The game executable was not found. Check whether the drive is connected.".into(),
        );
    }
    #[cfg(windows)]
    if !matches!(extension(&path).as_str(), "exe" | "com") {
        return Err("Choose a Windows executable (.exe or .com).".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::metadata(&path)
            .map_err(|e| e.to_string())?
            .permissions()
            .mode()
            & 0o111
            == 0
        {
            return Err("Selected file is not marked executable.".into());
        }
    }
    Ok(path)
}

fn extension(file: &Path) -> String {
    file.extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn filename(file: &Path) -> String {
    file.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string()
}

fn clean_name(value: &str) -> String {
    value
        .replace(['_', '-'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(140)
        .collect()
}

fn normalized_name(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

pub(crate) fn known_game(value: &str) -> Option<&'static str> {
    let needle = normalized_name(value);
    const CATALOG: &[(&str, &[&str])] = &[
        (
            "Call of Duty: Modern Warfare 4",
            &[
                "callofdutymodernwarfare4",
                "modernwarfare4",
                "codmodernwarfare4",
                "codmw4",
                "cod26cod",
            ],
        ),
        (
            "Hearts of Iron IV",
            &["hoi4", "heartsofiron4", "heartsofironiv"],
        ),
        (
            "Europa Universalis IV",
            &["eu4", "europauniversalis4", "europauniversalisiv"],
        ),
        (
            "Crusader Kings III",
            &["ck3", "crusaderkings3", "crusaderkingsiii"],
        ),
        (
            "Crusader Kings II",
            &["ck2", "crusaderkings2", "crusaderkingsii"],
        ),
        ("Victoria 3", &["vic3", "victoria3", "vicky3"]),
        ("Stellaris", &["stellaris"]),
        ("Cities: Skylines", &["citiesskylines", "cities1"]),
        ("Cities: Skylines II", &["citiesskylines2", "cities2"]),
        (
            "Grand Theft Auto V",
            &["gta5", "gtav", "grandtheftauto5", "grandtheftautov"],
        ),
        (
            "Grand Theft Auto IV",
            &["gta4", "gtaiv", "grandtheftauto4", "grandtheftautoiv"],
        ),
        ("Red Dead Redemption 2", &["rdr2", "reddeadredemption2"]),
        ("Cyberpunk 2077", &["cyberpunk2077"]),
        (
            "The Witcher 3: Wild Hunt",
            &["witcher3", "thewitcher3", "witcher3wildhunt"],
        ),
        ("Baldur’s Gate 3", &["bg3", "baldursgate3"]),
        ("Elden Ring", &["eldenring"]),
        ("Hollow Knight", &["hollowknight"]),
        (
            "Hollow Knight: Silksong",
            &["silksong", "hollowknightsilksong"],
        ),
        ("RimWorld", &["rimworld", "rimworldwin64"]),
        ("Factorio", &["factorio"]),
        ("Terraria", &["terraria"]),
        ("Stardew Valley", &["stardewvalley"]),
        ("Valheim", &["valheim"]),
        (
            "Project Zomboid",
            &["projectzomboid", "zomboid64", "zomboid"],
        ),
        (
            "Mount & Blade II: Bannerlord",
            &["bannerlord", "mountblade2bannerlord"],
        ),
        ("The Sims 4", &["ts4", "thesims4"]),
        ("Counter-Strike 2", &["cs2", "counterstrike2"]),
        ("Dota 2", &["dota2"]),
        ("Rocket League", &["rocketleague"]),
        ("Fortnite", &["fortnite", "fortniteclient", "fortnitegame"]),
        (
            "Kingdom Come: Deliverance",
            &["kingdomcome", "kingdomcomedeliverance"],
        ),
    ];
    CATALOG
        .iter()
        .find(|(title, aliases)| {
            normalized_name(title) == needle || aliases.contains(&needle.as_str())
        })
        .map(|(title, _)| *title)
}

fn sensible_product_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    valid_title(name)
        && name.chars().count() >= 3
        && !generic_game_label(name)
        && ![
            "microsoft",
            "windows",
            "unity",
            "unreal engine",
            "electron",
            "game engine",
            "product name",
            "unknown",
        ]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

/// Unreal's bootstrap and shipping binaries describe the runtime, not the
/// installed game's identity. These are also directory components that should
/// never outrank an actual product folder.
fn generic_game_label(value: &str) -> bool {
    matches!(
        normalized_name(value).as_str(),
        "" | "game"
            | "gamewin32shipping"
            | "gamewin64shipping"
            | "bootstrappackagedgame"
            | "bootstrapper"
            | "bootstrap"
            | "launcher"
            | "launch"
            | "start"
            | "play"
            | "run"
            | "shipping"
            | "win32shipping"
            | "win64shipping"
            | "unityplayer"
            | "unrealengine"
            | "unreal"
            | "ue4game"
            | "ue5game"
            | "application"
            | "program"
            | "project"
            | "setup"
            | "install"
            | "binaries"
            | "bin"
            | "win32"
            | "win64"
            | "x64"
            | "x86"
            | "x8664"
            | "engine"
            | "content"
            | "retail"
            | "release"
            | "windows"
            | "games"
            | "gamefiles"
            | "downloads"
            | "desktop"
            | "documents"
            | "users"
            | "programfiles"
            | "programfilesx86"
            | "steamapps"
            | "common"
            | "redist"
            | "prerequisites"
    )
}

fn without_shipping_suffix(value: &str) -> &str {
    let lower = value.to_ascii_lowercase();
    for suffix in [
        "-win64-shipping",
        "_win64_shipping",
        "-win32-shipping",
        "_win32_shipping",
        "-shipping",
        "_shipping",
    ] {
        if lower.ends_with(suffix) {
            return value[..value.len() - suffix.len()].trim_end_matches(['-', '_', ' ']);
        }
    }
    value
}

/// Strip well-known distribution labels, not arbitrary words such as "Games"
/// which may legitimately be part of a game's title.
fn clean_product_folder(value: &str) -> Option<String> {
    let mut label = value.trim();
    for marker in [
        "-steamrip.com",
        "_steamrip.com",
        "-ankergames",
        "_ankergames",
        "-steamunlocked.net",
        "_steamunlocked.net",
        "-gog-games.com",
        "-fitgirl-repacks",
        "-fitgirl-repack",
        "-dodi-repacks",
        "-dodi-repack",
        "-elamigos",
        "-skidrow",
        "-tenoke",
    ] {
        let lowercase = label.to_ascii_lowercase();
        if lowercase.ends_with(marker) {
            label = label[..label.len() - marker.len()].trim_end_matches(['-', '_', '.', ' ']);
            break;
        }
    }
    // Other suffixes that look like download-site domains are not game names.
    // Only remove a trailing hyphen/underscore-delimited domain.
    if let Some(index) = label.rfind(['-', '_']) {
        let suffix = &label[index + 1..];
        let lower = suffix.to_ascii_lowercase();
        if [".com", ".net", ".org", ".to"]
            .iter()
            .any(|tld| lower.ends_with(tld))
            && suffix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.')
        {
            label = label[..index].trim_end_matches(['-', '_', '.', ' ']);
        }
    }
    // Strip trailing packaging/version tags (e.g. "v0.3.4f8", "Build 12345",
    // "[Portable]", "(Early Access)") without altering game numbers like "Schedule 1".
    let mut trimmed = label.to_string();
    loop {
        let next = strip_trailing_release_tag(&trimmed);
        if next.len() == trimmed.len() {
            break;
        }
        trimmed = next;
    }
    let cleaned = clean_name(&trimmed);
    (!generic_game_label(&cleaned) && valid_title(&cleaned) && cleaned.chars().count() >= 3)
        .then_some(cleaned)
}

fn is_version_token(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix('v') else {
        return false;
    };
    let rest = rest.strip_prefix('.').unwrap_or(rest);
    rest.as_bytes().first().is_some_and(u8::is_ascii_digit)
        && rest.contains('.')
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn is_packaging_tag(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    if is_version_token(&lower) {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("build") {
        let rest = rest.trim_start_matches([' ', '.', '-', '_']);
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return true;
        }
    }
    matches!(
        lower.as_str(),
        "pc" | "portable"
            | "repack"
            | "early access"
            | "early-access"
            | "early_access"
            | "win64"
            | "win32"
            | "x64"
            | "x86"
            | "64-bit"
            | "64bit"
            | "32-bit"
            | "32bit"
            | "gog"
            | "steam"
            | "fitgirl"
            | "dodi"
            | "steamrip"
            | "online-fix"
            | "online fix"
            | "multiplayer"
    )
}

fn strip_trailing_release_tag(value: &str) -> String {
    let trimmed = value.trim_end_matches([' ', '-', '_', '.']);
    for (open, close) in [('(', ')'), ('[', ']')] {
        if let Some(inner_end) = trimmed.strip_suffix(close) {
            if let Some(open_idx) = inner_end.rfind(open) {
                let inner = &inner_end[open_idx + 1..];
                if is_packaging_tag(inner) {
                    let prefix = inner_end[..open_idx].trim_end_matches([' ', '-', '_', '.']);
                    if prefix.chars().count() >= 3 {
                        return prefix.to_string();
                    }
                }
            }
        }
    }
    let sep_idx = trimmed.rfind([' ', '-', '_']);
    if let Some(idx) = sep_idx {
        let tail = &trimmed[idx + 1..];
        let prefix = trimmed[..idx].trim_end_matches([' ', '-', '_', '.']);
        if prefix.chars().count() >= 3 && is_version_token(tail) {
            return prefix.to_string();
        }
        if prefix.chars().count() >= 3
            && tail.bytes().all(|b| b.is_ascii_digit())
            && !tail.is_empty()
        {
            if let Some(build_sep) = prefix.rfind([' ', '-', '_']) {
                if prefix[build_sep + 1..].eq_ignore_ascii_case("build") {
                    let before = prefix[..build_sep].trim_end_matches([' ', '-', '_', '.']);
                    if before.chars().count() >= 3 {
                        return before.to_string();
                    }
                }
            }
        }
    }
    trimmed.to_string()
}

fn title_contains_stem(title: &str, stem: &str) -> bool {
    let stem = normalized_name(stem);
    if stem.len() < 3 {
        return false;
    }
    let title = normalized_name(title);
    title.contains(&stem) || (title.starts_with("assassinscreed") && stem.starts_with("ac"))
}

/// Pure identity heuristic, separate from file validation and OS metadata I/O,
/// so Unreal layouts and unpacked-folder names can be regression tested.
/// Returns (display name, suggestion, evidence source).
fn game_file_title(file: &Path, product: Option<&str>) -> (String, String, &'static str) {
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let shortened = without_shipping_suffix(stem);
    let executable_title = clean_product_folder(shortened);
    let shipping_binary = shortened != stem;
    let mut folders = Vec::new();
    let mut parent = file.parent();
    // Win64 -> Binaries -> <game> and nested UE5 engine layouts fit within
    // five ancestors. Stop at a filesystem root; do not use generic folders.
    for _ in 0..5 {
        let Some(dir) = parent else {
            break;
        };
        let folder = filename(dir);
        // Directory names above the game installation are not product
        // evidence. In particular, never turn a Windows account name into
        // the title of a generic Unreal bootstrap executable.
        let boundary = matches!(
            normalized_name(&folder).as_str(),
            "downloads"
                | "desktop"
                | "documents"
                | "users"
                | "games"
                | "steamapps"
                | "common"
                | "programfiles"
                | "programfilesx86"
                | "appdata"
                | "local"
                | "roaming"
                | "temp"
                | "tmp"
        );
        let profile_root = dir
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| normalized_name(&name.to_string_lossy()) == "users");
        if boundary || profile_root {
            break;
        }
        if let Some(title) = clean_product_folder(&folder) {
            folders.push(title);
        }
        parent = dir.parent();
    }
    // Prefer a richer title from a containing folder if it includes the short
    // executable identity (Creed.exe -> Assassin's Creed Mirage), even when
    // another nested folder has just "Creed".
    let ambiguous_folder = executable_title.is_none()
        && folders.first().is_some_and(|closest| {
            folders
                .iter()
                .skip(1)
                .any(|outer| normalized_name(outer) != normalized_name(closest))
        });
    let folder_title = if let Some(exe) = executable_title.as_deref() {
        // A short executable such as Creed.exe can justify a more specific
        // enclosing title. Do not prefer longer unrelated ancestor folders.
        folders
            .iter()
            .filter(|name| title_contains_stem(name, exe))
            .max_by_key(|name| name.chars().count())
            .or_else(|| folders.first())
            .cloned()
    } else {
        // For generic Unreal binaries prefer an expanded display title when
        // an enclosing directory is the same name with word separators.
        // Never promote an unrelated (possibly temporary) parent directory
        // into a game title. Distinct nested names remain unverified instead.
        folders.first().map(|closest| {
            folders
                .iter()
                .skip(1)
                .filter(|outer| normalized_name(outer) == normalized_name(closest))
                .max_by_key(|outer| outer.chars().count())
                .cloned()
                .unwrap_or_else(|| closest.clone())
        })
    };
    let fallback = match (&executable_title, &folder_title) {
        (None, Some(folder)) => folder.clone(),
        (Some(_), Some(folder)) if shipping_binary => folder.clone(),
        (Some(exe), Some(folder))
            if title_contains_stem(folder, exe) && folder.chars().count() > exe.chars().count() =>
        {
            folder.clone()
        }
        (Some(exe), _) => exe.clone(),
        (None, None) => "Untitled game".to_string(),
    };
    if let Some(known) = known_game(stem).or_else(|| known_game(shortened)) {
        return (known.to_string(), fallback, "executable");
    }
    let product = product
        .filter(|name| sensible_product_name(name))
        .and_then(clean_product_folder);
    if let Some(known) = product.as_deref().and_then(known_game) {
        return (known.to_string(), fallback, "metadata");
    }
    for folder in &folders {
        if let Some(known) = known_game(folder) {
            return (known.to_string(), fallback, "folder");
        }
    }
    if let Some(product) = product {
        // VersionInfo may contain just an internal project codename, even
        // when a more complete game name is visible in an enclosing folder.
        if let Some(folder) = &folder_title {
            if title_contains_stem(folder, &product)
                && folder.chars().count() > product.chars().count()
            {
                return (folder.clone(), fallback, "folder");
            }
        }
        return (product, fallback, "metadata");
    }
    let kind = if ambiguous_folder {
        "folder-unverified"
    } else if folder_title.as_deref() == Some(fallback.as_str()) {
        "folder"
    } else {
        "filename"
    };
    (fallback.clone(), fallback, kind)
}

#[cfg(windows)]
fn read_windows_product_name(file: &Path) -> Option<String> {
    use std::ffi::c_void;
    #[link(name = "version")]
    extern "system" {
        fn GetFileVersionInfoSizeW(file: *const u16, handle: *mut u32) -> u32;
        fn GetFileVersionInfoW(
            file: *const u16,
            handle: u32,
            length: u32,
            data: *mut c_void,
        ) -> i32;
        fn VerQueryValueW(
            data: *const c_void,
            key: *const u16,
            result: *mut *mut c_void,
            length: *mut u32,
        ) -> i32;
    }
    if extension(file) != "exe" {
        return None;
    }
    let path = wide(file.as_os_str());
    let size = unsafe { GetFileVersionInfoSizeW(path.as_ptr(), std::ptr::null_mut()) };
    if size == 0 || size > 1024 * 1024 {
        return None;
    }
    let mut bytes = vec![0_u8; size as usize];
    if unsafe { GetFileVersionInfoW(path.as_ptr(), 0, size, bytes.as_mut_ptr().cast()) } == 0 {
        return None;
    }
    let query = wide(std::ffi::OsStr::new(r"\VarFileInfo\Translation"));
    let mut address: *mut c_void = std::ptr::null_mut();
    let mut length = 0_u32;
    let mut translations = vec![(0x0409_u16, 0x04B0_u16), (0x0409, 0x04E4)];
    if unsafe {
        VerQueryValueW(
            bytes.as_ptr().cast(),
            query.as_ptr(),
            &mut address,
            &mut length,
        )
    } != 0
        && length >= 4
        && !address.is_null()
    {
        let offset = (address as usize).checked_sub(bytes.as_ptr() as usize)?;
        if offset.checked_add(4)? <= bytes.len() {
            let language = u16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
            let codepage = u16::from_le_bytes([bytes[offset + 2], bytes[offset + 3]]);
            translations.insert(0, (language, codepage));
        }
    }
    for (language, codepage) in translations {
        let key = wide(std::ffi::OsStr::new(&format!(
            r"\StringFileInfo\{language:04X}{codepage:04X}\ProductName"
        )));
        address = std::ptr::null_mut();
        length = 0;
        if unsafe {
            VerQueryValueW(
                bytes.as_ptr().cast(),
                key.as_ptr(),
                &mut address,
                &mut length,
            )
        } == 0
            || length == 0
            || length > 512
            || address.is_null()
        {
            continue;
        }
        let Some(offset) = (address as usize).checked_sub(bytes.as_ptr() as usize) else {
            continue;
        };
        if offset
            .checked_add(length as usize * 2)
            .is_none_or(|end| end > bytes.len())
        {
            continue;
        }
        let utf16 = bytes[offset..offset + length as usize * 2]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .take_while(|u| *u != 0)
            .collect::<Vec<_>>();
        if let Ok(name) = String::from_utf16(&utf16) {
            let name = clean_name(&name);
            if sensible_product_name(&name) {
                return Some(name);
            }
        }
    }
    None
}

#[cfg(not(windows))]
fn read_windows_product_name(_file: &Path) -> Option<String> {
    None
}

fn valid_title(value: &str) -> bool {
    safe_text(value, 560) && value.chars().count() <= 140
}

fn valid_app_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && value
            .bytes()
            .enumerate()
            .all(|(i, c)| c.is_ascii_alphanumeric() || (i > 0 && matches!(c, b'_' | b'.' | b'-')))
}

fn ignored_executable(file: &Path) -> bool {
    let stem = file
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if stem.is_empty() {
        return true;
    }
    // Installer/launcher helpers can remain alive after the real game exits.
    // Never treat their presence alone as proof of an active game session.
    if stem == "launchgame"
        || stem.ends_with("launcher")
        || stem.ends_with("launcher64")
        || stem.ends_with("_eac")
        || stem.ends_with("-eac")
    {
        return true;
    }
    [
        "unins",
        "uninstall",
        "setup",
        "install",
        "crash",
        "update",
        "updater",
        "bootstrap",
        "vcredist",
        "vc_redist",
        "dxsetup",
        "redist",
        "eac",
        "easyanticheat",
        "eos",
        "repair",
        "launcherinstaller",
        "ue4prereq",
    ]
    .iter()
    .any(|prefix| stem.starts_with(prefix))
        || [
            "helper",
            "service",
            "dedicatedserver",
            "benchmark",
            "configtool",
        ]
        .iter()
        .any(|fragment| stem.contains(fragment))
}

fn ignored_dir(path: &Path) -> bool {
    let value = filename(path).to_ascii_lowercase();
    [
        "node_modules",
        ".git",
        "__pycache__",
        "redist",
        "redistributables",
        "_commonredist",
        "engine",
        "plugins",
        "content",
        "data",
        "assets",
        "support",
        "prerequisites",
        "system32",
        "tools",
        "installers",
        "directx",
        "easyanticheat",
        "crashreporter",
        "documentation",
    ]
    .contains(&value.as_str())
}

fn binary_dir(path: &Path) -> bool {
    [
        "bin",
        "binaries",
        "win64",
        "win32",
        "x64",
        "x86",
        "game",
        "gamefiles",
        "retail",
        "release",
        "shipping",
        "client",
    ]
    .contains(&filename(path).to_ascii_lowercase().as_str())
}

fn add_root(roots: &mut Vec<PathBuf>, path: PathBuf) {
    if roots.len() >= MAX_ROOTS || !path.is_absolute() || roots.iter().any(|p| same_path(p, &path))
    {
        return;
    }
    roots.push(path);
}

fn same_path(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

fn entries_at(dir: &Path, budget: usize) -> Result<(Vec<DirEntry>, bool), String> {
    let mut entries = Vec::new();
    let mut truncated = false;
    for item in fs::read_dir(dir).map_err(|e| e.to_string())? {
        if entries.len() >= budget {
            truncated = true;
            break;
        }
        entries.push(item.map_err(|e| e.to_string())?);
    }
    Ok((entries, truncated))
}

fn small_text(file: &Path) -> Result<String, String> {
    let bytes = crate::files::read_regular_bounded(file, MANIFEST_BYTES)?;
    String::from_utf8(bytes).map_err(|_| "Manifest is not UTF-8".into())
}

/// Check containment against resolved paths and return the original joined path
/// so existing launch paths retain their spelling. This check is point-in-time.
fn contained_file(root: &Path, relative: &str) -> Option<PathBuf> {
    if !safe_text(relative, 4_000) {
        return None;
    }
    let normalized = relative.replace('\\', "/");
    let path = Path::new(&normalized);
    if path.is_absolute()
        || normalized.starts_with('/')
        || normalized.contains(':')
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
    let candidate = root.join(path);
    let base = fs::canonicalize(root).ok()?;
    let actual = fs::canonicalize(&candidate).ok()?;
    if actual.starts_with(&base) && actual != base && actual.is_file() {
        Some(candidate)
    } else {
        None
    }
}

fn safe_installed_dir(dir: &str) -> Option<PathBuf> {
    if !safe_text(dir, 4_000) {
        return None;
    }
    let path = PathBuf::from(dir);
    if path.is_absolute() && path.is_dir() {
        Some(path)
    } else {
        None
    }
}

fn score_executable(file: &Path, title: &str, owner: &Path, depth: usize) -> i32 {
    if ignored_executable(file) {
        return -1000;
    }
    let simple = |text: &str| {
        text.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let name = simple(file.file_stem().and_then(|s| s.to_str()).unwrap_or(""));
    let title = simple(title);
    let folder = simple(&filename(owner));
    let mut score = 20 - (depth as i32 * 8);
    if name == title && !name.is_empty() {
        score += 150;
    }
    if name == folder && !name.is_empty() {
        score += 120;
    }
    if name.len() >= 3 && title.contains(&name) {
        score += 80;
    }
    if name.len() >= 3 && folder.contains(&name) {
        score += 60;
    }
    if !title.is_empty() && name.contains(&title) {
        score += 95;
    }
    if name.contains("launcher")
        || name.contains("helper")
        || name.contains("config")
        || name.contains("editor")
    {
        score -= 45;
    }
    if name.ends_with("shipping") || name.ends_with("win64") {
        score -= 12;
    }
    score
}

fn scan_folder(root: &Path, max_entries: usize, max_depth: usize) -> (Vec<Value>, Vec<String>) {
    let mut games = Vec::new();
    let mut warnings = Vec::new();
    if !root.is_absolute() || !root.is_dir() {
        return (
            games,
            vec![format!("Folder unavailable: {}", root.display())],
        );
    }
    let mut queue = VecDeque::new();
    queue.push_back((root.to_path_buf(), 0_usize));
    let mut groups: HashMap<PathBuf, Vec<(PathBuf, i32)>> = HashMap::new();
    let mut checked = 0_usize;
    let mut truncated = false;
    while let Some((dir, depth)) = queue.pop_front() {
        if checked >= max_entries {
            truncated = true;
            break;
        }
        let (items, excess) = match entries_at(&dir, max_entries - checked) {
            Ok(items) => items,
            Err(error) => {
                warnings.push(format!("Cannot read {}: {}", dir.display(), error));
                continue;
            }
        };
        checked += items.len();
        truncated |= excess;
        for item in items {
            let file = item.path();
            let kind = match item.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir()
                && depth < max_depth
                && !ignored_dir(&file)
                && (depth < 2 || binary_dir(&file))
            {
                queue.push_back((file, depth + 1));
            } else if kind.is_file() && extension(&file) == "exe" {
                let mut owner = dir.clone();
                while owner != root && binary_dir(&owner) {
                    owner = owner.parent().unwrap_or(root).to_path_buf();
                }
                let score = score_executable(&file, &filename(&owner), &owner, depth);
                if score >= 0 {
                    groups.entry(owner).or_default().push((file, score));
                }
            }
        }
    }
    for (owner, mut candidates) in groups {
        candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        if owner == root {
            let recognized = candidates
                .iter()
                .filter_map(|(file, _)| {
                    let title =
                        known_game(file.file_stem().and_then(|s| s.to_str()).unwrap_or(""))?;
                    Some((file, title))
                })
                .collect::<Vec<_>>();
            if !recognized.is_empty() {
                let mut names = HashSet::new();
                for (file, title) in recognized {
                    if names.insert(title) {
                        games.push(json!({"name":title,"source":"folder","install_path":owner,
                            "executable":file,"tags":[]}));
                    }
                }
                continue;
            }
        }
        let top = candidates[0].1;
        let plausible = candidates
            .iter()
            .filter(|(_, score)| top - *score < 20)
            .count();
        let identified = candidates
            .iter()
            .take(plausible)
            .filter_map(|(file, _)| {
                known_game(file.file_stem().and_then(|s| s.to_str()).unwrap_or(""))
            })
            .collect::<HashSet<_>>();
        // Generic executables in the same folder cannot be reliably assigned to games.
        if plausible > 1 && identified.len() != 1 {
            warnings.push(format!(
                "Ambiguous executables in {}; select the game's executable manually.",
                owner.display()
            ));
            continue;
        }
        let file = if plausible > 1 {
            &candidates
                .iter()
                .find(|(file, _)| {
                    known_game(file.file_stem().and_then(|s| s.to_str()).unwrap_or("")).is_some()
                })
                .unwrap_or(&candidates[0])
                .0
        } else {
            &candidates[0].0
        };
        let label = if owner == root {
            file.file_stem().and_then(|s| s.to_str()).unwrap_or("")
        } else {
            owner.file_name().and_then(|s| s.to_str()).unwrap_or("")
        };
        let title = known_game(file.file_stem().and_then(|s| s.to_str()).unwrap_or(""))
            .or_else(|| known_game(label));
        games.push(
            json!({"name":title.map(str::to_owned).unwrap_or_else(||clean_name(label)),
            "source":"folder","install_path":owner,
            "executable":file,"tags":[]}),
        );
    }
    if truncated || checked >= max_entries {
        warnings.push(format!("Scan stopped at {max_entries} entries for {}; choose smaller folders for complete results.",root.display()));
    }
    (games, warnings)
}

// Minimal Valve KeyValues parser with an explicit token and nesting budget.
fn vdf_tokens(source: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            continue;
        }
        if c == '/' && chars.peek() == Some(&'/') {
            for ch in chars.by_ref() {
                if ch == '\n' {
                    break;
                }
            }
            continue;
        }
        let value = if c == '{' || c == '}' {
            c.to_string()
        } else if c == '"' {
            let mut out = String::new();
            let mut closed = false;
            while let Some(ch) = chars.next() {
                if ch == '"' {
                    closed = true;
                    break;
                }
                if ch == '\\' {
                    match chars.next() {
                        Some(escaped @ ('"' | '\\')) => out.push(escaped),
                        Some(other) => {
                            out.push('\\');
                            out.push(other);
                        }
                        None => break,
                    }
                } else {
                    out.push(ch);
                }
                if out.len() > 4_000 {
                    return Err("VDF token too long".into());
                }
            }
            if !closed {
                return Err("Unclosed VDF quoted string".into());
            }
            out
        } else {
            let mut out = c.to_string();
            while let Some(next) = chars.peek().copied() {
                if next.is_whitespace() || matches!(next, '{' | '}' | '"') {
                    break;
                }
                out.push(next);
                chars.next();
                if out.len() > 4_000 {
                    return Err("VDF token too long".into());
                }
            }
            out
        };
        tokens.push(value);
        if tokens.len() > 100_000 {
            return Err("VDF token limit exceeded".into());
        }
    }
    Ok(tokens)
}

fn vdf_object(tokens: &[String], index: &mut usize, depth: usize) -> Result<Value, String> {
    if depth > 32 {
        return Err("VDF nesting limit exceeded".into());
    }
    let mut map = serde_json::Map::new();
    while *index < tokens.len() {
        let key = &tokens[*index];
        *index += 1;
        if key == "}" {
            break;
        }
        if key == "{" {
            continue;
        }
        let Some(token) = tokens.get(*index) else {
            break;
        };
        *index += 1;
        if token == "}" {
            break;
        }
        let value = if token == "{" {
            vdf_object(tokens, index, depth + 1)?
        } else {
            Value::String(token.clone())
        };
        if !matches!(key.as_str(), "__proto__" | "constructor" | "prototype") {
            map.insert(key.clone(), value);
        }
    }
    Ok(Value::Object(map))
}

fn read_vdf(path: &Path) -> Result<Value, String> {
    let tokens = vdf_tokens(&small_text(path)?)?;
    vdf_object(&tokens, &mut 0, 0)
}

#[cfg(windows)]
pub(crate) fn steam_registry_roots() -> Vec<PathBuf> {
    use std::ffi::c_void;
    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            hkey: isize,
            subkey: *const u16,
            value: *const u16,
            flags: u32,
            pdw_type: *mut u32,
            pv_data: *mut c_void,
            pcb_data: *mut u32,
        ) -> i32;
    }
    const HKEY_CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
    const HKEY_LOCAL_MACHINE: isize = 0x8000_0002_u32 as i32 as isize;
    const RRF_RT_REG_SZ: u32 = 0x0000_0002;

    let mut roots = Vec::new();
    for (hive, subkey, value_name) in [
        (HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath"),
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\WOW6432Node\Valve\Steam",
            "InstallPath",
        ),
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\Valve\Steam", "InstallPath"),
    ] {
        let sub = wide(std::ffi::OsStr::new(subkey));
        let val = wide(std::ffi::OsStr::new(value_name));
        let mut buf = [0u16; 1024];
        let mut bytes = (buf.len() * 2) as u32;
        let status = unsafe {
            RegGetValueW(
                hive,
                sub.as_ptr(),
                val.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status == 0 && bytes >= 2 {
            let len = (bytes as usize / 2).min(buf.len());
            if let Ok(raw) = String::from_utf16(&buf[..len]) {
                let trimmed = raw.trim_end_matches('\0').trim().replace('/', "\\");
                let path = PathBuf::from(&trimmed);
                if safe_text(&trimmed, 4_000) && path.is_absolute() {
                    add_root(&mut roots, path);
                }
            }
        }
    }
    roots
}

#[cfg(not(windows))]
pub(crate) fn steam_registry_roots() -> Vec<PathBuf> {
    Vec::new()
}

fn steam_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(path) = std::env::var_os("STEAM_COMPAT_CLIENT_INSTALL_PATH") {
        add_root(&mut roots, PathBuf::from(path));
    }
    #[cfg(windows)]
    {
        for root in steam_registry_roots() {
            add_root(&mut roots, root);
        }
        for var in ["ProgramFiles(x86)", "ProgramFiles"] {
            if let Some(prefix) = std::env::var_os(var) {
                add_root(&mut roots, PathBuf::from(prefix).join("Steam"));
            }
        }
        add_root(&mut roots, PathBuf::from(r"C:\Program Files (x86)\Steam"));
        add_root(&mut roots, PathBuf::from(r"C:\Program Files\Steam"));
    }
    #[cfg(not(windows))]
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        #[cfg(target_os = "macos")]
        add_root(&mut roots, home.join("Library/Application Support/Steam"));
        #[cfg(not(target_os = "macos"))]
        for path in [".steam/steam", ".steam/root", ".local/share/Steam"] {
            add_root(&mut roots, home.join(path));
        }
    }
    roots
}

fn discover_steam() -> (Vec<Value>, Vec<String>) {
    let mut roots = steam_roots();
    let mut warnings = Vec::new();
    let mut budget = MAX_ENTRIES;
    for root in roots.clone() {
        if !root.is_dir() {
            continue;
        }
        for file in ["steamapps/libraryfolders.vdf", "config/libraryfolders.vdf"] {
            let path = root.join(file);
            if !path.is_file() {
                continue;
            }
            match read_vdf(&path) {
                Ok(vdf) => {
                    if let Some(libs) = vdf
                        .get("libraryfolders")
                        .and_then(Value::as_object)
                        .or_else(|| vdf.get("LibraryFolders").and_then(Value::as_object))
                    {
                        for (key, value) in libs {
                            if !key.bytes().all(|c| c.is_ascii_digit()) {
                                continue;
                            }
                            let library = value
                                .as_str()
                                .or_else(|| value.get("path").and_then(Value::as_str));
                            if let Some(path) = library {
                                if safe_text(path, 4_000) {
                                    add_root(&mut roots, PathBuf::from(path));
                                }
                            }
                        }
                    }
                }
                Err(error) => warnings.push(format!("Steam library index: {error}")),
            }
        }
    }
    let mut games = Vec::new();
    let mut seen = HashSet::new();
    for root in roots {
        if budget == 0 {
            break;
        }
        let appdir = root.join("steamapps");
        let Ok((entries, truncated)) = entries_at(&appdir, budget) else {
            continue;
        };
        budget -= entries.len();
        if truncated {
            warnings.push("Steam scan reached its metadata entry limit.".into());
        }
        for item in entries {
            let filename = filename(&item.path());
            let Some(id) = filename
                .strip_prefix("appmanifest_")
                .and_then(|s| s.strip_suffix(".acf"))
            else {
                continue;
            };
            if id.is_empty() || id.len() > 15 || !id.bytes().all(|c| c.is_ascii_digit()) {
                continue;
            }
            if !item.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let state = match read_vdf(&item.path()) {
                Ok(v) => v.get("AppState").cloned().unwrap_or(Value::Null),
                Err(error) => {
                    warnings.push(format!("Steam {filename}: {error}"));
                    continue;
                }
            };
            let (name, install, appid) = (
                field(&state, "name"),
                field(&state, "installdir"),
                field(&state, "appid"),
            );
            if !valid_title(name)
                || !safe_text(install, 255)
                || appid != id
                || seen.contains(id)
                || install == "."
                || install == ".."
                || install.contains('/')
                || install.contains('\\')
                || install.contains(':')
            {
                continue;
            }
            if let Some(flags) = state.get("StateFlags").and_then(Value::as_str) {
                if flags.parse::<u32>().map_or(true, |f| f & 4 == 0) {
                    continue;
                }
            }
            let common = appdir.join("common");
            let directory = common.join(install);
            let is_contained = fs::canonicalize(&common)
                .ok()
                .zip(fs::canonicalize(&directory).ok())
                .is_some_and(|(base, actual)| actual.starts_with(&base) && actual != base);
            if !directory.is_dir() || !is_contained {
                continue;
            }
            seen.insert(id.to_string());
            games.push(json!({"name":name,"source":"steam","source_id":id,
                "install_path":directory,"launch_uri":format!("steam://rungameid/{id}"),
                "genre":"","tags":[]}));
        }
    }
    (games, warnings)
}

const EPIC_CATALOG_BYTES: u64 = 8 * 1024 * 1024;

fn bounded_utf8(file: &Path, limit: u64) -> Result<String, String> {
    let meta = fs::symlink_metadata(file).map_err(|e| e.to_string())?;
    if !meta.file_type().is_file() {
        return Err("File is not a regular file.".into());
    }
    let bytes = crate::files::read_regular_bounded(file, limit)?;
    String::from_utf8(bytes).map_err(|_| "Manifest is not UTF-8".into())
}

#[cfg(windows)]
fn epic_registry_app_data_paths() -> Vec<PathBuf> {
    use std::ffi::c_void;
    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            hkey: isize,
            subkey: *const u16,
            value: *const u16,
            flags: u32,
            pdw_type: *mut u32,
            pv_data: *mut c_void,
            pcb_data: *mut u32,
        ) -> i32;
    }
    const HKEY_CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
    const HKEY_LOCAL_MACHINE: isize = 0x8000_0002_u32 as i32 as isize;
    const RRF_RT_REG_SZ: u32 = 0x0000_0002;

    let mut paths = Vec::new();
    let val = wide(std::ffi::OsStr::new("AppDataPath"));
    for (hive, subkey) in [
        (HKEY_CURRENT_USER, r"Software\Epic Games\EpicGamesLauncher"),
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\WOW6432Node\Epic Games\EpicGamesLauncher",
        ),
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\Epic Games\EpicGamesLauncher"),
    ] {
        let sub = wide(std::ffi::OsStr::new(subkey));
        let mut buf = [0u16; 1024];
        let mut bytes = (buf.len() * 2) as u32;
        let status = unsafe {
            RegGetValueW(
                hive,
                sub.as_ptr(),
                val.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status == 0 && bytes >= 2 {
            let len = (bytes as usize / 2).min(buf.len());
            if let Ok(raw) = String::from_utf16(&buf[..len]) {
                let mut trimmed = raw.trim_end_matches('\0').trim().replace('/', "\\");
                while trimmed.len() > 3 && trimmed.ends_with('\\') {
                    trimmed.pop();
                }
                let path = PathBuf::from(&trimmed);
                if safe_text(&trimmed, 4_000) && path.is_absolute() {
                    add_root(&mut paths, path);
                }
            }
        }
    }
    paths
}

#[cfg(not(windows))]
fn epic_registry_app_data_paths() -> Vec<PathBuf> {
    Vec::new()
}

fn epic_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    #[cfg(windows)]
    {
        for app_data in epic_registry_app_data_paths() {
            add_root(&mut roots, app_data.join("Manifests"));
        }
        let program_data = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        add_root(
            &mut roots,
            program_data
                .join("Epic")
                .join("EpicGamesLauncher")
                .join("Data")
                .join("Manifests"),
        );
    }
    roots
}

fn epic_v2_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    #[cfg(windows)]
    {
        for app_data in epic_registry_app_data_paths() {
            add_root(&mut roots, app_data);
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            add_root(&mut roots, PathBuf::from(local).join("com.epicgames.eglv2"));
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            add_root(&mut roots, PathBuf::from(xdg).join("com.epicgames.eglv2"));
        }
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            add_root(&mut roots, home.join(".local/share/com.epicgames.eglv2"));
            add_root(
                &mut roots,
                home.join(".var/app/com.epicgames.launcher/data/com.epicgames.eglv2"),
            );
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        add_root(
            &mut roots,
            PathBuf::from(home).join("Library/Application Support/com.epicgames.eglv2"),
        );
    }
    roots
}

fn percent_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[derive(Clone, Default)]
struct EpicV2CatalogEntry {
    title: Option<String>,
    is_dlc: bool,
    is_non_game: bool,
}

#[derive(Default)]
struct EpicV2Metadata {
    by_ns_item: HashMap<(String, String), EpicV2CatalogEntry>,
    by_item: HashMap<String, EpicV2CatalogEntry>,
    by_app: HashMap<String, String>,
}

fn merge_epic_catalog_entry(
    target: &mut EpicV2CatalogEntry,
    title: Option<&str>,
    is_dlc: bool,
    is_non_game: bool,
) {
    if target.title.is_none() {
        if let Some(title) = title.filter(|s| valid_title(s)) {
            target.title = Some(title.to_string());
        }
    }
    target.is_dlc |= is_dlc;
    target.is_non_game |= is_non_game;
}

fn load_epic_v2_metadata(root: &Path) -> EpicV2Metadata {
    let mut meta = EpicV2Metadata::default();
    let catalog_path = root.join("cache").join("prod").join("catalog-cache.json");
    if let Ok(text) = bounded_utf8(&catalog_path, EPIC_CATALOG_BYTES) {
        if let Ok(doc) = serde_json::from_str::<Value>(&text) {
            if let Some(items) = doc.get("items").and_then(Value::as_object) {
                for (map_key, wrap) in items.iter().take(MAX_ENTRIES) {
                    let item = wrap.get("item").unwrap_or(wrap);
                    let item_id = match field(item, "id") {
                        "" => map_key.as_str(),
                        id => id,
                    };
                    if item_id.is_empty() {
                        continue;
                    }
                    let ns = field(item, "namespace");
                    let title = field(item, "title");
                    let has_main_game = item.get("mainGameItem").is_some_and(|v| !v.is_null());
                    let cats: Vec<String> = item
                        .get("categories")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|c| c.get("path").and_then(Value::as_str))
                        .map(str::to_ascii_lowercase)
                        .collect();
                    let has_games = cats.iter().any(|c| c == "games" || c.starts_with("games/"));
                    let has_dlc_cat = cats.iter().any(|c| {
                        c == "dlc"
                            || c.starts_with("dlc/")
                            || c == "addons"
                            || c.starts_with("addons/")
                    });
                    let has_engine_or_plugin = cats.iter().any(|c| {
                        c == "engines"
                            || c.starts_with("engines/")
                            || c == "plugins"
                            || c.starts_with("plugins/")
                    });
                    let is_dlc = has_main_game || (has_dlc_cat && !has_games);
                    let is_non_game = (has_engine_or_plugin || has_dlc_cat) && !has_games;

                    let item_key = item_id.to_ascii_lowercase();
                    merge_epic_catalog_entry(
                        meta.by_item.entry(item_key.clone()).or_default(),
                        Some(title),
                        is_dlc,
                        is_non_game,
                    );
                    if !ns.is_empty() {
                        merge_epic_catalog_entry(
                            meta.by_ns_item
                                .entry((ns.to_ascii_lowercase(), item_key))
                                .or_default(),
                            Some(title),
                            is_dlc,
                            is_non_game,
                        );
                    }
                }
            }
        }
    }

    let account_dir = root.join("cache").join("prod").join("account");
    if let Ok((entries, _)) = entries_at(&account_dir, 8) {
        for account in entries {
            if !account
                .file_type()
                .is_ok_and(|t| t.is_dir() && !t.is_symlink())
            {
                continue;
            }
            let lib_path = account.path().join("library-cache.json");
            let Ok(text) = bounded_utf8(&lib_path, MANIFEST_BYTES) else {
                continue;
            };
            let Ok(doc) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let Some(items) = doc.get("items").and_then(Value::as_array) else {
                continue;
            };
            for entry in items.iter().take(MAX_ENTRIES) {
                let title = field(entry, "title");
                let record_type = field(entry, "recordType");
                let entry_is_dlc = matches!(
                    record_type.to_ascii_uppercase().as_str(),
                    "DLC" | "ADDON" | "ADD_ON"
                );
                let Some(app) = entry.get("appId") else {
                    continue;
                };
                let ns = field(app, "namespaceId");
                let item_id = field(app, "itemId");
                let app_name = field(app, "appName");
                if !item_id.is_empty() {
                    let item_key = item_id.to_ascii_lowercase();
                    merge_epic_catalog_entry(
                        meta.by_item.entry(item_key.clone()).or_default(),
                        Some(title),
                        entry_is_dlc,
                        false,
                    );
                    if !ns.is_empty() {
                        merge_epic_catalog_entry(
                            meta.by_ns_item
                                .entry((ns.to_ascii_lowercase(), item_key))
                                .or_default(),
                            Some(title),
                            entry_is_dlc,
                            false,
                        );
                    }
                }
                if valid_title(title) && !app_name.is_empty() {
                    meta.by_app
                        .entry(app_name.to_ascii_lowercase())
                        .or_insert_with(|| title.to_string());
                }
            }
        }
    }
    meta
}

fn epic_v2_v1_item_title(root: &Path, install_id: &str) -> Option<String> {
    if !valid_app_id(install_id) {
        return None;
    }
    let path = root
        .join("import-scan")
        .join("v1-items")
        .join(format!("{install_id}.item"));
    let text = bounded_utf8(&path, MANIFEST_BYTES).ok()?;
    let metadata: Value = serde_json::from_str(&text).ok()?;
    let name = field(&metadata, "DisplayName");
    valid_title(name).then(|| name.to_string())
}

fn is_epic_v2_tombstone(entry: &Value) -> bool {
    if ["removed", "deleted", "tombstone", "uninstalled"]
        .iter()
        .any(|k| entry.get(k).and_then(Value::as_bool) == Some(true))
    {
        return true;
    }
    if ["removedAt", "deletedAt", "uninstalledAt"]
        .iter()
        .any(|k| entry.get(k).is_some_and(|v| !v.is_null()))
    {
        return true;
    }
    if ["op", "type", "action", "kind", "status", "state"]
        .iter()
        .any(|k| {
            matches!(
                field(entry, k).to_ascii_lowercase().as_str(),
                "remove"
                    | "removed"
                    | "delete"
                    | "deleted"
                    | "tombstone"
                    | "uninstall"
                    | "uninstalled"
            )
        })
    {
        return true;
    }
    field(entry, "dir").is_empty()
        && field(entry, "artifactId").is_empty()
        && field(entry, "appName").is_empty()
}

fn insert_epic_game(games: &mut HashMap<String, Value>, id: &str, game: Value) {
    let key = id.to_ascii_lowercase();
    let has_exe = game.get("executable").is_some_and(|v| !v.is_null());
    match games.get_mut(&key) {
        Some(existing) => {
            if existing.get("executable").is_none_or(Value::is_null) && has_exe {
                *existing = game;
            }
        }
        None => {
            games.insert(key, game);
        }
    }
}

fn build_epic_game_record(
    id: &str,
    name: &str,
    directory: PathBuf,
    executable: Option<PathBuf>,
    namespace: &str,
    item_id: &str,
) -> Value {
    let launch_id = if valid_app_id(namespace) && valid_app_id(item_id) {
        format!("{namespace}:{item_id}:{id}")
    } else {
        id.to_string()
    };
    let uri = format!(
        "com.epicgames.launcher://apps/{}?action=launch&silent=true",
        percent_encode(&launch_id)
    );
    json!({
        "name": name,
        "source": "epic",
        "source_id": id,
        "install_path": directory,
        "executable": executable,
        "launch_uri": uri,
        "tags": []
    })
}

fn discover_epic_v2_at(
    root: &Path,
    games: &mut HashMap<String, Value>,
    warnings: &mut Vec<String>,
) {
    let log_path = root.join("installations.jsonl");
    match fs::symlink_metadata(&log_path) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => {
            warnings.push(format!("Epic installations.jsonl: {err}"));
            return;
        }
    }
    // The log is append-only, so its newest entries are last: it is replayed in
    // full, bounded by file size rather than by a number of lines.
    let text = match bounded_utf8(&log_path, EPIC_CATALOG_BYTES) {
        Ok(text) => text,
        Err(error) => {
            warnings.push(format!("Epic installations.jsonl: {error}"));
            return;
        }
    };

    let mut live: HashMap<String, Value> = HashMap::new();
    let mut warned_parse = false;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let entry: Value = match serde_json::from_str(line) {
            Ok(val) => val,
            Err(error) => {
                if !warned_parse {
                    warnings.push(format!("Epic installations.jsonl: {error}"));
                    warned_parse = true;
                }
                continue;
            }
        };
        if !entry.is_object() {
            continue;
        }
        let install_id = field(&entry, "installationId");
        if !install_id.is_empty() {
            if is_epic_v2_tombstone(&entry) {
                live.remove(install_id);
            } else {
                live.insert(install_id.to_string(), entry);
            }
        } else if is_epic_v2_tombstone(&entry) {
            let key = match field(&entry, "id") {
                "" => field(&entry, "key"),
                id => id,
            };
            if !key.is_empty() {
                live.remove(key);
            }
        }
    }

    if live.is_empty() {
        return;
    }

    if live.len() > MAX_ENTRIES {
        warnings.push("Epic installations log reached its entry limit.".into());
    }
    let meta = load_epic_v2_metadata(root);
    for (install_id, record) in live.into_iter().take(MAX_ENTRIES) {
        let id = match field(&record, "artifactId") {
            "" => field(&record, "appName"),
            id => id,
        };
        let install = match field(&record, "dir") {
            "" => field(&record, "installLocation"),
            dir => dir,
        };
        if !valid_app_id(id) {
            continue;
        }
        let Some(directory) = safe_installed_dir(install) else {
            continue;
        };
        if record.get("complete").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        if [
            "bIsIncompleteInstall",
            "bNeedsValidation",
            "bIsDlc",
            "isDlc",
            "isIncomplete",
        ]
        .iter()
        .any(|key| record.get(key).and_then(Value::as_bool) == Some(true))
        {
            continue;
        }
        if !field(&record, "hostInstallationId").is_empty() {
            continue;
        }
        let parent = field(&record, "mainGameAppName");
        if !parent.is_empty() && parent != id {
            continue;
        }
        let namespace = field(&record, "namespace");
        if namespace.eq_ignore_ascii_case("ue") {
            continue;
        }
        let item_id = field(&record, "itemId");
        let catalog = (!namespace.is_empty() && !item_id.is_empty())
            .then(|| {
                meta.by_ns_item
                    .get(&(namespace.to_ascii_lowercase(), item_id.to_ascii_lowercase()))
            })
            .flatten()
            .or_else(|| {
                (!item_id.is_empty())
                    .then(|| meta.by_item.get(&item_id.to_ascii_lowercase()))
                    .flatten()
            });
        if catalog.is_some_and(|c| c.is_dlc || c.is_non_game) {
            continue;
        }

        let name = catalog
            .and_then(|c| c.title.clone())
            .or_else(|| meta.by_app.get(&id.to_ascii_lowercase()).cloned())
            .or_else(|| {
                record
                    .get("displayName")
                    .or_else(|| record.get("title"))
                    .and_then(Value::as_str)
                    .filter(|s| valid_title(s))
                    .map(str::to_owned)
            })
            .or_else(|| epic_v2_v1_item_title(root, &install_id))
            .or_else(|| {
                let folder = filename(&directory);
                known_game(&folder)
                    .map(str::to_owned)
                    .or_else(|| clean_product_folder(&folder))
            })
            .or_else(|| valid_title(id).then(|| id.to_string()));
        let Some(name) = name else {
            continue;
        };

        let executable = contained_file(&directory, field(&record, "launchExecutable"));
        let game = build_epic_game_record(id, &name, directory, executable, namespace, item_id);
        insert_epic_game(games, id, game);
    }
}

fn discover_epic_at(v1_roots: &[PathBuf], v2_roots: &[PathBuf]) -> (Vec<Value>, Vec<String>) {
    let mut games = HashMap::<String, Value>::new();
    let mut warnings = Vec::new();
    for root in v2_roots {
        discover_epic_v2_at(root, &mut games, &mut warnings);
    }
    let mut budget = MAX_ENTRIES;
    for root in v1_roots {
        if budget == 0 {
            break;
        }
        let Ok((entries, truncated)) = entries_at(root, budget) else {
            continue;
        };
        budget -= entries.len();
        if truncated {
            warnings.push("Epic scan reached its metadata entry limit.".into());
        }
        for item in entries {
            if extension(&item.path()) != "item" || !item.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let metadata: Value = match small_text(&item.path())
                .and_then(|s| serde_json::from_str(&s).map_err(|e| e.to_string()))
            {
                Ok(data) => data,
                Err(error) => {
                    warnings.push(format!("Epic {}: {error}", filename(&item.path())));
                    continue;
                }
            };
            let (id, name, install) = (
                field(&metadata, "AppName"),
                field(&metadata, "DisplayName"),
                field(&metadata, "InstallLocation"),
            );
            if !valid_app_id(id) || !valid_title(name) {
                continue;
            }
            let Some(directory) = safe_installed_dir(install) else {
                continue;
            };
            if ["bIsIncompleteInstall", "bNeedsValidation", "bIsDlc"]
                .iter()
                .any(|key| metadata.get(key).and_then(Value::as_bool) == Some(true))
            {
                continue;
            }
            let parent = field(&metadata, "MainGameAppName");
            if !parent.is_empty() && parent != id {
                continue;
            }
            let executable = contained_file(&directory, field(&metadata, "LaunchExecutable"));
            let (namespace, item_id) = (
                field(&metadata, "CatalogNamespace"),
                field(&metadata, "CatalogItemId"),
            );
            let game = build_epic_game_record(id, name, directory, executable, namespace, item_id);
            insert_epic_game(&mut games, id, game);
        }
    }
    (games.into_values().collect(), warnings)
}

fn discover_epic() -> (Vec<Value>, Vec<String>) {
    let v1_roots = epic_roots();
    let v2_roots = epic_v2_roots();
    discover_epic_at(&v1_roots, &v2_roots)
}

fn gog_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    #[cfg(windows)]
    {
        for var in ["ProgramFiles(x86)", "ProgramFiles"] {
            if let Some(prefix) = std::env::var_os(var) {
                add_root(&mut roots, PathBuf::from(prefix).join("GOG Galaxy/Games"));
            }
        }
        add_root(&mut roots, PathBuf::from(r"C:\GOG Games"));
    }
    roots
}

fn gog_from_dir(dir: &Path, items: &[DirEntry], warnings: &mut Vec<String>) -> Vec<Value> {
    let manifests = items
        .iter()
        .filter(|item| {
            let name = filename(&item.path()).to_ascii_lowercase();
            name.starts_with("goggame-")
                && name.ends_with(".info")
                && item
                    .file_type()
                    .is_ok_and(|t| t.is_file() && !t.is_symlink())
        })
        .collect::<Vec<_>>();
    if manifests.len() > 256 {
        warnings.push(format!(
            "GOG manifest limit reached in {} (256 files).",
            dir.display()
        ));
    }
    let mut games = Vec::new();
    let mut ids = HashSet::new();
    for manifest in manifests.into_iter().take(256) {
        if let Some(game) = gog_from_manifest(dir, manifest, warnings) {
            if ids.insert(field(&game, "source_id").to_ascii_lowercase()) {
                games.push(game);
            }
        }
    }
    games
}

fn gog_from_manifest(dir: &Path, manifest: &DirEntry, warnings: &mut Vec<String>) -> Option<Value> {
    // The filename is the product identity. Never let stale or forged
    // metadata reassign goggame-900.info to a distinct product ID 901.
    // The prefix/extension are case-insensitive; the digit sequence is exact,
    // including any leading zeroes.
    let file_name = filename(&manifest.path()).to_ascii_lowercase();
    let filename_id = file_name.strip_prefix("goggame-")?.strip_suffix(".info")?;
    if filename_id.is_empty()
        || filename_id.len() > 20
        || !filename_id.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let doc: Value = match small_text(&manifest.path())
        .and_then(|s| serde_json::from_str(&s).map_err(|e| e.to_string()))
    {
        Ok(doc) => doc,
        Err(error) => {
            warnings.push(format!("GOG {}: {error}", filename(&manifest.path())));
            return None;
        }
    };
    let id = doc
        .get("gameId")
        .map(|id| {
            id.as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| id.to_string())
        })
        .unwrap_or_else(|| filename_id.to_string());
    if id != filename_id {
        return None;
    }
    let name = field(&doc, "name");
    let title = if valid_title(name) {
        name.to_string()
    } else {
        clean_name(&filename(dir))
    };
    let tasks = doc.get("playTasks")?.as_array()?;
    let mut possible = tasks
        .iter()
        .take(80)
        .filter(|task| {
            let task_type = field(task, "type");
            task_type.is_empty() || task_type == "FileTask"
        })
        .collect::<Vec<_>>();
    possible.sort_by_key(|item| {
        !item
            .get("isPrimary")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    });
    for task in possible {
        let Some(exe) = contained_file(dir, field(task, "path")) else {
            continue;
        };
        if extension(&exe) != "exe" || score_executable(&exe, &title, dir, 0) < 0 {
            continue;
        }
        return Some(json!({"name":title,"source":"gog","source_id":id,
            "install_path":dir,"executable":exe,"tags":[]}));
    }
    None
}

fn discover_gog() -> (Vec<Value>, Vec<String>) {
    let mut games = Vec::new();
    let mut warnings = Vec::new();
    let mut ids = HashSet::new();
    let mut budget = MAX_ENTRIES;
    for root in gog_roots() {
        if budget == 0 {
            break;
        }
        let Ok((entries, truncated)) = entries_at(&root, budget) else {
            continue;
        };
        budget -= entries.len();
        if truncated {
            warnings.push("GOG scan reached its metadata entry limit.".into());
        }
        let root_games = gog_from_dir(&root, &entries, &mut warnings);
        if !root_games.is_empty() {
            for game in root_games {
                let id = field(&game, "source_id").to_ascii_lowercase();
                if ids.insert(id) {
                    games.push(game);
                }
            }
            continue;
        }
        for item in entries {
            if budget == 0 {
                break;
            }
            if !item.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let location = item.path();
            let Ok((items, truncated)) = entries_at(&location, budget) else {
                continue;
            };
            budget -= items.len();
            if truncated {
                warnings.push(format!(
                    "GOG metadata scan reached its entry limit in {}",
                    location.display()
                ));
            }
            for game in gog_from_dir(&location, &items, &mut warnings) {
                let id = field(&game, "source_id").to_ascii_lowercase();
                if ids.insert(id) {
                    games.push(game);
                }
            }
        }
    }
    (games, warnings)
}

// Battle.net's Agent product.db is a protobuf wire stream, not JSON/SQLite.
// Read only the three documented fields needed for installed products; reject
// malformed lengths, unlimited nesting and unknown wire types. Never run the
// Agent or guess a launcher URI from a product code.
fn protobuf_varint(bytes: &[u8], offset: &mut usize) -> Result<u64, String> {
    let mut value = 0u64;
    for shift in (0..70).step_by(7) {
        let byte = *bytes.get(*offset).ok_or("Truncated protobuf varint")?;
        *offset += 1;
        if shift == 63 && byte > 1 {
            return Err("Protobuf varint overflow".into());
        }
        value |= ((byte & 0x7f) as u64)
            .checked_shl(shift)
            .ok_or("Protobuf varint overflow")?;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err("Protobuf varint too long".into())
}

fn protobuf_fields(bytes: &[u8]) -> Result<Vec<(u32, &[u8])>, String> {
    let mut fields = Vec::new();
    let mut at = 0;
    let mut count = 0usize;
    while at < bytes.len() {
        count += 1;
        if count > MAX_STORE_RECORDS * 20 {
            return Err("Too many protobuf fields".into());
        }
        let key = protobuf_varint(bytes, &mut at)?;
        if key >> 3 == 0 || key >> 3 > u32::MAX as u64 {
            return Err("Invalid protobuf field number".into());
        }
        let field = (key >> 3) as u32;
        match key & 7 {
            0 => {
                let _ = protobuf_varint(bytes, &mut at)?;
            }
            1 | 5 => {
                at = at
                    .checked_add(if key & 7 == 1 { 8 } else { 4 })
                    .filter(|end| *end <= bytes.len())
                    .ok_or("Truncated protobuf fixed field")?;
            }
            2 => {
                let len = usize::try_from(protobuf_varint(bytes, &mut at)?)
                    .map_err(|_| "Protobuf length overflow")?;
                let end = at
                    .checked_add(len)
                    .filter(|end| *end <= bytes.len())
                    .ok_or("Truncated protobuf bytes")?;
                fields.push((field, &bytes[at..end]));
                at = end;
            }
            _ => return Err("Unsupported protobuf wire type".into()),
        }
    }
    Ok(fields)
}

fn battlenet_products(bytes: &[u8]) -> Result<Vec<(String, String)>, String> {
    if bytes.len() > MANIFEST_BYTES as usize {
        return Err("Battle.net database exceeds metadata size limit".into());
    }
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for (field, product) in protobuf_fields(bytes)? {
        if field != 1 {
            continue;
        }
        if found.len() >= MAX_STORE_RECORDS {
            break;
        }
        let mut code = None;
        let mut path = None;
        for (key, data) in protobuf_fields(product)? {
            match key {
                2 => code = std::str::from_utf8(data).ok(),
                3 => {
                    for (setting, value) in protobuf_fields(data)? {
                        if setting == 1 {
                            path = std::str::from_utf8(value).ok();
                        }
                    }
                }
                _ => {}
            }
        }
        let (Some(code), Some(path)) = (code, path) else {
            continue;
        };
        if code.len() < 2
            || code.len() > 48
            || !code.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            || ["agent", "bna"].contains(&code.to_ascii_lowercase().as_str())
            || !safe_text(path, 4_000)
        {
            continue;
        }
        if seen.insert(code.to_ascii_lowercase()) {
            found.push((code.to_string(), path.to_string()));
        }
    }
    Ok(found)
}

fn battlenet_executable(dir: &Path, code: &str, title: &str) -> Option<PathBuf> {
    // Product codes only select a small list of known conventional binaries;
    // each candidate MUST exist within the installed product directory.
    let known: &[&str] = match code.to_ascii_lowercase().as_str() {
        "wow" => &["_retail_/Wow.exe", "Wow.exe"],
        "wow_classic" => &["_classic_/WowClassic.exe"],
        "wow_classic_era" => &["_classic_era_/WowClassic.exe"],
        "d3" => &["Diablo III.exe", "Diablo III/Diablo III.exe"],
        "fenris" => &["Diablo IV.exe"],
        "osi" => &["_retail_/Overwatch.exe", "Overwatch.exe"],
        _ => &[],
    };
    for relative in known {
        if let Some(file) = contained_file(dir, relative) {
            if extension(&file) == "exe" && !ignored_executable(&file) {
                return Some(file);
            }
        }
    }
    // For unknown codes, accept an EXACT title-to-executable match only.
    // Other helper binaries, storefront launchers and heuristic guesses are
    // not safe to publish as a runnable launch target.
    let expected = normalized_name(title);
    if expected.len() < 4 {
        return None;
    }
    let mut queue = VecDeque::from([(dir.to_path_buf(), 0usize)]);
    let mut remaining = 256usize;
    let mut matches = Vec::new();
    while let Some((folder, depth)) = queue.pop_front() {
        if remaining == 0 {
            return None; // An incomplete scan cannot claim a unique owner.
        }
        let Ok((items, truncated)) = entries_at(&folder, remaining) else {
            return None;
        };
        remaining -= items.len();
        if truncated {
            return None;
        }
        for entry in items {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            let path = entry.path();
            if kind.is_dir() && depth < 3 && !ignored_dir(&path) {
                queue.push_back((path, depth + 1));
            } else if kind.is_file() && extension(&path) == "exe" && !ignored_executable(&path) {
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                if normalized_name(stem) == expected {
                    let relative = path.strip_prefix(dir).ok()?.to_str()?;
                    if let Some(verified) = contained_file(dir, relative) {
                        matches.push(verified);
                        if matches.len() > 1 {
                            return None;
                        }
                    }
                }
            }
        }
    }
    matches.pop()
}

fn discover_battlenet_at(database: &Path) -> (Vec<Value>, Vec<String>) {
    let mut games = Vec::new();
    let mut warnings = Vec::new();
    if !database.is_file() {
        return (games, warnings);
    }
    let products = crate::files::read_regular_bounded(database, MANIFEST_BYTES)
        .map_err(|error| format!("Cannot read Battle.net product.db: {error}"))
        .and_then(|bytes| battlenet_products(&bytes));
    match products {
        Ok(products) => {
            for (code, install) in products {
                let Some(directory) = safe_installed_dir(&install) else {
                    continue;
                };
                // Cached Agent records can outlive uninstallations. An
                // existing folder alone is insufficient proof of a game.
                if !directory.join(".build.info").is_file() {
                    continue;
                }
                let title = clean_name(&filename(&directory));
                if !valid_title(&title)
                    || ["battle net", "agent", "cache", "battle.net"]
                        .contains(&title.to_ascii_lowercase().as_str())
                {
                    continue;
                }
                let Some(executable) = battlenet_executable(&directory, &code, &title) else {
                    warnings.push(format!(
                        "Battle.net {} requires manual executable selection; no unique verified game binary found.",
                        code
                    ));
                    continue;
                };
                // Launch URI formats vary by product. A verified executable
                // may still require the Battle.net client for authentication.
                games.push(json!({"name":title,"source":"battlenet","source_id":code,
                    "install_path":directory,"executable":executable,"tags":[]}));
            }
            if !games.is_empty() {
                warnings.push("Battle.net executables were verified on disk, but online titles can still require Battle.net authentication or launcher activation.".into());
            }
        }
        Err(error) => warnings.push(format!("Battle.net Agent product database: {error}")),
    }
    (games, warnings)
}

fn discover_battlenet() -> (Vec<Value>, Vec<String>) {
    #[cfg(windows)]
    {
        let root = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        discover_battlenet_at(&root.join("Battle.net/Agent/product.db"))
    }
    #[cfg(not(windows))]
    (Vec::new(), Vec::new())
}

// ----- EA app, Ubisoft Connect, Amazon Games and itch.io -----
// Like the other storefront scanners these read only each launcher's own local
// records within fixed limits and never start a launcher.

const STORE_DB_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// Storefronts whose games launch through the store (a link or its launcher) and
/// are tracked by any process running from their verified install folder.
const FOLDER_TRACKED_SOURCES: [&str; 6] = ["steam", "epic", "ubisoft", "amazon", "ea", "itch"];

/// A private copy of a launcher's SQLite database, opened so that a database the
/// launcher holds open (with a write-ahead log) is never locked or modified.
struct StoreDbCopy {
    conn: Option<rusqlite::Connection>,
    dir: PathBuf,
}

impl StoreDbCopy {
    fn open(db: &Path) -> Result<Self, String> {
        let meta = std::fs::symlink_metadata(db).map_err(|e| e.to_string())?;
        if !meta.is_file() || meta.len() > STORE_DB_MAX_BYTES {
            return Err("the library database is missing or too large".into());
        }
        let dir = std::env::temp_dir().join(format!("orbit-store-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let mut copy = StoreDbCopy { conn: None, dir };
        let target = copy.dir.join("store.sqlite");
        std::fs::copy(db, &target).map_err(|e| e.to_string())?;
        for suffix in ["-wal", "-shm"] {
            let side = PathBuf::from(format!("{}{suffix}", db.display()));
            if std::fs::symlink_metadata(&side)
                .is_ok_and(|m| m.is_file() && m.len() <= STORE_DB_MAX_BYTES)
            {
                let _ = std::fs::copy(&side, copy.dir.join(format!("store.sqlite{suffix}")));
            }
        }
        copy.conn = Some(
            rusqlite::Connection::open_with_flags(
                &target,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(|e| e.to_string())?,
        );
        Ok(copy)
    }

    fn conn(&self) -> &rusqlite::Connection {
        self.conn
            .as_ref()
            .expect("connection is opened in StoreDbCopy::open")
    }
}

impl Drop for StoreDbCopy {
    fn drop(&mut self) {
        drop(self.conn.take());
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn store_title(title: &str) -> Option<String> {
    let title = title.trim();
    (!title.is_empty() && safe_text(title, 200)).then(|| title.to_owned())
}

fn existing_dir(raw: &str) -> Option<PathBuf> {
    let cleaned = raw.trim().replace('/', "\\");
    let cleaned = cleaned.trim_end_matches('\\');
    if !safe_text(cleaned, 4_000) {
        return None;
    }
    let path = PathBuf::from(cleaned);
    (path.is_absolute() && path.is_dir()).then_some(path)
}

/// Amazon Games keeps installed titles in a local SQLite table (`DbSet`) and the
/// start command in each game's `fuel.json`.
fn amazon_game(id: &str, title: &str, install: &str) -> Option<Value> {
    let id = id.trim();
    if id.is_empty()
        || id.len() > 128
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return None;
    }
    let title = store_title(title)?;
    let dir = existing_dir(install)?;
    let executable = small_text(&dir.join("fuel.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|fuel| {
            fuel.pointer("/Main/Command")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .and_then(|command| contained_file(&dir, &command))
        .filter(|exe| extension(exe) == "exe");
    Some(json!({
        "name": title, "source": "amazon", "source_id": id, "install_path": dir,
        "executable": executable.map(|exe| exe.to_string_lossy().into_owned()).unwrap_or_default(),
        "launch_uri": format!("amazon-games://play/{id}"), "tags": []
    }))
}

fn amazon_games_from_db(db: &Path) -> (Vec<Value>, Vec<String>) {
    let mut warnings = Vec::new();
    let copy = match StoreDbCopy::open(db) {
        Ok(copy) => copy,
        Err(error) => {
            warnings.push(format!("Amazon Games library could not be read: {error}"));
            return (Vec::new(), warnings);
        }
    };
    let rows = copy
        .conn()
        .prepare(
            "SELECT Id, ProductTitle, InstallDirectory FROM DbSet WHERE Installed = 1 LIMIT ?1",
        )
        .and_then(|mut stmt| {
            stmt.query_map([MAX_ENTRIES as i64], |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
        });
    match rows {
        Ok(rows) => (
            rows.iter()
                .filter_map(|(id, title, dir)| amazon_game(id, title, dir))
                .collect(),
            warnings,
        ),
        Err(_) => {
            warnings.push("Amazon Games library format was not recognized.".into());
            (Vec::new(), warnings)
        }
    }
}

fn discover_amazon() -> (Vec<Value>, Vec<String>) {
    match std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        Some(local) => {
            let db = local.join(r"Amazon Games\Data\Games\Sql\GameInstallInfo.sqlite");
            if db.is_file() {
                amazon_games_from_db(&db)
            } else {
                (Vec::new(), Vec::new())
            }
        }
        None => (Vec::new(), Vec::new()),
    }
}

/// itch.io's app records installs ("caves") in butler.db; each cave's verdict
/// lists its base folder and launch candidates.
fn itch_game(id: i64, title: &str, verdict: &str, location: &str, folder: &str) -> Option<Value> {
    let title = store_title(title)?;
    let verdict = serde_json::from_str::<Value>(verdict).unwrap_or(Value::Null);
    let base = verdict
        .get("basePath")
        .and_then(Value::as_str)
        .and_then(existing_dir)
        .or_else(|| existing_dir(&Path::new(location).join(folder).to_string_lossy()))?;
    let executable = verdict
        .get("candidates")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|candidate| candidate.get("path").and_then(Value::as_str))
        .filter(|path| path.to_ascii_lowercase().ends_with(".exe"))
        .find_map(|path| contained_file(&base, path))?;
    Some(json!({
        "name": title, "source": "itch", "source_id": id.to_string(), "install_path": base,
        "executable": executable, "tags": []
    }))
}

fn itch_games_from_db(db: &Path) -> (Vec<Value>, Vec<String>) {
    let mut warnings = Vec::new();
    let copy = match StoreDbCopy::open(db) {
        Ok(copy) => copy,
        Err(error) => {
            warnings.push(format!("itch.io library could not be read: {error}"));
            return (Vec::new(), warnings);
        }
    };
    let rows = copy
        .conn()
        .prepare(
            "SELECT g.id, g.title, COALESCE(c.verdict, ''), COALESCE(l.path, ''), COALESCE(c.install_folder_name, '')
             FROM caves c JOIN games g ON g.id = c.game_id
             LEFT JOIN install_locations l ON l.id = c.install_location_id LIMIT ?1",
        )
        .and_then(|mut stmt| {
            stmt.query_map([MAX_ENTRIES as i64], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
        });
    match rows {
        Ok(rows) => (
            rows.iter()
                .filter_map(|(id, title, verdict, location, folder)| {
                    itch_game(*id, title, verdict, location, folder)
                })
                .collect(),
            warnings,
        ),
        Err(_) => {
            warnings.push("itch.io library format was not recognized.".into());
            (Vec::new(), warnings)
        }
    }
}

fn discover_itch() -> (Vec<Value>, Vec<String>) {
    match std::env::var_os("APPDATA").map(PathBuf::from) {
        Some(roaming) => {
            let db = roaming.join(r"itch\db\butler.db");
            if db.is_file() {
                itch_games_from_db(&db)
            } else {
                (Vec::new(), Vec::new())
            }
        }
        None => (Vec::new(), Vec::new()),
    }
}

/// Text of each `<tag ...>text</tag>` element with its start-tag attributes, in
/// document order. Enough for EA's flat installerdata.xml; no entities beyond
/// the five predefined ones are expanded.
fn xml_elements(xml: &str, tag: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let after = &rest[start + open.len()..];
        if !after.starts_with(|c: char| c == '>' || c.is_whitespace()) {
            rest = after;
            continue;
        }
        let Some(head_end) = after.find('>') else {
            break;
        };
        let attributes = after[..head_end].to_owned();
        let body = &after[head_end + 1..];
        let Some(end) = body.find(&close) else { break };
        let text = body[..end]
            .trim()
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&");
        found.push((attributes, text));
        rest = &body[end + close.len()..];
        if found.len() >= 256 {
            break;
        }
    }
    found
}

/// EA app (and Origin) games carry `__Installer\installerdata.xml` with their
/// titles, content IDs and the runtime executable.
fn ea_game(dir: &Path) -> Option<Value> {
    let xml = small_text(&dir.join(r"__Installer\installerdata.xml")).ok()?;
    let titles = xml_elements(&xml, "gameTitle");
    let title = titles
        .iter()
        .find(|(attributes, _)| attributes.contains("en_US"))
        .or_else(|| titles.first())
        .and_then(|(_, text)| store_title(text))
        .or_else(|| store_title(&filename(dir)))?;
    let runtime = xml.find("<runtime").map_or("", |at| &xml[at..]);
    let executable = xml_elements(runtime, "filePath")
        .into_iter()
        .map(|(_, path)| match path.rfind(']') {
            Some(at) => path[at + 1..].trim().to_owned(),
            None => path,
        })
        .filter(|path| path.to_ascii_lowercase().ends_with(".exe"))
        .find_map(|path| contained_file(dir, &path))?;
    let source_id = xml_elements(&xml, "contentID")
        .into_iter()
        .map(|(_, id)| id)
        .find(|id| !id.is_empty() && safe_text(id, 128))
        .unwrap_or_else(|| filename(dir).to_ascii_lowercase());
    Some(json!({
        "name": title, "source": "ea", "source_id": source_id, "install_path": dir,
        "executable": executable, "tags": []
    }))
}

fn ea_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    #[cfg(windows)]
    {
        for (var, folder) in [
            ("ProgramFiles", "EA Games"),
            ("ProgramFiles(x86)", "Origin Games"),
        ] {
            if let Some(prefix) = std::env::var_os(var) {
                add_root(&mut roots, PathBuf::from(prefix).join(folder));
            }
        }
        // The EA app stores a custom library folder in its user settings files.
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let settings = PathBuf::from(local).join(r"Electronic Arts\EA Desktop");
            if let Ok((entries, _)) = entries_at(&settings, 64) {
                for entry in entries {
                    let path = entry.path();
                    if extension(&path) != "ini" {
                        continue;
                    }
                    let Ok(text) = small_text(&path) else {
                        continue;
                    };
                    for line in text.lines() {
                        if let Some(value) = line.trim().strip_prefix("user.downloadinplacedir=") {
                            if let Some(dir) = existing_dir(value) {
                                add_root(&mut roots, dir);
                            }
                        }
                    }
                }
            }
        }
    }
    roots
}

fn discover_ea() -> (Vec<Value>, Vec<String>) {
    let mut games = Vec::new();
    let mut warnings = Vec::new();
    let mut ids = HashSet::new();
    let mut budget = MAX_ENTRIES;
    for root in ea_roots() {
        let Ok((entries, truncated)) = entries_at(&root, budget) else {
            continue;
        };
        budget = budget.saturating_sub(entries.len());
        if truncated {
            warnings.push(format!(
                "EA app scan reached its entry limit in {}",
                root.display()
            ));
        }
        for entry in entries {
            if !entry
                .file_type()
                .is_ok_and(|t| t.is_dir() && !t.is_symlink())
            {
                continue;
            }
            if let Some(game) = ea_game(&entry.path()) {
                if ids.insert(field(&game, "source_id").to_ascii_lowercase()) {
                    games.push(game);
                }
            }
        }
        if budget == 0 {
            break;
        }
    }
    (games, warnings)
}

/// Ubisoft Connect lists installs only in the registry
/// (HKLM\SOFTWARE\WOW6432Node\Ubisoft\Launcher\Installs\<id>\InstallDir).
/// Its games start through uplay:// links and are tracked by install folder.
fn ubisoft_game(id: &str, install: &str) -> Option<Value> {
    if id.is_empty() || id.len() > 10 || !id.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let dir = existing_dir(install)?;
    let title = store_title(&filename(&dir))?;
    Some(json!({
        "name": title, "source": "ubisoft", "source_id": id, "install_path": dir,
        "executable": "", "launch_uri": format!("uplay://launch/{id}/0"), "tags": []
    }))
}

#[cfg(windows)]
fn ubisoft_installs() -> Vec<(String, String)> {
    use std::ffi::c_void;
    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            hkey: isize,
            subkey: *const u16,
            options: u32,
            sam: u32,
            out: *mut isize,
        ) -> i32;
        fn RegEnumKeyExW(
            hkey: isize,
            index: u32,
            name: *mut u16,
            name_len: *mut u32,
            reserved: *mut u32,
            class: *mut u16,
            class_len: *mut u32,
            last_write: *mut c_void,
        ) -> i32;
        fn RegGetValueW(
            hkey: isize,
            subkey: *const u16,
            value: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut c_void,
            data_len: *mut u32,
        ) -> i32;
        fn RegCloseKey(hkey: isize) -> i32;
    }
    const HKEY_LOCAL_MACHINE: isize = 0x8000_0002_u32 as i32 as isize;
    const KEY_READ_WOW64_32: u32 = 0x20019 | 0x0200;
    const RRF_RT_REG_SZ: u32 = 0x0000_0002;
    let mut hkey: isize = 0;
    let path = wide(std::ffi::OsStr::new(r"SOFTWARE\Ubisoft\Launcher\Installs"));
    if unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            path.as_ptr(),
            0,
            KEY_READ_WOW64_32,
            &mut hkey,
        )
    } != 0
        || hkey == 0
    {
        return Vec::new();
    }
    let value = wide(std::ffi::OsStr::new("InstallDir"));
    let mut installs = Vec::new();
    let mut name = [0u16; 64];
    for index in 0..512_u32 {
        let mut len = name.len() as u32;
        let status = unsafe {
            RegEnumKeyExW(
                hkey,
                index,
                name.as_mut_ptr(),
                &mut len,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            break;
        }
        let Ok(id) = String::from_utf16(&name[..len as usize]) else {
            continue;
        };
        let child = wide(std::ffi::OsStr::new(&id));
        let mut buf = [0u16; 1024];
        let mut bytes = (buf.len() * 2) as u32;
        let status = unsafe {
            RegGetValueW(
                hkey,
                child.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status == 0 && bytes >= 2 {
            let len = (bytes as usize / 2).min(buf.len());
            if let Ok(dir) = String::from_utf16(&buf[..len]) {
                installs.push((id, dir.trim_end_matches('\0').to_owned()));
            }
        }
    }
    unsafe {
        RegCloseKey(hkey);
    }
    installs
}

fn discover_ubisoft() -> (Vec<Value>, Vec<String>) {
    #[cfg(windows)]
    {
        let games = ubisoft_installs()
            .iter()
            .filter_map(|(id, dir)| ubisoft_game(id, dir))
            .collect();
        (games, Vec::new())
    }
    #[cfg(not(windows))]
    (Vec::new(), Vec::new())
}

// Strict, bounded XML structure+attribute reader for MicrosoftGame.config.
// No DTD, CDATA, external entities, XInclude or remote resource processing.
// Unlike a start-tag regex, it rejects unmatched/misnested closing tags,
// duplicate XML attributes and a second root. Every requested field is only
// returned after the ENTIRE manifest has passed structure validation.
type XboxAttributes = HashMap<String, String>;

#[derive(Copy, Clone, Eq, PartialEq)]
enum ManifestKind {
    GdkGame,
    AppxPackage,
}

fn xbox_xml_tags(source: &str) -> Option<HashMap<&str, XboxAttributes>> {
    parse_manifest_xml(source, ManifestKind::GdkGame)
}

fn appx_xml_tags(source: &str) -> Option<HashMap<&str, XboxAttributes>> {
    parse_manifest_xml(source, ManifestKind::AppxPackage)
}

fn parse_manifest_xml(source: &str, kind: ManifestKind) -> Option<HashMap<&str, XboxAttributes>> {
    if source.len() > 128 * 1024 {
        return None;
    }
    let mut tags = HashMap::new();
    let mut remaining = source.trim_start_matches('\u{feff}');
    let mut visits = 0;
    let mut stack: Vec<&str> = Vec::new();
    let mut roots = 0;
    loop {
        let Some(start) = remaining.find('<') else {
            if !stack.is_empty()
                || !xml_text_valid(remaining)
                || (roots > 0 && !remaining.trim().is_empty())
            {
                return None;
            }
            break;
        };
        if !xml_text_valid(&remaining[..start])
            || (stack.is_empty() && !remaining[..start].trim().is_empty())
        {
            return None;
        }
        visits += 1;
        if visits > MAX_STORE_RECORDS {
            return None;
        }
        remaining = &remaining[start + 1..];
        if remaining.starts_with("!--") {
            let end = remaining.find("-->")?;
            if remaining[3..end].contains("--") {
                return None;
            }
            remaining = &remaining[end + 3..];
            continue;
        }
        if remaining.starts_with('?') {
            let end = remaining.find("?>")?;
            if end > 8_192 {
                return None;
            }
            remaining = &remaining[end + 2..];
            continue;
        }
        if remaining.starts_with('!') {
            return None;
        }
        // A '>' inside an XML quoted attribute isn't a tag terminator.
        // A raw '<' inside a tag is never valid.
        let mut quote = None;
        let mut end = None;
        for (index, byte) in remaining.bytes().enumerate() {
            match (quote, byte) {
                (Some(current), value) if value == current => quote = None,
                (None, b'\'' | b'"') => quote = Some(byte),
                (None, b'<') => return None,
                (None, b'>') => {
                    end = Some(index);
                    break;
                }
                _ => {}
            }
            if index > 8_192 {
                return None;
            }
        }
        let end = end?;
        if end > 8_192 {
            return None;
        }
        let body = remaining[..end].trim();
        remaining = &remaining[end + 1..];
        if let Some(close) = body.strip_prefix('/') {
            let close = close.trim();
            if !xml_name_valid(close) || stack.pop() != Some(close) {
                return None;
            }
            continue;
        }
        let (body, self_closing) = match body.strip_suffix('/') {
            Some(tag) => (tag.trim_end(), true),
            None => (body, false),
        };
        let name_len = body.find(char::is_whitespace).unwrap_or(body.len());
        let name = &body[..name_len];
        if !xml_name_valid(name) {
            return None;
        }
        if stack.is_empty() {
            roots += 1;
            let expected_root = match kind {
                ManifestKind::GdkGame => "Game",
                ManifestKind::AppxPackage => "Package",
            };
            if roots != 1 || name != expected_root {
                return None;
            }
        }
        if !self_closing && stack.len() >= 32 {
            return None;
        }
        let mut attrs = HashMap::new();
        let mut rest = &body[name_len..];
        while !rest.trim_start().is_empty() {
            rest = rest.trim_start();
            let key_len = rest
                .find(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | ':' | '-' | '.'))
                .unwrap_or(rest.len());
            if key_len == 0 || !xml_name_valid(&rest[..key_len]) || attrs.len() >= 64 {
                return None;
            }
            let key = &rest[..key_len];
            rest = rest[key_len..].trim_start();
            rest = rest.strip_prefix('=')?.trim_start();
            let quote = rest.chars().next()?;
            if quote != '"' && quote != '\'' {
                return None;
            }
            rest = &rest[1..];
            let stop = rest.find(quote)?;
            let value = &rest[..stop];
            if value.contains('<') {
                return None;
            }
            let decoded = xml_unescape_attribute(value)?;
            if attrs.insert(key.to_string(), decoded).is_some() {
                return None;
            }
            rest = &rest[stop + 1..];
            // XML attributes require whitespace separators; a sequence like
            // Name="x"Id="y" must not be accepted as a valid start tag.
            if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
                return None;
            }
        }
        match kind {
            ManifestKind::GdkGame => {
                // Well-formed XML alone does not establish trusted GDK semantics:
                // metadata elements must occupy their documented structural parent.
                // A nested/relocated Identity, ShellVisuals or Executable cannot
                // authorize a different product's executable.
                let valid_parent = match name {
                    "Identity" | "ShellVisuals" | "ExecutableList" => stack.as_slice() == ["Game"],
                    "Executable" => stack.as_slice() == ["Game", "ExecutableList"],
                    _ => true,
                };
                if !valid_parent {
                    return None;
                }
                if matches!(
                    name,
                    "Identity" | "ShellVisuals" | "ExecutableList" | "Executable"
                ) && tags.insert(name, attrs).is_some()
                {
                    return None;
                }
            }
            ManifestKind::AppxPackage => {
                if name == "Identity" {
                    if stack.as_slice() != ["Package"] || tags.insert("Identity", attrs).is_some() {
                        return None;
                    }
                } else if name == "Application" && stack.as_slice() == ["Package", "Applications"] {
                    tags.entry("Application").or_insert(attrs);
                } else if matches!(name, "uap:VisualElements" | "VisualElements")
                    && stack.as_slice() == ["Package", "Applications", "Application"]
                {
                    tags.entry(name).or_insert(attrs);
                }
            }
        }
        if !self_closing {
            stack.push(name);
        }
    }
    (roots == 1 && stack.is_empty()).then_some(tags)
}

fn xml_text_valid(text: &str) -> bool {
    if text.contains("]]>")
        || text
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return false;
    }
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        rest = &rest[start..];
        let Some(end) = rest.find(';').filter(|end| *end <= 13) else {
            return false;
        };
        if xml_unescape_attribute(&rest[..=end]).is_none() {
            return false;
        }
        rest = &rest[end + 1..];
    }
    true
}

fn xml_name_valid(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.bytes().enumerate().all(|(i, byte)| {
            byte.is_ascii_alphabetic()
                || byte == b'_'
                || byte == b':'
                || (i > 0 && (byte.is_ascii_digit() || byte == b'-' || byte == b'.'))
        })
}

fn xml_unescape_attribute(raw: &str) -> Option<String> {
    let mut result = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(index) = rest.find('&') {
        result.push_str(&rest[..index]);
        let escaped = &rest[index + 1..];
        let end = escaped.find(';').filter(|end| *end <= 12)?;
        let entity = &escaped[..end];
        let ch = match entity {
            "amp" => '&',
            "quot" => '"',
            "apos" => '\'',
            "lt" => '<',
            "gt" => '>',
            _ if entity.starts_with("#x") => {
                char::from_u32(u32::from_str_radix(&entity[2..], 16).ok()?)?
            }
            _ if entity.starts_with('#') => char::from_u32(entity[1..].parse::<u32>().ok()?)?,
            _ => return None,
        };
        if ch.is_control() {
            return None;
        }
        result.push(ch);
        rest = &escaped[end + 1..];
        if result.len() > 4_000 {
            return None;
        }
    }
    result.push_str(rest);
    if result.len() > 4_000 || result.chars().any(char::is_control) {
        return None;
    }
    Some(result)
}

struct XboxManifest {
    id: String,
    publisher: String,
    app_id: Option<String>,
    title: String,
    owner: PathBuf,
    executable: PathBuf,
    visuals: XboxAttributes,
    executable_attributes: XboxAttributes,
}

/// Deterministic Windows AppxPackaging PublisherId: first 8 bytes of SHA-256
/// over the UTF-16LE-encoded Identity Publisher, formatted as 13 Crockford
/// Base32 characters (e.g., Microsoft Corporation -> "8wekyb3d8bbwe").
fn compute_xbox_publisher_id(publisher: &str) -> String {
    use sha2::{Digest, Sha256};
    const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
    let mut utf16 = Vec::with_capacity(publisher.len() * 2);
    for unit in publisher.encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    let digest = Sha256::digest(&utf16);
    let mut first8 = [0u8; 8];
    first8.copy_from_slice(&digest[..8]);
    let bits = u64::from_be_bytes(first8);
    let mut out = String::with_capacity(13);
    for i in 0..13 {
        let idx = if i < 12 {
            ((bits >> (59 - i * 5)) & 0x1F) as usize
        } else {
            ((bits & 0x0F) << 1) as usize
        };
        out.push(ALPHABET[idx] as char);
    }
    out
}

fn valid_xbox_app_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn read_xbox_manifest(root: &Path, file: &Path) -> Option<XboxManifest> {
    let bytes = crate::files::read_regular_bounded(file, 128 * 1024).ok()?;
    let doc = std::str::from_utf8(&bytes).ok()?;
    let mut tags = xbox_xml_tags(doc)?;
    let identity = tags.remove("Identity")?;
    let id = identity.get("Name")?;
    let publisher = identity.get("Publisher")?;
    if !valid_app_id(id) || !safe_text(publisher, 256) {
        return None;
    }
    // Most Gaming Services installations keep the manifest and executable in
    // <title>/Content. Keep the title-level root for identity and deduplication.
    let owner = if filename(root).eq_ignore_ascii_case("Content") {
        root.parent().unwrap_or(root)
    } else {
        root
    };
    let visuals = tags.remove("ShellVisuals")?;
    let title = visuals
        .get("DefaultDisplayName")
        .filter(|name| valid_title(name) && !name.starts_with("ms-resource:"))
        .cloned()
        .unwrap_or_else(|| clean_name(&filename(owner)));
    if !valid_title(&title) {
        return None;
    }
    let executable_attributes = tags.remove("Executable")?;
    if executable_attributes
        .get("IsDevOnly")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
        || executable_attributes
            .get("TargetDeviceFamily")
            .is_some_and(|v| !v.eq_ignore_ascii_case("PC"))
    {
        return None;
    }
    let executable = executable_attributes
        .get("Name")
        .and_then(|name| contained_file(root, name))
        .filter(|file| extension(file) == "exe" && !ignored_executable(file))?;
    let app_id = executable_attributes
        .get("Id")
        .filter(|v| valid_xbox_app_id(v))
        .cloned();
    Some(XboxManifest {
        id: id.clone(),
        publisher: publisher.clone(),
        app_id,
        title,
        owner: owner.to_path_buf(),
        executable,
        visuals,
        executable_attributes,
    })
}

fn xbox_from_manifest(root: &Path, file: &Path) -> Option<Value> {
    let manifest = read_xbox_manifest(root, file)?;
    let mut launch_uri = String::new();
    if let Some(app_id) = manifest.app_id.as_deref() {
        let pfn = format!(
            "{}_{}",
            manifest.id,
            compute_xbox_publisher_id(&manifest.publisher)
        );
        let candidate = format!("shell:AppsFolder\\{pfn}!{app_id}");
        if validate_shell_apps_folder_uri(&candidate) {
            launch_uri = candidate;
        }
    }
    Some(json!({
        "name": manifest.title,
        "source": "xbox",
        "source_id": manifest.id,
        "install_path": manifest.owner,
        "executable": manifest.executable,
        "launch_uri": launch_uri,
        "tags": []
    }))
}

/// Resolve official Microsoft GDK logo assets from the installed package's
/// MicrosoftGame.config. These are *icons*, not portrait store covers.
/// Resolve paths only after verifying the same package identity + executable
/// that our Xbox discovery accepted, and never escape the package directory.
pub(crate) fn xbox_logo_paths(game: &Value) -> Vec<PathBuf> {
    if game["source"] != "xbox" {
        return vec![];
    }
    let Some(source_id) = game["source_id"].as_str() else {
        return vec![];
    };
    let Some(install_path) = game["install_path"].as_str() else {
        return vec![];
    };
    let owner = Path::new(install_path);
    if !owner.is_absolute() || owner.as_os_str().len() > 4_000 {
        return vec![];
    }
    let Some(owner_canonical) = fs::canonicalize(owner).ok() else {
        return vec![];
    };
    let mut images = Vec::new();
    for root in [owner.to_path_buf(), owner.join("Content")] {
        let Ok(manifest) = fs::canonicalize(root.join("MicrosoftGame.config")) else {
            continue;
        };
        if !manifest.starts_with(&owner_canonical) {
            continue;
        }
        let Some(discovered) = read_xbox_manifest(&root, &manifest) else {
            continue;
        };
        if discovered.id != source_id
            || !fs::canonicalize(&discovered.owner).is_ok_and(|path| path == owner_canonical)
        {
            continue;
        }
        // A manually reassigned executable must not inherit artwork from a
        // different game merely because the old Xbox identity was retained.
        if let Some(saved) = game["executable"]
            .as_str()
            .filter(|value| !value.is_empty())
        {
            let Ok(verified) = fs::canonicalize(&discovered.executable) else {
                continue;
            };
            if !fs::canonicalize(saved).is_ok_and(|path| path == verified) {
                continue;
            }
        }
        let visual_keys = [
            ("OverrideSquare480x480Logo", true),
            ("OverrideLogo", true),
            ("OverrideSquare44x44Logo", true),
            ("Square480x480Logo", false),
            ("Square150x150Logo", false),
            ("Square44x44Logo", false),
            ("StoreLogo", false),
        ];
        for (key, override_asset) in visual_keys {
            let relative = if override_asset {
                discovered.executable_attributes.get(key)
            } else {
                discovered.visuals.get(key)
            };
            let Some(relative) = relative else { continue };
            if !relative.to_ascii_lowercase().ends_with(".png") {
                continue;
            }
            let Some(path) = contained_file(&root, relative) else {
                continue;
            };
            if !fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_file()) {
                continue;
            }
            // Returning the already-resolved regular file rather than a path
            // through a junction avoids re-traversing an untrusted path when
            // the artwork layer reads and hashes the PNG.
            let Some(canonical) = fs::canonicalize(path).ok() else {
                continue;
            };
            if !canonical.starts_with(&owner_canonical) {
                continue;
            }
            if !images.contains(&canonical) {
                images.push(canonical);
            }
        }
        // One verified config is sufficient; never mix identities or roots.
        break;
    }
    // Fallback: inspect AppxManifest.xml for packaged Microsoft Store / Game Pass titles.
    if images.is_empty() {
        let appx = owner.join("AppxManifest.xml");
        if let Ok(bytes) = crate::files::read_regular_bounded(&appx, 128 * 1024) {
            if let Ok(doc) = std::str::from_utf8(&bytes) {
                if let Some(tags) = appx_xml_tags(doc) {
                    let identity_ok = tags
                        .get("Identity")
                        .and_then(|attrs| attrs.get("Name"))
                        .is_some_and(|name| name.eq_ignore_ascii_case(source_id));
                    if identity_ok {
                        let visuals = tags
                            .get("uap:VisualElements")
                            .or_else(|| tags.get("VisualElements"));
                        if let Some(visuals) = visuals {
                            for attr in ["Square150x150Logo", "Square44x44Logo", "Wide310x150Logo"]
                            {
                                if let Some(raw) = visuals.get(attr) {
                                    if let Some(path) = contained_file(owner, raw) {
                                        if extension(&path) == "png" {
                                            if let Ok(canonical) = fs::canonicalize(&path) {
                                                if canonical.starts_with(&owner_canonical)
                                                    && !images.contains(&canonical)
                                                {
                                                    images.push(canonical);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    images
}

fn appx_family_name(full_name: &str) -> Option<String> {
    let first_sep = full_name.find('_')?;
    let last_sep = full_name.rfind('_')?;
    if first_sep >= last_sep {
        return None;
    }
    let name = &full_name[..first_sep];
    let publisher_id = &full_name[last_sep + 1..];
    if !valid_app_id(name)
        || publisher_id.len() != 13
        || !publisher_id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        return None;
    }
    Some(format!("{name}_{publisher_id}"))
}

fn is_non_game_appx_package(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    const EXACT: &[&str] = &[
        "microsoft.xboxapp",
        "microsoft.gamingapp",
        "microsoft.gamingservices",
        "microsoft.xboxgamingoverlay",
        "microsoft.xboxidentityprovider",
        "microsoft.xboxspeechtotextoverlay",
        "microsoft.xbox.tcui",
        "microsoft.storepurchaseapp",
        "microsoft.desktopappinstaller",
        "microsoft.windowsstore",
        "microsoft.screensketch",
        "microsoft.paint",
        "microsoft.powershell",
        "microsoft.sechealthui",
        "microsoft.gethelp",
        "microsoft.getstarted",
        "microsoft.todos",
        "microsoft.yourphone",
        "microsoft.zunemusic",
        "microsoft.zunevideo",
        "microsoft.people",
        "microsoft.clipchamp",
        "microsoft.photos",
        "microsoft.windowsterminal",
        "microsoft.windowsnotepad",
        "microsoft.windowscalculator",
        "microsoft.windowscamera",
        "microsoft.windowssoundrecorder",
        "microsoft.windowsalarms",
        "microsoft.windowsfeedbackhub",
        "microsoft.windowsmaps",
        "microsoft.directxruntime",
        "microsoft.heifimageextension",
        "microsoft.vp9videoextensions",
        "microsoft.webmediaextensions",
    ];
    if EXACT.contains(&lower.as_str()) {
        return true;
    }
    [
        "microsoft.windows.",
        "microsoftwindows.",
        "windows.",
        "microsoft.vclibs",
        "microsoft.ui.",
        "microsoft.net.",
        "microsoft.services.",
        "microsoft.microsoftedge",
        "microsoft.edge",
        "microsoft.office",
        "microsoft.onedrive",
        "microsoft.outlook",
        "microsoft.teams",
        "microsoft.copilot",
        "microsoft.bing",
        "microsoft.languageexperiencepack",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
}

fn xml_inner_text<'a>(doc: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = doc.find(&open)? + open.len();
    let end = doc[start..].find(&close)? + start;
    let text = doc[start..end].trim();
    (!text.is_empty()).then_some(text)
}

fn appx_has_gaming_signal(doc: &str, root: &Path) -> bool {
    let lower = doc.to_ascii_lowercase();
    let root_lower = root.to_string_lossy().to_ascii_lowercase();
    if root_lower.contains("xboxgames") {
        return true;
    }
    [
        "microsoft.gamingservices",
        "microsoft.xboxlive",
        "xboxlive",
        "gamingservices",
        "gameconfig",
        "category=\"game\"",
        "windows.game",
        "uap:category=\"game\"",
    ]
    .iter()
    .any(|signal| lower.contains(signal))
}

fn xbox_from_appx_manifest(
    root: &Path,
    manifest: &Path,
    package_family_name: &str,
    reg_display_name: Option<&str>,
) -> Option<Value> {
    let bytes = crate::files::read_regular_bounded(manifest, 128 * 1024).ok()?;
    let doc = std::str::from_utf8(&bytes).ok()?;
    if !appx_has_gaming_signal(doc, root) {
        return None;
    }
    let tags = appx_xml_tags(doc)?;
    let identity = tags.get("Identity")?;
    let id = identity.get("Name")?;
    let publisher = identity.get("Publisher")?;
    if !valid_app_id(id) || !safe_text(publisher, 256) || is_non_game_appx_package(id) {
        return None;
    }
    let application = tags.get("Application")?;
    let app_id = application.get("Id").filter(|v| valid_xbox_app_id(v))?;
    let pfn = if !package_family_name.is_empty() {
        package_family_name.to_string()
    } else {
        format!("{id}_{}", compute_xbox_publisher_id(publisher))
    };
    let launch_uri = format!("shell:AppsFolder\\{pfn}!{app_id}");
    if !validate_shell_apps_folder_uri(&launch_uri) {
        return None;
    }
    let visuals = tags
        .get("uap:VisualElements")
        .or_else(|| tags.get("VisualElements"));
    let usable_name = |candidate: &str| {
        let trimmed = candidate.trim();
        valid_title(trimmed) && !trimmed.starts_with("ms-resource:") && !trimmed.starts_with("@{")
    };
    let title = visuals
        .and_then(|v| v.get("DisplayName"))
        .map(String::as_str)
        .filter(|s| usable_name(s))
        .or_else(|| xml_inner_text(doc, "DisplayName").filter(|s| usable_name(s)))
        .or_else(|| reg_display_name.filter(|s| usable_name(s)))
        .map(str::to_owned)
        .unwrap_or_else(|| clean_name(&filename(root)));
    if !valid_title(&title) {
        return None;
    }
    let executable = application
        .get("Executable")
        .and_then(|name| contained_file(root, name))
        .filter(|file| extension(file) == "exe" && !ignored_executable(file))
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    Some(json!({
        "name": title,
        "source": "xbox",
        "source_id": id,
        "install_path": root,
        "executable": executable,
        "launch_uri": launch_uri,
        "tags": []
    }))
}

#[cfg(windows)]
fn enumerate_windows_appx_packages() -> Vec<(String, PathBuf, Option<String>)> {
    use std::ffi::c_void;
    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            hkey: isize,
            subkey: *const u16,
            options: u32,
            sam_desired: u32,
            phk_result: *mut isize,
        ) -> i32;
        fn RegEnumKeyExW(
            hkey: isize,
            index: u32,
            name: *mut u16,
            lpcch_name: *mut u32,
            reserved: *mut u32,
            class: *mut u16,
            lpcch_class: *mut u32,
            last_write_time: *mut c_void,
        ) -> i32;
        fn RegGetValueW(
            hkey: isize,
            subkey: *const u16,
            value: *const u16,
            flags: u32,
            pdw_type: *mut u32,
            pv_data: *mut c_void,
            pcb_data: *mut u32,
        ) -> i32;
        fn RegCloseKey(hkey: isize) -> i32;
    }
    const HKEY_CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
    const KEY_READ: u32 = 0x20019;
    const RRF_RT_REG_SZ: u32 = 0x0000_0002;
    const PACKAGES_PATH: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";

    let mut hkey: isize = 0;
    let subkey = wide(std::ffi::OsStr::new(PACKAGES_PATH));
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) } != 0
        || hkey == 0
    {
        return Vec::new();
    }
    let read_reg_sz = |parent: isize, child: &[u16], value_name: &str| -> Option<String> {
        let val = wide(std::ffi::OsStr::new(value_name));
        let mut buf = [0u16; 1024];
        let mut bytes = (buf.len() * 2) as u32;
        let status = unsafe {
            RegGetValueW(
                parent,
                child.as_ptr(),
                val.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status == 0 && bytes >= 2 {
            let len = (bytes as usize / 2).min(buf.len());
            String::from_utf16(&buf[..len])
                .ok()
                .map(|s| s.trim_end_matches('\0').trim().to_string())
                .filter(|s| !s.is_empty())
        } else {
            None
        }
    };
    let mut results = Vec::new();
    let mut name_buf = [0u16; 512];
    for index in 0..1024_u32 {
        let mut len = name_buf.len() as u32;
        let status = unsafe {
            RegEnumKeyExW(
                hkey,
                index,
                name_buf.as_mut_ptr(),
                &mut len,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            break;
        }
        let Ok(pkg_full) = String::from_utf16(&name_buf[..len as usize]) else {
            continue;
        };
        let Some(pfn) = appx_family_name(&pkg_full) else {
            continue;
        };
        let child_wide = wide(std::ffi::OsStr::new(&pkg_full));
        let Some(root_str) = read_reg_sz(hkey, &child_wide, "PackageRootFolder") else {
            continue;
        };
        let lower_root = root_str.to_ascii_lowercase();
        if lower_root.contains(r"\windows\systemapps\")
            || lower_root.contains(r"\windows\immersivecontrolpanel")
            || lower_root.contains(r"\windows\system32")
        {
            continue;
        }
        let root = PathBuf::from(&root_str);
        if safe_text(&root_str, 4_000) && root.is_absolute() && root.is_dir() {
            let display = read_reg_sz(hkey, &child_wide, "DisplayName");
            results.push((pfn, root, display));
        }
    }
    unsafe {
        RegCloseKey(hkey);
    }
    results
}

#[cfg(not(windows))]
fn enumerate_windows_appx_packages() -> Vec<(String, PathBuf, Option<String>)> {
    Vec::new()
}

fn discover_xbox_appx(seen: &mut HashSet<String>) -> Vec<Value> {
    let mut games = Vec::new();
    for (pfn, root, display_name) in enumerate_windows_appx_packages() {
        let mut found = None;
        for dir in [root.clone(), root.join("Content")] {
            let gdk = dir.join("MicrosoftGame.config");
            if fs::symlink_metadata(&gdk).is_ok_and(|m| m.is_file()) {
                if let Some(game) = xbox_from_manifest(&dir, &gdk) {
                    found = Some(game);
                    break;
                }
            }
        }
        if found.is_none() {
            let appx = root.join("AppxManifest.xml");
            if fs::symlink_metadata(&appx).is_ok_and(|m| m.is_file()) {
                found = xbox_from_appx_manifest(&root, &appx, &pfn, display_name.as_deref());
            }
        }
        if let Some(game) = found {
            let id = field(&game, "source_id").to_ascii_lowercase();
            if !id.is_empty() && seen.insert(id) {
                games.push(game);
            }
        }
    }
    games
}

fn discover_xbox_roots(roots: &[PathBuf]) -> (Vec<Value>, Vec<String>) {
    let mut games = Vec::new();
    let mut warnings = Vec::new();
    let mut seen = HashSet::new();
    let mut budget = MAX_ENTRIES;
    let mut manifests_left = 512usize;
    for root in roots.iter().take(MAX_ROOTS) {
        if !root.is_dir() || budget == 0 || manifests_left == 0 {
            continue;
        }
        let mut candidates = vec![root.to_path_buf()];
        if let Ok((items, truncated)) = entries_at(root, budget) {
            budget -= items.len();
            if truncated {
                warnings.push("Xbox metadata scan reached its entry limit.".into());
            }
            for item in items {
                if item
                    .file_type()
                    .is_ok_and(|kind| kind.is_dir() && !kind.is_symlink())
                {
                    candidates.push(item.path());
                }
            }
        }
        for game_root in candidates {
            for dir in [game_root.clone(), game_root.join("Content")] {
                if manifests_left == 0 {
                    break;
                }
                let manifest = dir.join("MicrosoftGame.config");
                let safe = fs::canonicalize(&game_root)
                    .ok()
                    .zip(fs::canonicalize(&manifest).ok())
                    .is_some_and(|(parent, file)| file.starts_with(&parent))
                    && fs::symlink_metadata(&manifest).is_ok_and(|meta| meta.is_file());
                if !safe {
                    continue;
                }
                manifests_left -= 1;
                if let Some(game) = xbox_from_manifest(&dir, &manifest) {
                    let id = field(&game, "source_id").to_ascii_lowercase();
                    if seen.insert(id) {
                        games.push(game);
                    }
                } else {
                    warnings.push(format!("Xbox GDK manifest is inaccessible, incomplete, or lacks a verified PC executable: {}", manifest.display()));
                }
            }
        }
    }
    if manifests_left == 0 {
        warnings.push("Xbox manifest scan reached its metadata processing limit.".into());
    }
    if !games.is_empty() {
        warnings.push("Xbox GDK metadata verifies an installed PC executable, but packaged games may require Gaming Services identity activation; direct executable launch is not guaranteed.".into());
    }
    (games, warnings)
}

fn discover_xbox(settings: &Value) -> (Vec<Value>, Vec<String>) {
    let mut roots = Vec::new();
    #[cfg(windows)]
    {
        let drive = std::env::var("SystemDrive")
            .ok()
            .filter(|drive| {
                drive.len() == 2
                    && drive.ends_with(':')
                    && drive.as_bytes()[0].is_ascii_alphabetic()
            })
            .unwrap_or_else(|| "C:".to_string());
        add_root(&mut roots, PathBuf::from(format!(r"{}\XboxGames", drive)));
    }
    if let Some(folders) = settings.get("libraryFolders").and_then(Value::as_array) {
        for folder in folders.iter().take(60).filter_map(Value::as_str) {
            if !safe_text(folder, 4_000) {
                continue;
            }
            let root = PathBuf::from(folder);
            add_root(&mut roots, root.clone());
            add_root(&mut roots, root.join("XboxGames"));
        }
    }
    let (mut games, warnings) = discover_xbox_roots(&roots);
    let mut seen: HashSet<String> = games
        .iter()
        .map(|g| field(g, "source_id").to_ascii_lowercase())
        .collect();
    games.extend(discover_xbox_appx(&mut seen));
    (games, warnings)
}

fn valid_artwork_token(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    stem.len() == 36
        && stem.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-')
        && matches!(
            ext.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "webp"
        )
}

/// On-demand read-only scan flagging missing executables, moved install paths,
/// and missing or broken cover files without mutating files or database rows.
pub fn check_library_health(games: &[Value], artwork_dir: &Path) -> Value {
    let mut checked = 0_usize;
    let mut healthy = 0_usize;
    let mut missing_executable = 0_usize;
    let mut missing_install_path = 0_usize;
    let mut broken_cover = 0_usize;
    let mut missing_cover = 0_usize;
    let mut issues = Vec::new();
    for game in games.iter().take(100_000) {
        let Some(id) = game.get("id").and_then(Value::as_str) else {
            continue;
        };
        checked += 1;
        let exe = field(game, "executable");
        let install_path = field(game, "install_path");
        let cover = field(game, "cover");
        let mut problems = Vec::new();
        if !exe.is_empty() && !fs::metadata(Path::new(exe)).is_ok_and(|m| m.is_file()) {
            missing_executable += 1;
            problems.push("missing_executable");
        }
        if !install_path.is_empty()
            && !fs::metadata(Path::new(install_path)).is_ok_and(|m| m.is_dir())
        {
            missing_install_path += 1;
            problems.push("missing_install_path");
        }
        if cover.is_empty() {
            missing_cover += 1;
            problems.push("missing_cover");
        } else if !valid_artwork_token(cover)
            || !fs::symlink_metadata(artwork_dir.join(cover))
                .is_ok_and(|m| m.is_file() && m.len() >= 8)
        {
            broken_cover += 1;
            problems.push("broken_cover");
        }
        if problems.is_empty() {
            healthy += 1;
        } else {
            let severity: u8 = if problems.contains(&"missing_executable")
                || problems.contains(&"missing_install_path")
            {
                0
            } else if problems.contains(&"broken_cover") {
                1
            } else {
                2
            };
            issues.push((
                severity,
                field(game, "name").to_ascii_lowercase(),
                json!({
                    "id": id,
                    "name": field(game, "name"),
                    "source": field(game, "source"),
                    "play_status": field(game, "play_status"),
                    "hidden": game["hidden"] == true,
                    "executable": exe,
                    "install_path": install_path,
                    "cover": cover,
                    "problems": problems,
                }),
            ));
        }
    }
    issues.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let truncated = issues.len() > 500;
    let items: Vec<Value> = issues
        .into_iter()
        .take(500)
        .map(|(_, _, item)| item)
        .collect();
    json!({
        "checked": checked,
        "healthy": healthy,
        "summary": {
            "missingExecutable": missing_executable,
            "missingInstallPath": missing_install_path,
            "brokenCover": broken_cover,
            "missingCover": missing_cover
        },
        "issues": items,
        "truncated": truncated
    })
}

/// Storefront IDs are the identity of separately launchable products, even
/// when two editions or an expansion share a single executable. File-path
/// suppression applies only to untrusted folder/manual discoveries. This
/// matches Electron discovery's authoritative-store-first policy.
fn append_discovered_game(
    game: Value,
    all: &mut Vec<Value>,
    seen: &mut HashSet<String>,
    seen_files: &mut HashSet<String>,
    store_dirs: &mut HashSet<String>,
) -> bool {
    let source = field(&game, "source");
    let source_id = field(&game, "source_id");
    let file = field(&game, "executable").to_ascii_lowercase();
    let folder = field(&game, "install_path").to_ascii_lowercase();
    let uri = field(&game, "launch_uri");
    let key = if !source_id.is_empty() {
        format!("{source}:{source_id}").to_ascii_lowercase()
    } else if !file.is_empty() {
        format!("file:{file}")
    } else {
        format!("uri:{uri}")
    };
    let untrusted = matches!(source, "folder" | "manual");
    if seen.contains(&key)
        || (untrusted && !file.is_empty() && seen_files.contains(&file))
        || (source == "folder" && store_dirs.contains(&folder))
    {
        return false;
    }
    seen.insert(key);
    if !file.is_empty() {
        seen_files.insert(file);
    }
    if !untrusted && !folder.is_empty() {
        store_dirs.insert(folder);
    }
    all.push(game);
    true
}

/// Store metadata and only explicitly configured library folders are scanned.
pub fn discover_games(settings: &Value) -> Result<Value, String> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    enum DiscoverTask<'a> {
        Provider(&'static str, fn() -> (Vec<Value>, Vec<String>)),
        Xbox(&'a Value),
        Folder(PathBuf),
    }

    let mut roots = Vec::new();
    if let Some(folders) = settings.get("libraryFolders").and_then(Value::as_array) {
        if folders.len() > 60 {
            return Err("Too many library folders (maximum 60).".into());
        }
        for path in folders {
            if let Some(path) = path.as_str() {
                if safe_text(path, 4_000) {
                    add_root(&mut roots, PathBuf::from(path));
                }
            }
        }
    }

    let mut tasks = Vec::with_capacity(9 + roots.len());
    for (provider, discover) in [
        ("steam", discover_steam as fn() -> (Vec<Value>, Vec<String>)),
        ("epic", discover_epic),
        ("gog", discover_gog),
        ("battlenet", discover_battlenet),
        ("ea", discover_ea),
        ("ubisoft", discover_ubisoft),
        ("amazon", discover_amazon),
        ("itch", discover_itch),
    ] {
        tasks.push(DiscoverTask::Provider(provider, discover));
    }
    tasks.push(DiscoverTask::Xbox(settings));
    for root in roots {
        tasks.push(DiscoverTask::Folder(root));
    }

    let slots: Vec<Mutex<Option<(&'static str, Option<PathBuf>, Vec<Value>, Vec<String>, u128)>>> =
        (0..tasks.len()).map(|_| Mutex::new(None)).collect();
    let next_index = AtomicUsize::new(0);
    let workers = tasks.len().min(4).max(1);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let idx = next_index.fetch_add(1, Ordering::Relaxed);
                let Some(task) = tasks.get(idx) else {
                    break;
                };
                let tick = Instant::now();
                let (provider, folder_path, games, notes) = match task {
                    DiscoverTask::Provider(provider, discover) => {
                        let (games, notes) = discover();
                        (*provider, None, games, notes)
                    }
                    DiscoverTask::Xbox(settings) => {
                        let (games, notes) = discover_xbox(settings);
                        ("xbox", None, games, notes)
                    }
                    DiscoverTask::Folder(root) => {
                        let (games, notes) = scan_folder(root, MAX_ENTRIES, 5);
                        ("folder", Some(root.clone()), games, notes)
                    }
                };
                if let Ok(mut guard) = slots[idx].lock() {
                    *guard = Some((
                        provider,
                        folder_path,
                        games,
                        notes,
                        tick.elapsed().as_millis(),
                    ));
                }
            });
        }
    });

    let mut all = Vec::new();
    let mut warnings = Vec::new();
    let mut diagnostics = Vec::new();
    let mut seen = HashSet::new();
    let mut seen_files = HashSet::new();
    let mut store_dirs = HashSet::new();
    let mut append = |provider: &str,
                      path: Option<&Path>,
                      games: Vec<Value>,
                      notes: Vec<String>,
                      ms: u128| {
        let count = games.len();
        let num_warnings = notes.len();
        warnings.extend(notes);
        for game in games {
            append_discovered_game(game, &mut all, &mut seen, &mut seen_files, &mut store_dirs);
        }
        let mut diag = json!({"provider":provider,"status":if num_warnings>0 {"warning"}else{"ok"},
            "games":count,"warnings":num_warnings,"durationMs":ms.min(u64::MAX as u128) as u64});
        if let Some(path) = path {
            diag["path"] = json!(path);
        }
        diagnostics.push(diag);
    };

    for slot in slots {
        if let Ok(mut guard) = slot.lock() {
            if let Some((provider, path, games, notes, ms)) = guard.take() {
                append(provider, path.as_deref(), games, notes, ms);
            }
        }
    }
    Ok(json!({"games":all,"warnings":warnings,"diagnostics":diagnostics}))
}

/// Strict validation for Windows packaged app launch targets:
/// `shell:AppsFolder\<PackageFamilyName>!<AppId>`.
/// Rejects arbitrary `shell:` CLSIDs, folder aliases, whitespace, traversal,
/// and non-Crockford publisher hashes.
fn validate_shell_apps_folder_uri(raw: &str) -> bool {
    const PREFIX: &str = "shell:AppsFolder\\";
    if raw.len() <= PREFIX.len() || raw.len() > 256 || !safe_text(raw, 256) {
        return false;
    }
    if !raw[..PREFIX.len()].eq_ignore_ascii_case(PREFIX) {
        return false;
    }
    let rest = &raw[PREFIX.len()..];
    if rest
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | ':' | '"' | '\''))
    {
        return false;
    }
    let Some((pfn, app_id)) = rest.split_once('!') else {
        return false;
    };
    if app_id.contains('!') || !valid_xbox_app_id(app_id) {
        return false;
    }
    let Some((pkg_name, pub_id)) = pfn.rsplit_once('_') else {
        return false;
    };
    if pkg_name.len() < 3
        || pkg_name.len() > 50
        || pkg_name.starts_with('.')
        || pkg_name.ends_with('.')
        || pkg_name.contains("..")
        || !pkg_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        return false;
    }
    pub_id.len() == 13
        && pub_id.bytes().all(|b| {
            matches!(
                b.to_ascii_lowercase(),
                b'0'..=b'9'
                    | b'a'..=b'h'
                    | b'j'
                    | b'k'
                    | b'm'
                    | b'n'
                    | b'p'..=b't'
                    | b'v'..=b'z'
            )
        })
}

fn validate_uri(raw: &str) -> Result<(), String> {
    if !safe_text(raw, 2_048) || raw.chars().any(char::is_whitespace) {
        return Err("Invalid launch URI. Use a supported game-launcher link.".into());
    }
    if raw.len() >= 6 && raw[..6].eq_ignore_ascii_case("shell:") {
        if validate_shell_apps_folder_uri(raw) {
            return Ok(());
        }
        return Err(
            "Invalid Windows AppsFolder URI. Use shell:AppsFolder\\PackageFamilyName!AppId.".into(),
        );
    }
    let parsed = url::Url::parse(raw)
        .map_err(|_| "Invalid launch URI. Use a supported game-launcher link.".to_string())?;
    if ![
        "steam",
        "com.epicgames.launcher",
        "goggalaxy",
        "heroic",
        "uplay",
        "ubisoftconnect",
        "origin",
        "ea",
        "battlenet",
        "amazon-games",
    ]
    .contains(&parsed.scheme())
    {
        return Err("Unsupported launch URI scheme.".into());
    }
    Ok(())
}

struct DirectSession {
    child: Child,
    clock: SessionClock,
    registered: bool,
}

struct SessionClock {
    started: u64,
}

// Windows QueryUnbiasedInterruptTime excludes time spent suspended, unlike
// elapsed wall time. Ticks are in 100 ns units. On other systems use monotonic
// time.
#[cfg(windows)]
fn awake_ticks() -> u64 {
    #[link(name = "kernel32")]
    extern "system" {
        fn QueryUnbiasedInterruptTime(ticks: *mut u64) -> i32;
    }
    let mut ticks = 0_u64;
    if unsafe { QueryUnbiasedInterruptTime(&mut ticks) } != 0 {
        ticks
    } else {
        0
    }
}

#[cfg(not(windows))]
fn awake_ticks() -> u64 {
    static CLOCK_ORIGIN: OnceLock<Instant> = OnceLock::new();
    CLOCK_ORIGIN
        .get_or_init(Instant::now)
        .elapsed()
        .as_nanos()
        .checked_div(100)
        .unwrap_or(0)
        .min(u64::MAX as u128) as u64
}

impl SessionClock {
    fn new() -> Self {
        Self {
            started: awake_ticks(),
        }
    }
    fn seconds(&self) -> u64 {
        (awake_ticks().saturating_sub(self.started) / 10_000_000).min(7 * 24 * 3_600)
    }
}

static DIRECT: OnceLock<Mutex<HashMap<String, DirectSession>>> = OnceLock::new();
fn direct() -> &'static Mutex<HashMap<String, DirectSession>> {
    DIRECT.get_or_init(|| Mutex::new(HashMap::new()))
}

fn valid_launch_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    key.len() <= 128
        && (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn collect_launch_env(
    base: Option<&Value>,
    extra: Option<&Value>,
) -> Result<Vec<(String, String)>, String> {
    let mut merged = std::collections::BTreeMap::new();
    for source in [base, extra].into_iter().flatten() {
        let Some(obj) = source.as_object() else {
            if source.is_null() {
                continue;
            }
            return Err("Environment variables are invalid.".into());
        };
        if obj.len() > 40 {
            return Err("Too many environment variables configured.".into());
        }
        for (k, v) in obj {
            let key = k.trim();
            if !valid_launch_env_key(key) {
                return Err(format!("Invalid environment variable name: {key}"));
            }
            let val = v
                .as_str()
                .ok_or("Environment variable values must be text.")?;
            if val.chars().count() > 2_048 || val.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
                return Err(format!("Invalid environment variable value for {key}."));
            }
            merged.insert(key.to_owned(), val.to_owned());
        }
    }
    if merged.len() > 40 {
        return Err("Too many environment variables configured.".into());
    }
    Ok(merged.into_iter().collect())
}

/// Launches a validated URI in the system's registered protocol handler or
/// starts an executable directly without a shell. Supports optional per-game
/// launch profile selection and environment variable overrides.
pub fn launch_game_with_profile(game: &Value, profile_id: Option<&str>) -> Result<Value, String> {
    let id = field(game, "id");
    if id.is_empty() || id.len() > 256 {
        return Err("Invalid game identifier.".into());
    }
    let profile = match profile_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(pid) => {
            let found = game
                .get("launch_profiles")
                .and_then(Value::as_array)
                .and_then(|arr| arr.iter().find(|p| field(p, "id") == pid));
            match found {
                Some(p) => Some(p),
                None => return Err("Launch profile not found.".into()),
            }
        }
        None => None,
    };

    let uri = if let Some(p) = profile {
        let p_uri = field(p, "launch_uri");
        let p_exe = field(p, "executable");
        if !p_uri.is_empty() {
            p_uri
        } else if !p_exe.is_empty() {
            ""
        } else {
            field(game, "launch_uri")
        }
    } else {
        field(game, "launch_uri")
    };
    if !uri.is_empty() {
        validate_uri(uri)?;
        open_external(uri)?;
        let message = if uri.len() >= 17 && uri[..17].eq_ignore_ascii_case("shell:AppsFolder\\") {
            "Opened via Windows AppsFolder."
        } else {
            "Opened in the linked game launcher."
        };
        return Ok(json!({"mode":"external","tracked":false,"message":message}));
    }

    let executable = profile
        .map(|p| field(p, "executable"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| field(game, "executable"));
    if executable.is_empty() {
        return Err("Select a game executable in Edit Game before launching.".into());
    }
    let exe = require_absolute_file(executable)?;
    let fallback = exe
        .parent()
        .ok_or("Executable parent directory is unavailable.")?;
    let working_override = profile
        .map(|p| field(p, "working_dir"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| field(game, "working_dir"));
    let working = if working_override.is_empty() {
        fallback.to_path_buf()
    } else {
        PathBuf::from(working_override)
    };
    if !working.is_absolute() || !working.is_dir() {
        return Err("Working directory is missing or invalid.".into());
    }
    let profile_args = profile
        .and_then(|p| p.get("launch_args"))
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty());
    let args = if let Some(arr) = profile_args {
        arr.clone()
    } else {
        let raw_args = game
            .get("launch_args")
            .cloned()
            .unwrap_or_else(|| json!([]));
        raw_args
            .as_array()
            .ok_or("Launch arguments are invalid.")?
            .clone()
    };
    if args.len() > 80
        || args.iter().any(|v| {
            v.as_str()
                .is_none_or(|s| s.len() > 1024 || s.contains('\0'))
        })
    {
        return Err("Launch arguments are invalid.".into());
    }
    let env_vars = collect_launch_env(
        game.get("launch_env"),
        profile.and_then(|p| p.get("launch_env")),
    )?;
    let mut active = direct()
        .lock()
        .map_err(|_| "Process tracker unavailable.")?;
    if active.contains_key(id) {
        return Err("This game already has a tracked session running.".into());
    }
    if active.len() >= MAX_SESSIONS {
        return Err("Too many tracked game sessions.".into());
    }
    let mut cmd = Command::new(&exe);
    cmd.args(args.iter().filter_map(Value::as_str))
        .current_dir(working)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (k, v) in env_vars {
        cmd.env(k, v);
    }
    let child = cmd
        .spawn()
        .map_err(|error| format!("Could not launch {}: {error}", field(game, "name")))?;
    let pid = child.id();
    if !watched_process_names(game).is_empty() {
        // Process-watch rules: the started executable may be a launcher or
        // bootstrapper that exits while the game keeps running, so playtime
        // follows the listed processes (activity tracking), not this child.
        drop(child);
        return Ok(json!({"mode":"external","pid":pid,"tracked":false,"message":"Game launched."}));
    }
    active.insert(
        id.to_owned(),
        DirectSession {
            child,
            clock: SessionClock::new(),
            registered: false,
        },
    );
    Ok(json!({"mode":"process","pid":pid,"tracked":true,"message":"Game launched."}))
}

pub fn acknowledge_direct_session(id: &str) {
    if let Ok(mut sessions) = direct().lock() {
        if let Some(session) = sessions.get_mut(id) {
            session.registered = true;
        }
    }
}

pub fn forget_game(id: &str) {
    if let Ok(mut sessions) = direct().lock() {
        sessions.remove(id);
    }
    if let Ok(mut sessions) = activity().lock() {
        sessions.remove(id);
    }
}

pub fn poll_sessions(launching: &HashSet<String>) -> Result<Value, String> {
    let mut active = direct()
        .lock()
        .map_err(|_| "Process tracker unavailable.")?;
    Ok(poll_direct_sessions(&mut active, launching))
}

fn poll_direct_sessions(
    active: &mut HashMap<String, DirectSession>,
    launching: &HashSet<String>,
) -> Value {
    let mut completed = Vec::new();
    let mut running = Vec::new();
    let mut checkpoints = Vec::new();
    let mut unregistered = Vec::new();
    let mut first_error = None;
    for (id, session) in active.iter_mut() {
        if launching.contains(id) {
            continue;
        }
        match session.child.try_wait() {
            Ok(None) => {
                running.push(id.clone());
                checkpoints.push(json!({"game_id":id,"seconds":session.clock.seconds()}));
                if !session.registered {
                    unregistered.push(id.clone());
                }
            }
            Ok(Some(status)) => completed.push(
                json!({"game_id":id,"seconds":session.clock.seconds(),"exitCode":status.code(),"registered":session.registered}),
            ),
            Err(error) => {
                first_error.get_or_insert_with(|| format!("Unable to check game process: {error}"));
            }
        }
    }
    for result in &completed {
        active.remove(field(result, "game_id"));
    }
    json!({"completed":completed,"runningIds":running,"checkpoints":checkpoints,"unregistered":unregistered,"error":first_error})
}

/// Called on app shutdown. The processes remain alive; the returned durations
/// must be committed to SQLite before the backend closes its connection.
pub fn stop_sessions() -> Result<Value, String> {
    let mut finished = Vec::new();
    let mut direct = direct()
        .lock()
        .map_err(|_| "Process tracker unavailable.")?;
    for (id, session) in direct.drain() {
        finished.push(json!({"game_id":id,"seconds":session.clock.seconds()}));
    }
    let mut activity = activity()
        .lock()
        .map_err(|_| "Activity tracker unavailable.")?;
    for (id, session) in activity.drain() {
        finished.push(json!({"game_id":id,"seconds":session.clock.seconds()}));
    }
    Ok(json!({"completed":finished}))
}

pub fn inspect_game_file(executable: &str) -> Result<Value, String> {
    inspect_game_file_internal(executable, true)
}

pub fn inspect_game_title(executable: &str) -> Result<Value, String> {
    inspect_game_file_internal(executable, false)
}

fn inspect_game_file_internal(executable: &str, scan_artwork: bool) -> Result<Value, String> {
    let file = require_absolute_file(executable)?;
    let parent = file.parent().ok_or("Game directory unavailable.")?;
    let product = read_windows_product_name(&file);
    let (name, fallback, kind) = game_file_title(&file, product.as_deref());
    let local_artwork = if scan_artwork {
        find_nearby_artwork(&file, &name)
    } else {
        None
    };
    let local_banner = if scan_artwork {
        find_nearby_banner(&file, &name)
    } else {
        None
    };
    Ok(
        json!({"executable":file,"name":name,"suggested_name":fallback,
        "recognized":matches!(kind, "executable" | "metadata" | "folder"),
        "name_source":kind,"working_dir":parent,
        "cover":"","banner":"","icon":"","cover_source":"",
        "local_artwork":local_artwork,"local_banner":local_banner}),
    )
}

fn find_nearby_artwork(executable: &Path, game_name: &str) -> Option<PathBuf> {
    let root = executable.parent()?;
    let norm = |s: &str| {
        s.chars()
            .filter(char::is_ascii_alphanumeric)
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let key = norm(game_name);
    let mut candidates = Vec::new();
    for (dir, penalty) in [("", 0), ("artwork", 2), ("art", 3), ("images", 4)] {
        let location = root.join(dir);
        let Ok((items, excess)) = entries_at(&location, 5_001) else {
            continue;
        };
        if excess || items.len() > 5_000 {
            continue;
        }
        for item in items {
            let path = item.path();
            if !item.file_type().is_ok_and(|t| t.is_file())
                || !["png", "jpg", "jpeg", "webp"].contains(&extension(&path).as_str())
            {
                continue;
            }
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let normalized = norm(stem);
            let mut score = match normalized.as_str() {
                "cover" => 100,
                "poster" => 99,
                "boxart" => 98,
                "keyart" => 97,
                "library600x900" => 95,
                "verticalcover" => 94,
                "folder" => 90,
                "artwork" => 85,
                "capsule" => 75,
                _ => 0,
            };
            if normalized == key
                || normalized == format!("{key}cover")
                || normalized == format!("{key}poster")
            {
                score = score.max(82);
            }
            if score > penalty {
                candidates.push((path, score - penalty));
            }
        }
    }
    candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    candidates.into_iter().take(16).find_map(|(path, _)| {
        let bytes = crate::files::read_regular_bounded(&path, 15 * 1024 * 1024).ok()?;
        if is_portrait_image(&bytes) {
            Some(path)
        } else {
            None
        }
    })
}

fn find_nearby_banner(executable: &Path, game_name: &str) -> Option<PathBuf> {
    let root = executable.parent()?;
    let norm = |s: &str| {
        s.chars()
            .filter(char::is_ascii_alphanumeric)
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let key = norm(game_name);
    let mut candidates = Vec::new();
    for (dir, penalty) in [("", 0), ("artwork", 2), ("art", 3), ("images", 4)] {
        let location = root.join(dir);
        let Ok((items, excess)) = entries_at(&location, 5_001) else {
            continue;
        };
        if excess || items.len() > 5_000 {
            continue;
        }
        for item in items {
            let path = item.path();
            if !item.file_type().is_ok_and(|t| t.is_file())
                || !["png", "jpg", "jpeg", "webp"].contains(&extension(&path).as_str())
            {
                continue;
            }
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let normalized = norm(stem);
            let mut score = match normalized.as_str() {
                "banner" => 100,
                "hero" => 99,
                "libraryhero" => 98,
                "backdrop" => 96,
                "background" => 94,
                "header" => 92,
                "keyartwide" => 90,
                _ => 0,
            };
            if !key.is_empty()
                && (normalized == format!("{key}banner")
                    || normalized == format!("{key}hero")
                    || normalized == format!("{key}header"))
            {
                score = score.max(85);
            }
            if score > penalty {
                candidates.push((path, score - penalty));
            }
        }
    }
    candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    candidates.into_iter().take(16).find_map(|(path, _)| {
        let bytes = crate::files::read_regular_bounded(&path, 15 * 1024 * 1024).ok()?;
        if is_landscape_banner(&bytes) {
            Some(path)
        } else {
            None
        }
    })
}

fn is_landscape_banner(bytes: &[u8]) -> bool {
    let Some((width, height)) = image_dimensions(bytes) else {
        return false;
    };
    width >= 320
        && height >= 120
        && width <= 4096
        && height <= 4096
        && (width as f64) / (height as f64) >= 1.25
        && (width as f64) / (height as f64) <= 4.5
}

fn is_portrait_image(bytes: &[u8]) -> bool {
    let Some((width, height)) = image_dimensions(bytes) else {
        return false;
    };
    width >= 80
        && height >= 120
        && width <= 4096
        && height <= 4096
        && (width as f64) / (height as f64) >= 0.5
        && (width as f64) / (height as f64) <= 0.85
}

fn image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) && bytes.len() >= 24 {
        return Some((
            u32::from_be_bytes(bytes[16..20].try_into().ok()?),
            u32::from_be_bytes(bytes[20..24].try_into().ok()?),
        ));
    }
    if bytes.len() >= 30 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let kind = &bytes[12..16];
        if kind == b"VP8X" {
            let width = 1
                + u32::from(bytes[24])
                + (u32::from(bytes[25]) << 8)
                + (u32::from(bytes[26]) << 16);
            let height = 1
                + u32::from(bytes[27])
                + (u32::from(bytes[28]) << 8)
                + (u32::from(bytes[29]) << 16);
            return Some((width, height));
        }
        if kind == b"VP8 " && bytes[23..26] == [0x9d, 0x01, 0x2a] {
            let width = u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3fff;
            let height = u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3fff;
            return Some((width as u32, height as u32));
        }
        if kind == b"VP8L" && bytes.len() >= 25 && bytes[20] == 0x2f {
            let width = 1 + (((bytes[22] as u32 & 0x3f) << 8) | bytes[21] as u32);
            let height = 1
                + (((bytes[24] as u32 & 0x0f) << 10)
                    | ((bytes[23] as u32) << 2)
                    | ((bytes[22] as u32 & 0xc0) >> 6));
            return Some((width, height));
        }
    }
    if !bytes.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let mut at = 2_usize;
    while at + 3 < bytes.len() {
        if bytes[at] != 0xff {
            return None;
        }
        at += 1;
        while at < bytes.len() && bytes[at] == 0xff {
            at += 1;
        }
        let marker = *bytes.get(at)?;
        at += 1;
        if marker == 0xd9 || marker == 0xda {
            break;
        }
        if marker == 0xd8 || marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            continue;
        }
        if at + 2 > bytes.len() {
            return None;
        }
        let size = u16::from_be_bytes([bytes[at], bytes[at + 1]]) as usize;
        if size < 2 || at + size > bytes.len() {
            return None;
        }
        if matches!(marker,0xc0..=0xc3|0xc5..=0xc7|0xc9..=0xcb|0xcd..=0xcf) {
            if size < 7 {
                return None;
            }
            let height = u16::from_be_bytes([bytes[at + 3], bytes[at + 4]]) as u32;
            let width = u16::from_be_bytes([bytes[at + 5], bytes[at + 6]]) as u32;
            return Some((width, height));
        }
        at += size;
    }
    None
}

pub fn open_game_folder(game: &Value) -> Result<Value, String> {
    let install = field(game, "install_path");
    let executable = field(game, "executable");
    let path = if !install.is_empty() {
        PathBuf::from(install)
    } else if !executable.is_empty() {
        PathBuf::from(executable)
            .parent()
            .ok_or("Installation folder is unavailable.")?
            .to_path_buf()
    } else {
        return Err("Installation folder is unavailable.".into());
    };
    open_path(&path.to_string_lossy())
}

pub fn open_path(path: &str) -> Result<Value, String> {
    if !safe_text(path, 4_000) {
        return Err("Installation folder is unavailable.".into());
    }
    let path = Path::new(path);
    if !path.is_absolute() || !path.is_dir() {
        return Err("Installation folder is unavailable.".into());
    }
    open_directory(path)?;
    Ok(json!(true))
}

#[cfg(windows)]
fn wide(value: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    value.encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn shell_open(target: &std::ffi::OsStr) -> Result<(), String> {
    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: isize,
            operation: *const u16,
            file: *const u16,
            params: *const u16,
            dir: *const u16,
            show: i32,
        ) -> isize;
    }
    let command = wide(std::ffi::OsStr::new("open"));
    let file = wide(target);
    let status = unsafe {
        ShellExecuteW(
            0,
            command.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
        )
    };
    if status <= 32 {
        Err(format!(
            "Windows could not open the selected target (ShellExecute code {status})."
        ))
    } else {
        Ok(())
    }
}

#[cfg(windows)]
fn open_external(uri: &str) -> Result<(), String> {
    shell_open(std::ffi::OsStr::new(uri))
}
#[cfg(not(windows))]
fn open_external(_uri: &str) -> Result<(), String> {
    Err("Opening linked launcher protocols is unsupported on this platform.".into())
}
#[cfg(windows)]
fn open_directory(path: &Path) -> Result<(), String> {
    shell_open(path.as_os_str())
}
#[cfg(not(windows))]
fn open_directory(_path: &Path) -> Result<(), String> {
    Err("Opening folders is unsupported on this platform.".into())
}

#[cfg(windows)]
fn list_running_executables() -> Result<Vec<PathBuf>, String> {
    #[repr(C)]
    struct ProcessEntry {
        size: u32,
        usage: u32,
        pid: u32,
        heap: usize,
        module_id: u32,
        threads: u32,
        parent: u32,
        priority: i32,
        flags: u32,
        name: [u16; 260],
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> isize;
        fn Process32FirstW(handle: isize, entry: *mut ProcessEntry) -> i32;
        fn Process32NextW(handle: isize, entry: *mut ProcessEntry) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
        fn QueryFullProcessImageNameW(
            handle: isize,
            flags: u32,
            path: *mut u16,
            length: *mut u32,
        ) -> i32;
        fn CloseHandle(handle: isize) -> i32;
    }
    const SNAP_PROCESS: u32 = 0x00000002;
    const QUERY_LIMITED: u32 = 0x1000;
    let snapshot = unsafe { CreateToolhelp32Snapshot(SNAP_PROCESS, 0) };
    if snapshot == -1 {
        return Err(format!(
            "Cannot enumerate Windows processes: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mut result = Vec::new();
    let mut item = ProcessEntry {
        size: std::mem::size_of::<ProcessEntry>() as u32,
        usage: 0,
        pid: 0,
        heap: 0,
        module_id: 0,
        threads: 0,
        parent: 0,
        priority: 0,
        flags: 0,
        name: [0; 260],
    };
    let mut more = unsafe { Process32FirstW(snapshot, &mut item) };
    if more == 0 {
        let error = std::io::Error::last_os_error();
        unsafe { CloseHandle(snapshot) };
        return Err(format!("Cannot read Windows process inventory: {error}"));
    }
    const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
    let mut path = vec![0u16; 1024];
    while more != 0 && result.len() < 10_000 {
        let handle = unsafe { OpenProcess(QUERY_LIMITED, 0, item.pid) };
        if handle != 0 {
            let mut ok = false;
            let mut length = path.len() as u32;
            loop {
                if unsafe { QueryFullProcessImageNameW(handle, 0, path.as_mut_ptr(), &mut length) }
                    != 0
                {
                    ok = true;
                    break;
                }
                if std::io::Error::last_os_error().raw_os_error() == Some(ERROR_INSUFFICIENT_BUFFER)
                    && path.len() < 32_768
                {
                    path.resize((path.len() * 2).min(32_768), 0);
                    length = path.len() as u32;
                    continue;
                }
                break;
            }
            if ok {
                if let Ok(name) = String::from_utf16(&path[..length as usize]) {
                    if name.to_ascii_lowercase().ends_with(".exe") {
                        result.push(PathBuf::from(name));
                    }
                }
            }
            unsafe { CloseHandle(handle) };
        }
        more = unsafe { Process32NextW(snapshot, &mut item) };
    }
    unsafe { CloseHandle(snapshot) };
    Ok(result)
}

#[cfg(not(windows))]
fn list_running_executables() -> Result<Vec<PathBuf>, String> {
    Err("Windows process inventory is unsupported on this platform.".into())
}

fn normalize_windows_path(value: &str) -> String {
    value
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
        .trim_start_matches(r"\\?\")
        .to_string()
}

fn activity_title_key(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn store_and_manual_alias(store: &Value, alias: &Value) -> bool {
    if !FOLDER_TRACKED_SOURCES.contains(&field(store, "source"))
        || !["manual", "folder"].contains(&field(alias, "source"))
        || !Path::new(field(store, "install_path")).is_absolute()
    {
        return false;
    }
    let folder = normalize_windows_path(field(store, "install_path"));
    let executable = normalize_windows_path(field(alias, "executable"));
    let title = activity_title_key(field(store, "name"));
    !folder.is_empty()
        && !executable.is_empty()
        && !title.is_empty()
        && title == activity_title_key(field(alias, "name"))
        && executable.starts_with(&format!("{folder}\\"))
}

pub fn installation_alias_ids(games: &Value, requested_id: &str) -> HashSet<String> {
    let Some(entries) = games.as_array() else {
        return HashSet::new();
    };
    let Some(requested) = entries
        .iter()
        .find(|game| field(game, "id") == requested_id)
    else {
        return HashSet::new();
    };
    entries
        .iter()
        .filter(|game| {
            field(game, "id") != requested_id
                && (store_and_manual_alias(game, requested)
                    || store_and_manual_alias(requested, game))
        })
        .map(|game| field(game, "id").to_owned())
        .collect()
}

fn suppress_store_for_direct_alias(
    games: &Value,
    found: &mut HashSet<String>,
    direct: &HashSet<String>,
) {
    let Some(entries) = games.as_array() else {
        return;
    };
    for store in entries {
        let id = field(store, "id");
        if found.contains(id)
            && entries.iter().any(|alias| {
                direct.contains(field(alias, "id")) && store_and_manual_alias(store, alias)
            })
        {
            found.remove(id);
        }
    }
}

/// Lower-cased `.exe` names a game asks to be tracked by (its process-watch rules).
fn watched_process_names(game: &Value) -> Vec<String> {
    game.get("watch_processes")
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(|name| name.trim().to_ascii_lowercase())
                .filter(|name| name.ends_with(".exe") && !name.contains(['/', '\\']))
                .collect()
        })
        .unwrap_or_default()
}

fn match_game_processes(games: &Value, inventory: &[PathBuf]) -> HashSet<String> {
    let mut exact: HashMap<String, HashSet<String>> = HashMap::new();
    let mut folders: HashMap<String, HashSet<String>> = HashMap::new();
    let mut named: HashMap<String, HashSet<String>> = HashMap::new();
    let Some(games) = games.as_array() else {
        return HashSet::new();
    };
    for game in games {
        let id = field(game, "id");
        if id.is_empty() {
            continue;
        }
        let watched = watched_process_names(game);
        if !watched.is_empty() {
            // The rules are the complete list of what counts as playing: the
            // game's own executable may be a mod manager or launcher that stays
            // open, so neither it nor the install folder is matched as well.
            for name in watched {
                named.entry(name).or_default().insert(id.to_string());
            }
            continue;
        }
        let executable = field(game, "executable");
        if !executable.is_empty()
            && Path::new(executable).is_absolute()
            && (!ignored_executable(Path::new(executable))
                || ["manual", "folder"].contains(&field(game, "source")))
        {
            exact
                .entry(normalize_windows_path(executable))
                .or_default()
                .insert(id.to_string());
        }
        let source = field(game, "source");
        let folder = field(game, "install_path");
        if !FOLDER_TRACKED_SOURCES.contains(&source) || !Path::new(folder).is_absolute() {
            continue;
        }
        let path = Path::new(folder);
        let generic = [
            "games",
            "program files",
            "program files (x86)",
            "users",
            "downloads",
            "steamapps",
            "common",
            "epic games",
            "ea games",
            "origin games",
            "ubisoft game launcher",
            "amazon games",
        ];
        if path.parent().is_none()
            || generic.contains(&filename(path).to_ascii_lowercase().as_str())
        {
            continue;
        }
        folders
            .entry(normalize_windows_path(folder))
            .or_default()
            .insert(id.to_string());
    }
    let mut found = HashSet::new();
    for file in inventory {
        if extension(file) != "exe" || !file.is_absolute() {
            continue;
        }
        // Explicit process-watch rules: a name listed by exactly one game counts
        // as that game wherever it runs from (launcher- or mod-manager-started).
        if let Some(ids) = named.get(&filename(file).to_ascii_lowercase()) {
            if ids.len() == 1 {
                found.extend(ids.iter().cloned());
            }
        }
        let key = normalize_windows_path(&file.to_string_lossy());
        if let Some(ids) = exact.get(&key) {
            if ids.len() == 1 {
                found.extend(ids.iter().cloned());
            }
            continue;
        }
        if ignored_executable(file) {
            continue;
        }
        let mut parent = file.parent();
        while let Some(dir) = parent {
            if let Some(ids) = folders.get(&normalize_windows_path(&dir.to_string_lossy())) {
                if ids.len() == 1 {
                    found.extend(ids.iter().cloned());
                }
                break;
            }
            parent = dir.parent();
        }
    }
    // Only confidently identical titles coalesce. A separate game or DLC can
    // legitimately be installed beneath the same root, and must retain time.
    for store in games {
        let store_id = field(store, "id");
        if !found.contains(store_id) || !FOLDER_TRACKED_SOURCES.contains(&field(store, "source")) {
            continue;
        }
        for alias in games {
            let alias_id = field(alias, "id");
            if found.contains(alias_id) && store_and_manual_alias(store, alias) {
                found.remove(alias_id);
            }
        }
    }
    found
}

struct ActivitySession {
    clock: SessionClock,
    misses: u8,
    first_miss: Option<u64>,
    registered: bool,
}

static ACTIVITY: OnceLock<Mutex<HashMap<String, ActivitySession>>> = OnceLock::new();
fn activity() -> &'static Mutex<HashMap<String, ActivitySession>> {
    ACTIVITY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn discard_activity_for_direct(
    sessions: &mut HashMap<String, ActivitySession>,
    direct_ids: &HashSet<String>,
) {
    // A direct child is authoritative over provisional detection. Never
    // discard an already-registered activity session; its SQLite record
    // still needs its own completion. The launch reservation prevents
    // registered activity and direct launch from overlapping.
    for id in direct_ids {
        if sessions.get(id).is_some_and(|session| !session.registered) {
            sessions.remove(id);
        }
    }
}

fn observe_activity_session(sessions: &mut HashMap<String, ActivitySession>, id: &str) -> bool {
    if let Some(active) = sessions.get_mut(id) {
        active.misses = 0;
        active.first_miss = None;
        // An unsuccessful DB start must be attempted again on the next
        // observation, not quietly marked tracked only in native memory.
        return !active.registered;
    }
    if sessions.len() >= MAX_SESSIONS {
        return false;
    }
    sessions.insert(
        id.to_string(),
        ActivitySession {
            clock: SessionClock::new(),
            misses: 0,
            first_miss: None,
            registered: false,
        },
    );
    true
}

fn has_trackable_activity_target(entries: &[Value]) -> bool {
    entries.iter().any(|game| {
        if field(game, "id").is_empty() {
            return false;
        }
        if !watched_process_names(game).is_empty() {
            return true;
        }
        let executable = field(game, "executable");
        if !executable.is_empty() && Path::new(executable).is_absolute() {
            return true;
        }
        let source = field(game, "source");
        let folder = field(game, "install_path");
        FOLDER_TRACKED_SOURCES.contains(&source) && Path::new(folder).is_absolute()
    })
}

/// Process observation for launcher URI games. Two missing inventories are
/// required before a session is finished, and query errors leave state intact.
/// `started` and `finished` belong to the DB integration layer.
pub fn poll_activity(games: &Value) -> Result<Value, String> {
    let entries = games.as_array().ok_or("Expected a game list.")?;
    let active_empty = activity()
        .lock()
        .map_err(|_| "Activity tracker unavailable.")?
        .is_empty();
    if active_empty && !has_trackable_activity_target(entries) {
        return Ok(json!({"started":[],"finished":[],"runningIds":[],"checkpoints":[]}));
    }
    let inventory = list_running_executables()?;
    let mut found = match_game_processes(games, &inventory);
    let direct_ids = direct()
        .lock()
        .map_err(|_| "Process tracker unavailable.")?
        .keys()
        .cloned()
        .collect::<HashSet<_>>();
    suppress_store_for_direct_alias(games, &mut found, &direct_ids);
    let eligible = entries
        .iter()
        .filter_map(|g| g.get("id").and_then(Value::as_str))
        .map(str::to_string)
        .collect::<HashSet<_>>();
    let mut state = activity()
        .lock()
        .map_err(|_| "Activity tracker unavailable.")?;
    discard_activity_for_direct(&mut state, &direct_ids);
    let mut started = Vec::new();
    let mut finished = Vec::new();
    for id in found
        .iter()
        .filter(|id| !direct_ids.contains(*id) && eligible.contains(*id))
    {
        if observe_activity_session(&mut state, id) {
            started.push(id.clone());
        }
    }
    let mut remove = Vec::new();
    for (id, active) in state.iter_mut() {
        if found.contains(id) && eligible.contains(id) {
            continue;
        }
        if active.misses == 0 {
            active.first_miss = Some(active.clock.seconds());
        }
        active.misses += 1;
        if active.misses >= 2 || !eligible.contains(id) {
            finished.push(json!({"game_id":id,"seconds":active.first_miss.unwrap_or_else(||active.clock.seconds())}));
            remove.push(id.clone());
        }
    }
    for id in remove {
        state.remove(&id);
    }
    let mut running = state.keys().cloned().collect::<Vec<_>>();
    running.sort();
    let checkpoints = state
        .iter()
        .map(|(id, session)| json!({"game_id":id,"seconds":session.clock.seconds()}))
        .collect::<Vec<_>>();
    Ok(
        json!({"started":started,"finished":finished,"runningIds":running,"checkpoints":checkpoints}),
    )
}

/// The native tracker must only consider a session registered after its
/// corresponding SQLite row has been durably created.
pub fn acknowledge_activity_session(id: &str) {
    if let Ok(mut sessions) = activity().lock() {
        if let Some(session) = sessions.get_mut(id) {
            session.registered = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinct_store_ids_can_share_an_executable_without_losing_expansions() {
        let exe = r"C:\Games\Example\SharedLauncher.exe";
        let install = r"C:\Games\Example";
        let mut all = Vec::new();
        let mut seen = HashSet::new();
        let mut seen_files = HashSet::new();
        let mut store_dirs = HashSet::new();
        let mut append = |game| {
            append_discovered_game(game, &mut all, &mut seen, &mut seen_files, &mut store_dirs)
        };
        assert!(append(json!({
            "name":"Example","source":"epic","source_id":"base",
            "install_path":install,"executable":exe
        })));
        assert!(append(json!({
            "name":"Example Expansion","source":"epic","source_id":"expansion",
            "install_path":install,"executable":exe
        })));
        assert!(!append(json!({
            "name":"Example duplicate","source":"epic","source_id":"BASE",
            "install_path":install,"executable":exe
        })));
        assert!(!append(json!({
            "name":"Folder alias","source":"folder","install_path":install,
            "executable":exe
        })));
        assert!(!append(json!({
            "name":"Folder install alias","source":"folder","install_path":install,
            "executable":r"C:\Games\Example\Other.exe"
        })));
        assert!(append(json!({
            "name":"Independent Title","source":"epic","source_id":"other",
            "install_path":r"C:\Games\Other","executable":r"C:\Games\Other\Other.exe"
        })));
        assert_eq!(all.len(), 3);
        assert_eq!(all[0]["source_id"], "base");
        assert_eq!(all[1]["source_id"], "expansion");
        assert_eq!(all[2]["source_id"], "other");
        let verified = json!([
            {"id":"base","name":"Example","source":"epic","source_id":"base",
                "install_path":install,"executable":exe},
            {"id":"expansion","name":"Example Expansion","source":"epic",
                "source_id":"expansion","install_path":install,"executable":exe}
        ]);
        assert!(installation_alias_ids(&verified, "base").is_empty());
        assert!(installation_alias_ids(&verified, "expansion").is_empty());
        #[cfg(windows)]
        assert!(
            match_game_processes(&verified, &[PathBuf::from(exe)]).is_empty(),
            "same-executable store IDs are ambiguous for background detection"
        );
        let store_records = json!([
            {"id":"base","name":"Example","source":"epic","source_id":"base",
                "install_path":install,"executable":exe},
            {"id":"expansion","name":"Example Expansion","source":"epic",
                "source_id":"expansion","install_path":install,"executable":exe}
        ]);
        assert!(installation_alias_ids(&store_records, "base").is_empty());
        assert!(installation_alias_ids(&store_records, "expansion").is_empty());
        #[cfg(windows)]
        assert!(
            match_game_processes(&store_records, &[PathBuf::from(exe)]).is_empty(),
            "an ambiguous shared executable must not create two background sessions"
        );
    }

    #[test]
    fn gog_shared_folder_manifests_keep_two_real_store_ids() {
        let root = std::env::temp_dir().join(format!("orbit-gog-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("GameMain.exe"), b"fixture; do not execute").unwrap();
        for (manifest, id, title) in [
            ("goggame-111.info", "111", "Example Game"),
            ("goggame-222.info", "222", "Independent Expansion"),
            ("goggame-333.info", "111", "Duplicate Record"),
        ] {
            fs::write(
                root.join(manifest),
                json!({
                    "gameId":id,"name":title,
                    "playTasks":[{"type":"FileTask","path":"GameMain.exe","isPrimary":true}]
                })
                .to_string(),
            )
            .unwrap();
        }
        let entries = entries_at(&root, 32).unwrap().0;
        let mut warnings = Vec::new();
        let games = gog_from_dir(&root, &entries, &mut warnings);
        let ids = games
            .iter()
            .map(|game| field(game, "source_id").to_string())
            .collect::<HashSet<_>>();
        assert_eq!(ids, HashSet::from(["111".to_string(), "222".to_string()]));
        assert_eq!(games.len(), 2, "distinct launchable IDs must be preserved");
        assert!(games.iter().all(|game| field(game, "source") == "gog"));
        assert!(games
            .iter()
            .all(|game| field(game, "executable").ends_with("GameMain.exe")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gog_filename_and_embedded_product_identity_must_match_exactly() {
        let root = std::env::temp_dir().join(format!("orbit-gog-id-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("GameMain.exe"), b"fixture; never executed").unwrap();
        for (file, embedded) in [
            ("goggame-900.info", "901"),
            ("goggame-0901.info", "901"),
            ("GOGGAME-0900.INFO", "0900"),
        ] {
            fs::write(
                root.join(file),
                json!({
                    "gameId":embedded,
                    "name":"Sample Expansion",
                    "playTasks":[{"type":"FileTask","path":"GameMain.exe","isPrimary":true}]
                })
                .to_string(),
            )
            .unwrap();
        }
        let entries = entries_at(&root, 32).unwrap().0;
        let mut warnings = Vec::new();
        let games = gog_from_dir(&root, &entries, &mut warnings);
        assert_eq!(
            games.len(),
            1,
            "mismatched GOG product IDs must fail closed"
        );
        assert_eq!(games[0]["source_id"], "0900");
        fs::remove_dir_all(root).unwrap();
    }

    fn pb_chunk(field: u64, payload: &[u8]) -> Vec<u8> {
        fn put_varint(out: &mut Vec<u8>, mut value: u64) {
            while value >= 0x80 {
                out.push((value as u8 & 0x7f) | 0x80);
                value >>= 7;
            }
            out.push(value as u8);
        }
        let mut out = Vec::new();
        put_varint(&mut out, (field << 3) | 2);
        put_varint(&mut out, payload.len() as u64);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn battlenet_protobuf_discovers_only_installed_game_records() {
        let settings = pb_chunk(1, b"C:/Games/Diablo IV");
        let mut product = pb_chunk(2, b"fenris");
        product.extend(pb_chunk(3, &settings));
        let mut agent = pb_chunk(2, b"agent");
        agent.extend(pb_chunk(3, &settings));
        let mut bytes = pb_chunk(1, &product);
        bytes.extend(pb_chunk(1, &agent));
        bytes.extend(pb_chunk(1, &product));
        assert_eq!(
            battlenet_products(&bytes).unwrap(),
            vec![("fenris".into(), "C:/Games/Diablo IV".into())]
        );
        assert!(battlenet_products(&[0x0a, 0x7f, 0x01]).is_err());
        assert!(
            battlenet_products(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02])
                .is_err()
        );
        assert!(battlenet_products(&vec![0; MANIFEST_BYTES as usize + 1]).is_err());
    }

    #[test]
    fn battlenet_scan_skips_stale_directory_without_install_metadata() {
        let root =
            std::env::temp_dir().join(format!("orbit-bnet-fixture-{}", uuid::Uuid::new_v4()));
        let directory = root.join("Diablo IV");
        fs::create_dir_all(&directory).unwrap();
        let file = root.join("product.db");
        let path = directory.to_str().unwrap();
        let settings = pb_chunk(1, path.as_bytes());
        let mut product = pb_chunk(2, b"fenris");
        product.extend(pb_chunk(3, &settings));
        fs::write(&file, pb_chunk(1, &product)).unwrap();
        assert!(discover_battlenet_at(&file).0.is_empty());
        fs::write(directory.join(".build.info"), b"fixture, not executed").unwrap();
        assert!(
            discover_battlenet_at(&file).0.is_empty(),
            "metadata alone must not import an unlaunchable record"
        );
        let executable = directory.join("Diablo IV.exe");
        fs::write(&executable, b"fixture, not executed").unwrap();
        let discovered = discover_battlenet_at(&file).0;
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0]["source"], "battlenet");
        assert_eq!(discovered[0]["source_id"], "fenris");
        assert_eq!(discovered[0]["name"], "Diablo IV");
        assert_eq!(discovered[0]["executable"], json!(executable));
        assert!(discovered[0].get("launch_uri").is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn xbox_gdk_manifest_accepts_only_verified_contained_pc_exe() {
        let root =
            std::env::temp_dir().join(format!("orbit-xbox-fixture-{}", uuid::Uuid::new_v4()));
        let game = root.join("Sample Game");
        let content = game.join("Content");
        fs::create_dir_all(&content).unwrap();
        let exe = content.join("Sample.exe");
        fs::write(&exe, b"fixture, not executed").unwrap();
        let manifest = content.join("MicrosoftGame.config");
        let sample = r#"<?xml version="1.0" encoding="utf-8"?>
<Game configVersion="1">
 <Identity Name="ExamplePublisher.SampleGame" Publisher="CN=Valid"/>
 <ExecutableList><Executable Name="Sample.exe" Id="Game" TargetDeviceFamily="PC"/></ExecutableList>
 <ShellVisuals DefaultDisplayName="Sample Game"/>
</Game>"#;
        fs::write(&manifest, sample).unwrap();
        let discovered = xbox_from_manifest(&content, &manifest).unwrap();
        assert_eq!(discovered["source"], "xbox");
        assert_eq!(discovered["source_id"], "ExamplePublisher.SampleGame");
        assert_eq!(discovered["name"], "Sample Game");
        assert_eq!(discovered["executable"], json!(exe));
        let (list, warnings) = discover_xbox_roots(std::slice::from_ref(&root));
        assert!(warnings
            .iter()
            .any(|message| message.contains("Gaming Services")));
        assert_eq!(list.len(), 1);
        fs::write(&manifest, sample.replace("Sample.exe", "../../Outside.exe")).unwrap();
        assert!(xbox_from_manifest(&content, &manifest).is_none());
        fs::write(
            &manifest,
            format!("<!DOCTYPE Game [<!ENTITY x SYSTEM \"file:///secret\">]>{sample}"),
        )
        .unwrap();
        assert!(xbox_from_manifest(&content, &manifest).is_none());
        for invalid in [
            sample.replace("</ExecutableList>", "</Wrong>"),
            sample.replace("</Game>", "</NotGame>"),
            sample.replace("</Game>", "</Game><Game></Game>"),
            sample.replace("<ExecutableList>", "<ExecutableList><Executable>"),
            sample.replace(
                "<Identity Name=\"ExamplePublisher.SampleGame\" Publisher=\"CN=Valid\"/>",
                "<Metadata><Identity Name=\"ExamplePublisher.SampleGame\" Publisher=\"CN=Valid\"/></Metadata>",
            ),
            sample.replace(
                "<ShellVisuals DefaultDisplayName=\"Sample Game\"/>",
                "<Nested><ShellVisuals DefaultDisplayName=\"Sample Game\"/></Nested>",
            ),
            sample.replace(
                "<ExecutableList>",
                "<Extra><ExecutableList>",
            ).replace("</ExecutableList>", "</ExecutableList></Extra>"),
            sample.replace(
                "<ExecutableList><Executable",
                "<ExecutableList><Group><Executable",
            ).replace("/></ExecutableList>", "/></Group></ExecutableList>"),
            sample.replace(
                "<Identity Name=\"ExamplePublisher.SampleGame\" Publisher=\"CN=Valid\"/>",
                "<Identity Name=\"ExamplePublisher.SampleGame\" Publisher=\"CN=Valid\"/><Identity Name=\"Other.Game\" Publisher=\"CN=Other\"/>",
            ),
            sample.replace(
                "<ShellVisuals DefaultDisplayName=\"Sample Game\"/>",
                "<ShellVisuals DefaultDisplayName=\"Sample Game\"/><ShellVisuals DefaultDisplayName=\"Other Game\"/>",
            ),
            sample.replace(
                "<ExecutableList><Executable",
                "<ExecutableList><Executable Name=\"Sample.exe\"/><Executable",
            ),
            sample.replace(
                "Name=\"Sample.exe\"",
                "Name=\"Sample.exe\" Name=\"Sample.exe\"",
            ),
            sample.replace("Name=\"Sample.exe\" Id=", "Name=\"Sample.exe\"Id="),
            sample.replace("Sample Game", "Sample &broken Game"),
            sample.replace("</Game>", "<!-- unfinished </Game>"),
        ] {
            fs::write(&manifest, invalid).unwrap();
            assert!(
                xbox_from_manifest(&content, &manifest).is_none(),
                "malformed XML must never produce a trusted Xbox record"
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn xbox_xml_ignores_fake_identity_inside_comments() {
        let doc = r#"<Game><!-- <Identity Name="fake" Publisher="CN=Fake"/> -->
          <Identity Name="real.game" Publisher="CN=Real"/>
          <ShellVisuals DefaultDisplayName="Real Game"/></Game>"#;
        let tags = xbox_xml_tags(doc).unwrap();
        assert_eq!(tags["Identity"]["Name"], "real.game");
        assert!(xbox_xml_tags("<Game><!ENTITY evil SYSTEM 'secret'></Game>").is_none());
        assert_eq!(
            xml_unescape_attribute("A &amp; B &#x26; C").as_deref(),
            Some("A & B & C")
        );
        assert!(xml_unescape_attribute("&secret;").is_none());
    }

    #[test]
    fn watch_rules_match_named_processes_anywhere_and_stay_unique() {
        let games = json!([
            {"id":"a","name":"A","source":"manual","executable":"","watch_processes":["Game.exe"]},
            {"id":"b","name":"B","source":"manual","executable":"","watch_processes":["Shared.exe"]},
            {"id":"c","name":"C","source":"manual","executable":"","watch_processes":["shared.EXE"]}
        ]);
        let inventory = vec![
            PathBuf::from(r"D:\Mods\Loader\GAME.exe"),
            PathBuf::from(r"C:\Elsewhere\Shared.exe"),
        ];
        let found = match_game_processes(&games, &inventory);
        assert!(found.contains("a"), "a listed name matches from any folder");
        assert!(
            !found.contains("b") && !found.contains("c"),
            "a name listed by two games is ambiguous and matches neither"
        );
        assert!(has_trackable_activity_target(games.as_array().unwrap()));
        assert!(!has_trackable_activity_target(&[
            json!({"id":"z","name":"Z","source":"manual"})
        ]));
    }

    // Windows only: these use Windows paths, which are not absolute elsewhere.
    #[cfg(windows)]
    #[test]
    fn watch_rules_replace_executable_and_install_folder_matching() {
        let games = json!([
            {"id":"modded","name":"Modded","source":"manual",
             "executable":r"C:\Tools\MO2\ModOrganizer.exe","watch_processes":["Game.exe"]},
            {"id":"store","name":"Store Game","source":"steam",
             "install_path":r"D:\Library\Store Game","watch_processes":["Store.exe"]}
        ]);
        let tools = [
            PathBuf::from(r"C:\Tools\MO2\ModOrganizer.exe"),
            PathBuf::from(r"D:\Library\Store Game\ConfigTool.exe"),
        ];
        assert!(
            match_game_processes(&games, &tools).is_empty(),
            "an open mod manager or tool is not play time"
        );
        assert_eq!(
            match_game_processes(&games, &[PathBuf::from(r"E:\Game\Game.exe")]),
            HashSet::from(["modded".to_string()])
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_manual_copy_of_any_store_game_never_counts_playtime_twice() {
        for source in FOLDER_TRACKED_SOURCES {
            let games = json!([
                {"id":"store","name":"Example","source":source,"install_path":r"D:\Library\Example"},
                {"id":"manual","name":"Example","source":"manual","executable":r"D:\Library\Example\Example.exe"}
            ]);
            let running = [
                PathBuf::from(r"D:\Library\Example\Example.exe"),
                PathBuf::from(r"D:\Library\Example\bin\Game.exe"),
            ];
            assert_eq!(
                match_game_processes(&games, &running),
                HashSet::from(["store".to_string()]),
                "{source}"
            );
            assert_eq!(
                installation_alias_ids(&games, "manual"),
                HashSet::from(["store".to_string()]),
                "{source}"
            );
        }
    }

    #[test]
    fn epic_v2_reads_the_newest_entries_of_a_long_log() {
        let root = std::env::temp_dir().join(format!("orbit-epic-long-{}", uuid::Uuid::new_v4()));
        let v2 = root.join("eglv2");
        let old = root.join("Games").join("OldGame");
        let new = root.join("Games").join("NewGame");
        for dir in [&v2, &old, &new] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let entry = |id: &str, dir: &Path| {
            json!({"installationId":id,"complete":true,"dir":dir,"artifactId":id}).to_string()
        };
        let mut lines = vec![entry("OldGame", &old); MAX_ENTRIES + 1];
        lines.push(json!({"installationId":"OldGame","removed":true}).to_string());
        lines.push(entry("NewGame", &new));
        std::fs::write(v2.join("installations.jsonl"), lines.join("\n")).unwrap();
        let (games, warnings) = discover_epic_at(&[], &[v2]);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(games.len(), 1);
        assert_eq!(games[0]["source_id"], "NewGame");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn watch_rule_launch_hands_tracking_to_activity_polling() {
        let exe = std::env::current_exe().unwrap();
        let game = json!({
            "id": "watch-rule-launch",
            "name": "Watch Rule Launch",
            "source": "manual",
            "executable": exe.to_string_lossy(),
            "launch_args": ["--list"],
            "watch_processes": ["RealGame.exe"]
        });
        let result = launch_game_with_profile(&game, None).unwrap();
        assert_eq!(result["mode"], "external");
        assert_eq!(result["tracked"], false);
        assert!(
            !direct().lock().unwrap().contains_key("watch-rule-launch"),
            "the started process is not tracked directly"
        );
    }

    #[test]
    fn amazon_and_itch_libraries_are_read_from_copies_of_their_databases() {
        let root = std::env::temp_dir().join(format!("orbit-scan-test-{}", uuid::Uuid::new_v4()));
        let amazon_dir = root.join("Amazon Library").join("Space Game");
        std::fs::create_dir_all(&amazon_dir).unwrap();
        std::fs::write(amazon_dir.join("SpaceGame.exe"), b"stub").unwrap();
        std::fs::write(
            amazon_dir.join("fuel.json"),
            r#"{"Main":{"Command":"SpaceGame.exe"}}"#,
        )
        .unwrap();
        let amazon_db = root.join("GameInstallInfo.sqlite");
        {
            let conn = rusqlite::Connection::open(&amazon_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE DbSet (Id TEXT, ProductTitle TEXT, InstallDirectory TEXT, Installed INTEGER);",
            )
            .unwrap();
            let dir = amazon_dir.to_string_lossy().into_owned();
            conn.execute(
                "INSERT INTO DbSet VALUES ('amzn1.adg.product.abc-123', 'Space Game', ?1, 1)",
                [&dir],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO DbSet VALUES ('gone', 'Removed', ?1, 0)",
                [&dir],
            )
            .unwrap();
            conn.execute("INSERT INTO DbSet VALUES ('bad id!', 'Bad', ?1, 1)", [&dir])
                .unwrap();
        }
        let (games, warnings) = amazon_games_from_db(&amazon_db);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(games.len(), 1, "only installed titles with valid ids");
        assert_eq!(games[0]["source"], "amazon");
        assert_eq!(
            games[0]["launch_uri"],
            "amazon-games://play/amzn1.adg.product.abc-123"
        );
        assert!(validate_uri(field(&games[0], "launch_uri")).is_ok());
        assert!(field(&games[0], "executable").ends_with("SpaceGame.exe"));

        let itch_dir = root.join("itch apps").join("tiny-quest");
        std::fs::create_dir_all(itch_dir.join("bin")).unwrap();
        std::fs::write(itch_dir.join("bin").join("TinyQuest.exe"), b"stub").unwrap();
        let itch_db = root.join("butler.db");
        {
            let conn = rusqlite::Connection::open(&itch_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE games (id INTEGER PRIMARY KEY, title TEXT);
                 CREATE TABLE install_locations (id TEXT PRIMARY KEY, path TEXT);
                 CREATE TABLE caves (id TEXT PRIMARY KEY, game_id INTEGER, verdict TEXT,
                                     install_folder_name TEXT, install_location_id TEXT);
                 INSERT INTO games VALUES (42, 'Tiny Quest');",
            )
            .unwrap();
            let verdict = json!({
                "basePath": itch_dir,
                "candidates": [{"path": "bin/readme.txt"}, {"path": "bin/TinyQuest.exe", "flavor": "windows"}]
            })
            .to_string();
            conn.execute(
                "INSERT INTO caves VALUES ('c1', 42, ?1, 'tiny-quest', 'loc')",
                [&verdict],
            )
            .unwrap();
        }
        let (games, warnings) = itch_games_from_db(&itch_db);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(games.len(), 1);
        assert_eq!(games[0]["source"], "itch");
        assert_eq!(games[0]["source_id"], "42");
        assert!(field(&games[0], "executable").ends_with("TinyQuest.exe"));

        let (none, warnings) = itch_games_from_db(&amazon_db);
        assert!(
            none.is_empty(),
            "a database of another format yields no games"
        );
        assert!(!warnings.is_empty(), "and a warning instead of an error");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ea_installer_manifest_gives_title_executable_and_content_id() {
        let root = std::env::temp_dir().join(format!("orbit-ea-test-{}", uuid::Uuid::new_v4()));
        let dir = root.join("EA SPORTS FC 27");
        std::fs::create_dir_all(dir.join("__Installer")).unwrap();
        std::fs::write(dir.join("FC27.exe"), b"stub").unwrap();
        std::fs::write(
            dir.join("__Installer").join("installerdata.xml"),
            r#"<DiPManifest version="4.0"><gameTitles>
<gameTitle locale="de_DE">EA SPORTS FC 27 (DE)</gameTitle><gameTitle locale="en_US">EA SPORTS FC&amp;27</gameTitle>
</gameTitles><contentIDs><contentID>Origin.SFT.50.0001234</contentID></contentIDs>
<runtime><launcher uid="1"><filePath>[HKEY_LOCAL_MACHINE\SOFTWARE\EA Games\EA SPORTS FC 27\Install Dir]FC27.exe</filePath></launcher></runtime>
</DiPManifest>"#,
        )
        .unwrap();
        let game = ea_game(&dir).expect("a complete manifest is recognized");
        assert_eq!(
            game["name"], "EA SPORTS FC&27",
            "the en_US title wins and entities are decoded"
        );
        assert_eq!(game["source"], "ea");
        assert_eq!(game["source_id"], "Origin.SFT.50.0001234");
        assert!(field(&game, "executable").ends_with("FC27.exe"));
        std::fs::remove_file(dir.join("FC27.exe")).unwrap();
        assert!(
            ea_game(&dir).is_none(),
            "a manifest whose executable is missing is skipped"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ubisoft_installs_become_uplay_links_tracked_by_install_folder() {
        let root = std::env::temp_dir().join(format!("orbit-ubi-test-{}", uuid::Uuid::new_v4()));
        let dir = root.join("Assassin's Creed Valhalla");
        std::fs::create_dir_all(&dir).unwrap();
        let registry_style = format!("{}/", dir.to_string_lossy().replace('\\', "/"));
        let game = ubisoft_game("13504", &registry_style).expect("a valid install");
        assert_eq!(game["name"], "Assassin's Creed Valhalla");
        assert_eq!(game["launch_uri"], "uplay://launch/13504/0");
        assert!(validate_uri(field(&game, "launch_uri")).is_ok());
        assert!(ubisoft_game("abc", &registry_style).is_none());
        assert!(ubisoft_game("13504", r"C:\does\not\exist").is_none());
        let mut tracked = game.clone();
        tracked["id"] = json!("ubi");
        let found =
            match_game_processes(&json!([tracked]), &[dir.join("bin").join("ACValhalla.exe")]);
        assert!(
            found.contains("ubi"),
            "processes under the install folder count as playing"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn exited_direct_process_waits_for_its_launch_reservation_to_clear() {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        assert!(child.wait().unwrap().success());
        let id = "fast-exit".to_string();
        let mut active = HashMap::from([(
            id.clone(),
            DirectSession {
                child,
                clock: SessionClock::new(),
                registered: true,
            },
        )]);
        let mut launching = HashSet::from([id.clone()]);
        let in_flight = poll_direct_sessions(&mut active, &launching);
        assert_eq!(in_flight["completed"], json!([]));
        assert!(active.contains_key(&id));

        launching.remove(&id); // The SQLite session is now registered.
        let registered = poll_direct_sessions(&mut active, &launching);
        assert_eq!(registered["completed"][0]["game_id"], id);
        assert!(active.is_empty());
        assert_eq!(
            poll_direct_sessions(&mut active, &launching)["completed"],
            json!([])
        );
    }

    #[test]
    fn direct_launch_cancels_stale_activity_without_emitting_a_finish() {
        let id = "direct-overrides-activity".to_string();
        let mut state = HashMap::new();
        state.insert(
            id.clone(),
            ActivitySession {
                clock: SessionClock::new(),
                misses: 1,
                first_miss: Some(10),
                registered: false,
            },
        );
        discard_activity_for_direct(&mut state, &HashSet::from([id]));
        assert!(
            state.is_empty(),
            "a provisional activity tracker must never outlive a direct launch"
        );
    }

    #[test]
    fn direct_handoff_preserves_registered_activity_records() {
        let id = "already-registered".to_string();
        let mut state = HashMap::new();
        state.insert(
            id.clone(),
            ActivitySession {
                clock: SessionClock::new(),
                misses: 0,
                first_miss: None,
                registered: true,
            },
        );
        discard_activity_for_direct(&mut state, &HashSet::from([id]));
        assert_eq!(
            state.len(),
            1,
            "persisted activity still needs its own completion"
        );
    }

    #[test]
    fn activity_retries_registration_until_database_acknowledges() {
        let mut sessions = HashMap::new();
        assert!(observe_activity_session(&mut sessions, "game"));
        assert!(
            observe_activity_session(&mut sessions, "game"),
            "failed database start needs another attempt"
        );
        sessions.get_mut("game").unwrap().registered = true;
        assert!(
            !observe_activity_session(&mut sessions, "game"),
            "registered games do not create duplicate sessions"
        );
        assert_eq!(sessions.len(), 1);
    }

    #[test]
    fn vdf_parses_nested_steam_metadata_and_escapes() {
        let text = r#""AppState" {
            "appid" "730"
            "name" "Counter-Strike 2"
            "installdir" "Counter-Strike 2"
            "StateFlags" "4"
            "info" { "quoted" "Say \"hello\"" }
        }"#;
        let tokens = vdf_tokens(text).expect("valid Valve metadata");
        let vdf = vdf_object(&tokens, &mut 0, 0).expect("valid metadata tree");
        let state = &vdf["AppState"];
        assert_eq!(field(state, "appid"), "730");
        assert_eq!(field(state, "name"), "Counter-Strike 2");
        assert_eq!(state["info"]["quoted"], "Say \"hello\"");
    }

    #[test]
    fn launch_uris_reject_web_schemes_and_whitespace() {
        assert!(validate_uri("steam://rungameid/730").is_ok());
        assert!(validate_uri("com.epicgames.launcher://apps/Test?action=launch").is_ok());
        assert!(validate_uri("https://example.com").is_err());
        assert!(validate_uri("javascript:alert(1)").is_err());
        assert!(validate_uri("steam://rungameid/730\nmalicious").is_err());
        assert!(validate_uri(&format!("steam://{}", "a".repeat(2_049))).is_err());
    }

    #[test]
    fn rejects_installers_and_untrusted_relative_files() {
        assert!(ignored_executable(Path::new("C:/Games/setup.exe")));
        assert!(ignored_executable(Path::new("C:/Games/CrashReporter.exe")));
        assert!(ignored_executable(Path::new("C:/Games/GameLauncher.exe")));
        assert!(ignored_executable(Path::new("C:/Games/Launcher64.exe")));
        assert!(ignored_executable(Path::new(
            "C:/Epic Games/rocketleague/Binaries/Win64/RocketLeague_EAC.exe"
        )));
        assert!(ignored_executable(Path::new(
            "C:/Games/AnotherGame-EAC.exe"
        )));
        assert!(!ignored_executable(Path::new("C:/Games/RocketLeague.exe")));
        assert!(!ignored_executable(Path::new("C:/Games/HollowKnight.exe")));
        let root = std::env::temp_dir();
        assert!(contained_file(&root, "../outside.exe").is_none());
        assert!(contained_file(&root, "C:/Windows/System32/cmd.exe").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn rocket_league_eac_helper_alone_does_not_keep_epic_game_running() {
        let install = r"C:\Program Files\Epic Games\rocketleague";
        let main = PathBuf::from(format!(r"{install}\Binaries\Win64\RocketLeague.exe"));
        let eac = PathBuf::from(format!(r"{install}\Binaries\Win64\RocketLeague_EAC.exe"));
        let game = json!([{
            "id": "rocket",
            "source": "epic",
            "name": "Rocket League",
            "install_path": install,
            "executable": main.to_string_lossy()
        }]);
        assert_eq!(
            match_game_processes(&game, &[main.clone(), eac.clone()]),
            HashSet::from(["rocket".to_string()]),
            "the real game still owns a normal session"
        );
        assert!(
            match_game_processes(&game, std::slice::from_ref(&eac)).is_empty(),
            "the anti-cheat wrapper alone must not extend playtime after exit"
        );
        assert!(
            match_game_processes(
                &json!([{"id": "rocket", "source": "epic", "install_path": install, "executable": eac.to_string_lossy()}]),
                std::slice::from_ref(&eac)
            ).is_empty(),
            "a storefront manifest's helper executable is not authoritative for activity"
        );
        assert_eq!(
            match_game_processes(
                &json!([{"id": "explicit", "source": "manual", "executable": eac.to_string_lossy()}]),
                &[eac]
            ),
            HashSet::from(["explicit".to_string()]),
            "an explicitly linked manual executable retains the existing direct-match contract"
        );
    }

    #[cfg(windows)]
    #[test]
    fn duplicate_storefront_and_manual_alias_have_one_background_owner() {
        let store = r"D:\SteamLibrary\steamapps\common\Example";
        let alias = format!(r"{store}\Binaries\Win64\Example-Win64-Shipping.exe");
        let games = json!([
            {"id":"steam-A","name":"Example","source":"steam","install_path":store},
            {"id":"manual-B","name":"Example","source":"manual","executable":alias},
            {"id":"other","name":"Other Game","source":"steam","install_path":r"D:\SteamLibrary\steamapps\common\Other Game"}
        ]);
        let inventory = vec![
            PathBuf::from(format!(r"{store}\ExampleClient.exe")),
            PathBuf::from(&alias),
            PathBuf::from(r"D:\SteamLibrary\steamapps\common\Other Game\OtherGame.exe"),
        ];
        let owners = match_game_processes(&games, &inventory);
        assert_eq!(
            owners,
            HashSet::from(["steam-A".to_string(), "other".to_string()])
        );
        // A helper is not a real game process: when only the helper and
        // explicitly linked shipping executable run, the manual record owns
        // the session instead of inventing a store-folder session.
        let helper_only = vec![
            PathBuf::from(format!(r"{store}\GameBootstrapHelper.exe")),
            PathBuf::from(&alias),
        ];
        assert_eq!(
            match_game_processes(&games, &helper_only),
            HashSet::from(["manual-B".to_string()])
        );
        let manual_only = json!([games[1].clone()]);
        assert_eq!(
            match_game_processes(&manual_only, &[PathBuf::from(alias)]),
            HashSet::from(["manual-B".to_string()])
        );
        let mut automatic = HashSet::from(["steam-A".to_string()]);
        suppress_store_for_direct_alias(
            &games,
            &mut automatic,
            &HashSet::from(["manual-B".to_string()]),
        );
        assert!(
            automatic.is_empty(),
            "direct manual launch must suppress the store background record"
        );
        assert_eq!(
            installation_alias_ids(&games, "manual-B"),
            HashSet::from(["steam-A".to_string()])
        );
        let distinct = json!([
            {"id":"main","name":"Main Game","source":"steam","install_path":store},
            {"id":"bonus","name":"Independent Bonus Game","source":"manual","executable":format!(r"{store}\DLC\BonusGame.exe")}
        ]);
        let matches = match_game_processes(
            &distinct,
            &[
                PathBuf::from(format!(r"{store}\Main.exe")),
                PathBuf::from(format!(r"{store}\DLC\BonusGame.exe")),
            ],
        );
        assert_eq!(
            matches,
            HashSet::from(["main".to_string(), "bonus".to_string()])
        );
        assert!(installation_alias_ids(&distinct, "bonus").is_empty());
        let launcher = PathBuf::from(format!(r"{store}\GameLauncher.exe"));
        let linked_only = json!([{"id":"linked","name":"Example","source":"manual","executable":launcher.to_string_lossy()}]);
        assert_eq!(
            match_game_processes(&linked_only, std::slice::from_ref(&launcher)),
            HashSet::from(["linked".to_string()]),
            "explicitly linked local launchers must remain trackable"
        );
        let store_only = json!([games[0].clone()]);
        assert!(
            match_game_processes(&store_only, &[launcher]).is_empty(),
            "persistent helper cannot keep a store folder session running"
        );
    }

    #[test]
    fn game_title_normalization_is_bounded() {
        assert_eq!(clean_name("Some_Game-Name"), "Some Game Name");
        assert!(clean_name(&"x".repeat(500)).chars().count() <= 140);
        assert!(!valid_title("Title\r\nInjected"));
        assert!(!valid_app_id("../outside"));
    }

    #[test]
    fn local_game_identity_prefers_full_folder_title_over_technical_executables() {
        let parcel =
            Path::new("/Downloads/Parcel-Simulator-AnkerGames/Parcel Simulator/parcel.exe");
        let (name, suggested, source) = game_file_title(parcel, Some("BootstrapPackagedGame"));
        assert_eq!(
            (name.as_str(), suggested.as_str(), source),
            ("Parcel Simulator", "Parcel Simulator", "folder")
        );

        let bodycam = Path::new("/Downloads/Bodycam-SteamRIP.com/Bodycam/Bodycam.exe");
        let (name, suggested, _) = game_file_title(bodycam, Some("BootstrapPackagedGame"));
        assert_eq!((name.as_str(), suggested.as_str()), ("Bodycam", "Bodycam"));

        let shipping = Path::new("/Downloads/Bodycam-SteamRIP.com/Bodycam/Binaries/Win64/BootstrapPackagedGame-Win64-Shipping.exe");
        let (name, suggested, source) = game_file_title(shipping, Some("BootstrapPackagedGame"));
        assert_eq!(
            (name.as_str(), suggested.as_str(), source),
            ("Bodycam", "Bodycam", "folder")
        );
        assert!(!sensible_product_name("BootstrapPackagedGame"));
        assert!(!sensible_product_name("Game-Win64-Shipping"));

        let creed = Path::new("/Downloads/Assassins-Creed-Mirage/Creed/Creed.exe");
        let (name, suggested, source) = game_file_title(creed, Some("Creed"));
        assert_eq!(
            (name.as_str(), suggested.as_str(), source),
            ("Assassins Creed Mirage", "Assassins Creed Mirage", "folder")
        );

        let creed_abbreviated = Path::new("/Games/Assassins-Creed-Shadows/ACShadows.exe");
        let (name, suggested, source) = game_file_title(creed_abbreviated, None);
        assert_eq!(
            (name.as_str(), suggested.as_str(), source),
            (
                "Assassins Creed Shadows",
                "Assassins Creed Shadows",
                "folder"
            )
        );

        let explicit = Path::new("/Games/HollowKnight.exe");
        let (name, suggested, source) = game_file_title(explicit, None);
        assert_eq!(
            (name.as_str(), suggested.as_str(), source),
            ("Hollow Knight", "HollowKnight", "executable")
        );

        let unknown = Path::new("/Downloads/Win64/Shipping.exe");
        let (name, suggested, source) = game_file_title(unknown, None);
        assert_eq!(
            (name.as_str(), suggested.as_str(), source),
            ("Untitled game", "Untitled game", "filename")
        );
        for path in [
            "/Users/Alice/Downloads/BootstrapPackagedGame.exe",
            "/Users/Alice/BootstrapPackagedGame.exe",
            "/Temp/BootstrapPackagedGame.exe",
        ] {
            let (name, _, source) = game_file_title(Path::new(path), None);
            assert_eq!(name, "Untitled game", "account/root leaked: {path}");
            assert_eq!(source, "filename");
        }
        let (title, _, source) = game_file_title(
            Path::new("/Users/Alice/Downloads/Bodycam/Binaries/Win64/BootstrapPackagedGame.exe"),
            None,
        );
        assert_eq!(title, "Bodycam");
        assert_eq!(source, "folder");
        let (title, _, source) = game_file_title(
            Path::new(
                "/Temp/orbit-inspect-long-random-name/UnrealGame/Binaries/Win64/BootstrapPackagedGame-Win64-Shipping.exe",
            ),
            None,
        );
        assert_eq!(title, "UnrealGame");
        assert_eq!(source, "folder-unverified");
        let (title, _, source) = game_file_title(
            Path::new(
                "/Games/Parcel Simulator/ParcelSimulator/Binaries/Win64/BootstrapPackagedGame.exe",
            ),
            None,
        );
        assert_eq!(title, "Parcel Simulator");
        assert_eq!(source, "folder");
        let (title, _, source) = game_file_title(
            Path::new(
                "/Games/Long Display Game Title/InternalProject/Binaries/Win64/BootstrapPackagedGame.exe",
            ),
            None,
        );
        assert_eq!(title, "InternalProject");
        assert_eq!(source, "folder-unverified");
    }

    #[cfg(windows)]
    #[test]
    fn inspected_manual_executables_expose_repaired_title_and_suggestion() {
        let sandbox = std::env::temp_dir().join(format!("orbit-inspect-{}", std::process::id()));
        let root = sandbox.join("Games");
        let cases = [
            (
                "Parcel-Simulator-AnkerGames/Parcel Simulator/parcel.exe",
                "Parcel Simulator",
            ),
            ("Bodycam-SteamRIP.com/Bodycam/Bodycam.exe", "Bodycam"),
            ("Assassins-Creed-Mirage/Creed.exe", "Assassins Creed Mirage"),
            (
                "UnrealGame/Binaries/Win64/BootstrapPackagedGame-Win64-Shipping.exe",
                "UnrealGame",
            ),
        ];
        for (relative, expected) in cases {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"not a PE; metadata lookup must be optional").unwrap();
            let result = inspect_game_file(path.to_str().unwrap()).unwrap();
            assert_eq!(result["name"], expected, "failed inspecting {relative}");
            assert_eq!(
                result["suggested_name"], expected,
                "failed suggesting {relative}"
            );
            assert_eq!(result["name_source"], "folder");
        }
        std::fs::remove_dir_all(&sandbox).unwrap();
    }

    #[test]
    fn only_portrait_artwork_passes_local_cover_selection() {
        let mut png = vec![
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        png[16..20].copy_from_slice(&600_u32.to_be_bytes());
        png[20..24].copy_from_slice(&900_u32.to_be_bytes());
        assert!(is_portrait_image(&png));
        png[16..20].copy_from_slice(&1920_u32.to_be_bytes());
        png[20..24].copy_from_slice(&1080_u32.to_be_bytes());
        assert!(!is_portrait_image(&png));
        png[16..20].copy_from_slice(&4100_u32.to_be_bytes());
        png[20..24].copy_from_slice(&6200_u32.to_be_bytes());
        assert!(!is_portrait_image(&png));
        assert!(!is_portrait_image(b"not really a JPEG"));
    }

    #[test]
    fn poll_activity_skips_process_snapshot_when_watchlist_and_activity_are_empty() {
        // On non-Windows hosts list_running_executables() returns Err; skipping
        // when nothing is trackable ensures Ok on all platforms and zero OS churn.
        let empty = poll_activity(&json!([])).unwrap();
        assert_eq!(empty["started"], json!([]));
        assert_eq!(empty["finished"], json!([]));
        let untrackable = poll_activity(&json!([
            {"id":"g1","source":"manual","executable":"","install_path":""}
        ]))
        .unwrap();
        assert_eq!(untrackable["runningIds"], json!([]));
    }

    #[test]
    fn direct_session_reports_unregistered_until_acknowledged_and_forget_clears_state() {
        let child = Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let id = "unregistered-direct".to_string();
        let mut sessions = HashMap::from([(
            id.clone(),
            DirectSession {
                child,
                clock: SessionClock::new(),
                registered: false,
            },
        )]);
        let launching = HashSet::new();
        // Either still running (in unregistered) or already fast-exited (in completed):
        let poll = poll_direct_sessions(&mut sessions, &launching);
        let in_unregistered = poll["unregistered"]
            .as_array()
            .unwrap()
            .contains(&json!(id));
        let in_completed = poll["completed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["game_id"] == id && row["registered"] == false);
        assert!(in_unregistered || in_completed);
        if let Some(mut remaining) = sessions.remove(&id) {
            let _ = remaining.child.wait();
        }
        // forget_game clears any active/direct entries cleanly.
        forget_game(&id);
    }

    #[test]
    fn xbox_publisher_id_and_apps_folder_uri_validation() {
        // Known Microsoft AppxPackaging publisher hash test vector.
        assert_eq!(
            compute_xbox_publisher_id(
                "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US"
            ),
            "8wekyb3d8bbwe"
        );
        assert!(
            validate_uri(r"shell:AppsFolder\Microsoft.HaloInfinite_8wekyb3d8bbwe!Game").is_ok()
        );
        assert!(validate_uri(r"shell:AppsFolder\Mojang.Minecraft_8wekyb3d8bbwe!App.Main").is_ok());
        // Reject arbitrary shell: aliases, CLSIDs, traversal, whitespace, or malformed PublisherId.
        assert!(validate_uri("shell:startup").is_err());
        assert!(validate_uri("shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}").is_err());
        assert!(validate_uri(r"shell:AppsFolder\..\evil!App").is_err());
        assert!(validate_uri(r"shell:AppsFolder\BadPkg_short!App").is_err());
        assert!(validate_uri(r"shell:AppsFolder\Pkg_8wekyb3d8bbwe!App arg").is_err());
    }

    #[test]
    fn xbox_manifest_with_app_id_emits_verified_apps_folder_launch_uri() {
        let root = std::env::temp_dir().join(format!("orbit-xbox-aumid-{}", std::process::id()));
        let content = root.join("Content");
        std::fs::create_dir_all(&content).unwrap();
        std::fs::write(content.join("Game.exe"), b"stub").unwrap();
        let manifest = r#"<?xml version="1.0" encoding="utf-8"?>
<Game configVersion="1">
  <Identity Name="Microsoft.TestGame" Publisher="CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US" Version="1.0.0.0" />
  <ShellVisuals DefaultDisplayName="Orbit Test Xbox" />
  <ExecutableList>
    <Executable Name="Game.exe" Id="Game" />
  </ExecutableList>
</Game>"#;
        let manifest_path = content.join("MicrosoftGame.config");
        std::fs::write(&manifest_path, manifest).unwrap();
        let discovered = xbox_from_manifest(&content, &manifest_path).unwrap();
        assert_eq!(discovered["source"], "xbox");
        assert_eq!(
            discovered["launch_uri"],
            r"shell:AppsFolder\Microsoft.TestGame_8wekyb3d8bbwe!Game"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn collect_launch_env_merges_base_and_profile_overrides() {
        let base = json!({"DXVK_HUD": "fps", "SHARED": "base"});
        let extra = json!({"SHARED": "profile", "MOD_DEBUG": "1"});
        let pairs = collect_launch_env(Some(&base), Some(&extra)).unwrap();
        assert_eq!(
            pairs,
            vec![
                ("DXVK_HUD".into(), "fps".into()),
                ("MOD_DEBUG".into(), "1".into()),
                ("SHARED".into(), "profile".into()),
            ]
        );
        assert!(collect_launch_env(Some(&json!({"1BAD": "x"})), None).is_err());
    }

    #[test]
    fn clean_product_folder_strips_version_and_packaging_tags_and_detects_local_banner() {
        assert_eq!(
            clean_product_folder("Schedule I v0.3.4f8"),
            Some("Schedule I".into())
        );
        assert_eq!(
            clean_product_folder("Schedule 1 (v0.3.4) [Portable]"),
            Some("Schedule 1".into())
        );
        assert_eq!(
            clean_product_folder("Schedule_I_Build_17892345"),
            Some("Schedule I".into())
        );
        assert_eq!(
            clean_product_folder("Cyberpunk 2077"),
            Some("Cyberpunk 2077".into())
        );
        let mut png = vec![
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        png[16..20].copy_from_slice(&1280_u32.to_be_bytes());
        png[20..24].copy_from_slice(&720_u32.to_be_bytes());
        assert!(is_landscape_banner(&png));
        png[16..20].copy_from_slice(&600_u32.to_be_bytes());
        png[20..24].copy_from_slice(&900_u32.to_be_bytes());
        assert!(!is_landscape_banner(&png));
    }

    #[test]
    fn appx_manifest_discovers_verified_games_and_rejects_store_apps() {
        let root = std::env::temp_dir().join(format!("orbit-appx-test-{}", uuid::Uuid::new_v4()));
        let game_dir = root.join("XboxGames").join("Starfield");
        std::fs::create_dir_all(game_dir.join("Assets")).unwrap();
        std::fs::write(game_dir.join("Starfield.exe"), b"stub").unwrap();
        std::fs::write(
            game_dir.join("Assets").join("Tile.png"),
            b"\x89PNG\r\n\x1a\n",
        )
        .unwrap();
        let game_manifest = r#"<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10">
  <Identity Name="BethesdaSoftworks.ProjectGold" Publisher="CN=Bethesda, O=ZeniMax, C=US" Version="1.14.0.0" />
  <Properties><DisplayName>Starfield</DisplayName></Properties>
  <Dependencies><PackageDependency Name="Microsoft.GamingServices" MinVersion="1.0.0.0" /></Dependencies>
  <Applications>
    <Application Id="Game" Executable="Starfield.exe">
      <uap:VisualElements DisplayName="Starfield" Square150x150Logo="Assets\Tile.png" />
    </Application>
  </Applications>
</Package>"#;
        let manifest_path = game_dir.join("AppxManifest.xml");
        std::fs::write(&manifest_path, game_manifest).unwrap();

        let pfn =
            appx_family_name("BethesdaSoftworks.ProjectGold_1.14.0.0_x64__3275kfvn8vcwc").unwrap();
        assert_eq!(pfn, "BethesdaSoftworks.ProjectGold_3275kfvn8vcwc");
        let found = xbox_from_appx_manifest(&game_dir, &manifest_path, &pfn, None).unwrap();
        assert_eq!(found["name"], "Starfield");
        assert_eq!(found["source"], "xbox");
        assert_eq!(
            found["launch_uri"],
            r"shell:AppsFolder\BethesdaSoftworks.ProjectGold_3275kfvn8vcwc!Game"
        );
        assert!(found["executable"]
            .as_str()
            .unwrap()
            .ends_with("Starfield.exe"));

        // Logo discovery falls back to AppxManifest.xml VisualElements
        let logos = xbox_logo_paths(&found);
        assert_eq!(logos.len(), 1);
        assert!(logos[0].ends_with("Tile.png"));

        // Non-game Store app without gaming signal is rejected
        let app_dir = root.join("WindowsApps").join("Netflix");
        std::fs::create_dir_all(&app_dir).unwrap();
        let netflix_manifest = r#"<?xml version="1.0" encoding="utf-8"?>
<Package>
  <Identity Name="4DF9E0F8.Netflix" Publisher="CN=Netflix" Version="1.0.0.0" />
  <Applications>
    <Application Id="App" Executable="Netflix.exe">
      <uap:VisualElements DisplayName="Netflix" />
    </Application>
  </Applications>
</Package>"#;
        let netflix_path = app_dir.join("AppxManifest.xml");
        std::fs::write(&netflix_path, netflix_manifest).unwrap();
        assert!(xbox_from_appx_manifest(
            &app_dir,
            &netflix_path,
            "4DF9E0F8.Netflix_mcm4njqhnhss8",
            None
        )
        .is_none());

        // Blocklisted system/Xbox companion apps are rejected even with gaming references
        assert!(is_non_game_appx_package("Microsoft.XboxApp"));
        assert!(is_non_game_appx_package("Microsoft.GamingServices"));
        assert!(is_non_game_appx_package("Microsoft.WindowsCalculator"));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn library_health_check_flags_missing_paths_and_broken_covers_read_only() {
        let root = std::env::temp_dir().join(format!("orbit-health-test-{}", uuid::Uuid::new_v4()));
        let art_dir = root.join("artwork");
        let game_dir = root.join("ValidGame");
        std::fs::create_dir_all(&art_dir).unwrap();
        std::fs::create_dir_all(&game_dir).unwrap();
        let exe = game_dir.join("Game.exe");
        std::fs::write(&exe, b"stub").unwrap();
        let good_cover = format!("{}.png", uuid::Uuid::new_v4());
        std::fs::write(art_dir.join(&good_cover), b"\x89PNG\r\n\x1a\n").unwrap();
        let missing_cover = format!("{}.jpg", uuid::Uuid::new_v4());

        let games = vec![
            json!({
                "id": "g-ok", "name": "Healthy Game", "source": "manual",
                "executable": exe, "install_path": game_dir, "cover": good_cover
            }),
            json!({
                "id": "g-missing-exe", "name": "Moved Game", "source": "manual",
                "executable": root.join("Gone/Moved.exe"),
                "install_path": root.join("Gone"),
                "cover": missing_cover
            }),
            json!({
                "id": "g-no-cover", "name": "Coverless Steam", "source": "steam",
                "executable": "", "install_path": "", "launch_uri": "steam://rungameid/123",
                "cover": ""
            }),
        ];
        let report = check_library_health(&games, &art_dir);
        assert_eq!(report["checked"], 3);
        assert_eq!(report["healthy"], 1);
        assert_eq!(report["summary"]["missingExecutable"], 1);
        assert_eq!(report["summary"]["missingInstallPath"], 1);
        assert_eq!(report["summary"]["brokenCover"], 1);
        assert_eq!(report["summary"]["missingCover"], 1);
        let issues = report["issues"].as_array().unwrap();
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0]["id"], "g-missing-exe");
        assert_eq!(
            issues[0]["problems"],
            json!(["missing_executable", "missing_install_path", "broken_cover"])
        );
        assert_eq!(issues[1]["id"], "g-no-cover");
        assert_eq!(issues[1]["problems"], json!(["missing_cover"]));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn epic_v2_replays_installations_log_and_resolves_titles_and_uris() {
        let root = std::env::temp_dir().join(format!("orbit-epic-v2-{}", uuid::Uuid::new_v4()));
        let egl_v2 = root.join("com.epicgames.eglv2");
        let fortnite_dir = root.join("Games").join("Fortnite");
        let fortnite_exe_rel = Path::new("FortniteGame/Binaries/Win64/FortniteBootstrapper.exe");
        let rocket_dir = root.join("Games").join("rocketleague");
        let rocket_exe_rel = Path::new("Binaries/Win64/Launcher.exe");
        let lib_game_dir = root.join("Games").join("alanwake2");
        let v1_game_dir = root.join("Games").join("hades");
        let folder_game_dir = root.join("Games").join("My_Awesome_Game");

        std::fs::create_dir_all(fortnite_dir.join("FortniteGame/Binaries/Win64")).unwrap();
        std::fs::write(fortnite_dir.join(fortnite_exe_rel), b"fixture").unwrap();
        std::fs::create_dir_all(rocket_dir.join("Binaries/Win64")).unwrap();
        std::fs::write(rocket_dir.join(rocket_exe_rel), b"fixture").unwrap();
        std::fs::create_dir_all(&lib_game_dir).unwrap();
        std::fs::write(lib_game_dir.join("AlanWake2.exe"), b"fixture").unwrap();
        std::fs::create_dir_all(&v1_game_dir).unwrap();
        std::fs::write(v1_game_dir.join("Hades.exe"), b"fixture").unwrap();
        std::fs::create_dir_all(&folder_game_dir).unwrap();
        std::fs::write(folder_game_dir.join("Game.exe"), b"fixture").unwrap();

        let prod_cache = egl_v2.join("cache").join("prod");
        let acct_cache = prod_cache.join("account").join("acct1");
        let v1_items = egl_v2.join("import-scan").join("v1-items");
        std::fs::create_dir_all(&acct_cache).unwrap();
        std::fs::create_dir_all(&v1_items).unwrap();

        std::fs::write(
            prod_cache.join("catalog-cache.json"),
            json!({
                "schemaVersion": 1,
                "locale": "en",
                "items": {
                    "4fe75bbc5a674f4f9b356b5c90567da5": {
                        "item": {
                            "id": "4fe75bbc5a674f4f9b356b5c90567da5",
                            "namespace": "fn",
                            "title": "Fortnite",
                            "categories": [{"path": "games"}, {"path": "applications"}],
                            "mainGameItem": null
                        }
                    },
                    "530145df28a24424923f5828cc9031a1": {
                        "item": {
                            "id": "530145df28a24424923f5828cc9031a1",
                            "namespace": "9773aa1aa54f4f7b80e44bef04986cea",
                            "title": "Rocket League®",
                            "categories": [{"path": "public"}, {"path": "games"}],
                            "mainGameItem": null
                        }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        std::fs::write(
            acct_cache.join("library-cache.json"),
            json!({
                "items": [{
                    "appId": {
                        "namespaceId": "ns-aw2",
                        "itemId": "item-aw2",
                        "appName": "CodenameAW2"
                    },
                    "recordType": "APPLICATION",
                    "title": "Alan Wake 2"
                }]
            })
            .to_string(),
        )
        .unwrap();

        std::fs::write(
            v1_items.join("INST_V1.item"),
            json!({
                "DisplayName": "Hades",
                "AppName": "HadesApp"
            })
            .to_string(),
        )
        .unwrap();

        let lines = [
            json!({"version": 1, "writtenAt": "2026-11-26T00:19:08Z", "entries": 6}).to_string(),
            json!({
                "installationId": "483E17943F87B85D4C9F379D1100E0BF",
                "complete": false,
                "dir": fortnite_dir,
                "namespace": "fn",
                "itemId": "4fe75bbc5a674f4f9b356b5c90567da5",
                "artifactId": "Fortnite",
                "launchExecutable": "FortniteGame/Binaries/Win64/FortniteBootstrapper.exe"
            })
            .to_string(),
            json!({
                "installationId": "483E17943F87B85D4C9F379D1100E0BF",
                "complete": true,
                "dir": fortnite_dir,
                "namespace": "fn",
                "itemId": "4fe75bbc5a674f4f9b356b5c90567da5",
                "artifactId": "Fortnite",
                "launchExecutable": "FortniteGame/Binaries/Win64/FortniteBootstrapper.exe"
            })
            .to_string(),
            json!({
                "installationId": "0AFEEF7044301B416E83849534677502",
                "complete": true,
                "dir": rocket_dir,
                "namespace": "9773aa1aa54f4f7b80e44bef04986cea",
                "itemId": "530145df28a24424923f5828cc9031a1",
                "artifactId": "Sugar",
                "launchExecutable": "Binaries/Win64/Launcher.exe"
            })
            .to_string(),
            json!({
                "installationId": "INST_AW2",
                "complete": true,
                "dir": lib_game_dir,
                "namespace": "ns-aw2",
                "itemId": "item-aw2",
                "artifactId": "CodenameAW2",
                "launchExecutable": "AlanWake2.exe"
            })
            .to_string(),
            json!({
                "installationId": "INST_V1",
                "complete": true,
                "dir": v1_game_dir,
                "namespace": "ns-hades",
                "itemId": "item-hades",
                "artifactId": "HadesApp",
                "launchExecutable": "Hades.exe"
            })
            .to_string(),
            json!({
                "installationId": "INST_FOLDER",
                "complete": true,
                "dir": folder_game_dir,
                "namespace": "ns-folder",
                "itemId": "item-folder",
                "artifactId": "CodenameZ",
                "launchExecutable": "Game.exe"
            })
            .to_string(),
        ];
        std::fs::write(egl_v2.join("installations.jsonl"), lines.join("\n")).unwrap();

        let (games, warnings) = discover_epic_at(&[], &[egl_v2]);
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(games.len(), 5);

        let by_id: HashMap<&str, &Value> =
            games.iter().map(|g| (field(g, "source_id"), g)).collect();

        let fn_game = by_id["Fortnite"];
        assert_eq!(fn_game["name"], "Fortnite");
        assert_eq!(fn_game["source"], "epic");
        assert_eq!(
            fn_game["launch_uri"],
            "com.epicgames.launcher://apps/fn%3A4fe75bbc5a674f4f9b356b5c90567da5%3AFortnite?action=launch&silent=true"
        );
        assert!(fn_game["executable"]
            .as_str()
            .unwrap()
            .ends_with("FortniteBootstrapper.exe"));

        let rl_game = by_id["Sugar"];
        assert_eq!(rl_game["name"], "Rocket League®");
        assert_eq!(by_id["CodenameAW2"]["name"], "Alan Wake 2");
        assert_eq!(by_id["HadesApp"]["name"], "Hades");
        assert_eq!(by_id["CodenameZ"]["name"], "My Awesome Game");

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn epic_v2_skips_tombstones_incomplete_engines_dlcs_and_untrusted_exes() {
        let root =
            std::env::temp_dir().join(format!("orbit-epic-v2-filter-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let egl_v2 = root.join("com.epicgames.eglv2");
        let outside_exe = root.join("outside.exe");
        std::fs::write(&outside_exe, b"outside").unwrap();

        let make_dir = |name: &str| {
            let p = root.join("Games").join(name);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("Game.exe"), b"fixture").unwrap();
            p
        };
        let removed_bool_dir = make_dir("RemovedBool");
        let removed_at_dir = make_dir("RemovedAt");
        let removed_op_dir = make_dir("RemovedOp");
        let incomplete_dir = make_dir("Incomplete");
        let ue_dir = make_dir("UE_5.7");
        let engine_cat_dir = make_dir("EngineCat");
        let dlc_cat_dir = make_dir("DlcCat");
        let dlc_host_dir = make_dir("DlcHost");
        let traversal_dir = make_dir("SafeGame");
        let missing_dir = root.join("Games").join("DoesNotExist");

        let prod_cache = egl_v2.join("cache").join("prod");
        let acct_cache = prod_cache.join("account").join("acct1");
        std::fs::create_dir_all(&acct_cache).unwrap();

        std::fs::write(
            prod_cache.join("catalog-cache.json"),
            json!({
                "items": {
                    "item-engine": {
                        "item": {
                            "id": "item-engine",
                            "namespace": "custom",
                            "title": "Unreal Engine",
                            "categories": [{"path": "engines/ue5"}, {"path": "engines"}],
                            "mainGameItem": null
                        }
                    },
                    "item-dlc-cat": {
                        "item": {
                            "id": "item-dlc-cat",
                            "namespace": "custom",
                            "title": "Season Pass",
                            "categories": [{"path": "addons"}],
                            "mainGameItem": {"id": "parent-game"}
                        }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        let lines = [
            json!({"version": 1, "entries": 12}).to_string(),
            "{not valid json".to_string(),
            json!({"installationId": "REM_BOOL", "complete": true, "dir": removed_bool_dir, "namespace": "ns", "itemId": "i1", "artifactId": "RemBool", "launchExecutable": "Game.exe"}).to_string(),
            json!({"installationId": "REM_BOOL", "removed": true}).to_string(),
            json!({"installationId": "REM_AT", "complete": true, "dir": removed_at_dir, "namespace": "ns", "itemId": "i2", "artifactId": "RemAt", "launchExecutable": "Game.exe"}).to_string(),
            json!({"installationId": "REM_AT", "removedAt": "2026-12-01T00:00:00Z"}).to_string(),
            json!({"installationId": "REM_OP", "complete": true, "dir": removed_op_dir, "namespace": "ns", "itemId": "i3", "artifactId": "RemOp", "launchExecutable": "Game.exe"}).to_string(),
            json!({"installationId": "REM_OP", "op": "remove"}).to_string(),
            json!({"installationId": "INCOMP", "complete": false, "dir": incomplete_dir, "namespace": "ns", "itemId": "i4", "artifactId": "IncompApp", "launchExecutable": "Game.exe"}).to_string(),
            json!({"installationId": "UE_NS", "complete": true, "dir": ue_dir, "namespace": "ue", "itemId": "i5", "artifactId": "UE_5.7", "launchExecutable": "Game.exe"}).to_string(),
            json!({"installationId": "ENG_CAT", "complete": true, "dir": engine_cat_dir, "namespace": "custom", "itemId": "item-engine", "artifactId": "EngineApp", "launchExecutable": "Game.exe"}).to_string(),
            json!({"installationId": "DLC_CAT", "complete": true, "dir": dlc_cat_dir, "namespace": "custom", "itemId": "item-dlc-cat", "artifactId": "SeasonPass", "launchExecutable": "Game.exe"}).to_string(),
            json!({"installationId": "DLC_HOST", "complete": true, "dir": dlc_host_dir, "namespace": "custom", "itemId": "i6", "artifactId": "SubPack", "hostInstallationId": "PARENT", "launchExecutable": "Game.exe"}).to_string(),
            json!({"installationId": "MISSING", "complete": true, "dir": missing_dir, "namespace": "ns", "itemId": "i7", "artifactId": "GoneApp", "launchExecutable": "Game.exe"}).to_string(),
            json!({"installationId": "TRAV", "complete": true, "dir": traversal_dir, "namespace": "ns", "itemId": "i8", "artifactId": "SafeGame", "launchExecutable": "../../outside.exe"}).to_string(),
        ];
        std::fs::write(egl_v2.join("installations.jsonl"), lines.join("\n")).unwrap();

        let (games, warnings) = discover_epic_at(&[], &[egl_v2]);
        assert_eq!(warnings.len(), 1, "expected 1 parse warning: {warnings:?}");
        assert_eq!(games.len(), 1);
        assert_eq!(games[0]["source_id"], "SafeGame");
        assert!(games[0]["executable"].is_null());
        assert_eq!(
            games[0]["launch_uri"],
            "com.epicgames.launcher://apps/ns%3Ai8%3ASafeGame?action=launch&silent=true"
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn epic_v1_and_v2_deduplicate_by_app_name_case_insensitively() {
        let root = std::env::temp_dir().join(format!("orbit-epic-dedup-{}", uuid::Uuid::new_v4()));
        let v1_dir = root.join("v1-manifests");
        let v2_dir = root.join("eglv2");
        let game_dir = root.join("Games").join("Fortnite");
        std::fs::create_dir_all(&v1_dir).unwrap();
        std::fs::create_dir_all(&v2_dir).unwrap();
        std::fs::create_dir_all(game_dir.join("FortniteGame/Binaries/Win64")).unwrap();
        std::fs::write(
            game_dir.join("FortniteGame/Binaries/Win64/FortniteBootstrapper.exe"),
            b"fixture",
        )
        .unwrap();

        std::fs::write(
            v2_dir.join("installations.jsonl"),
            [
                json!({"version": 1, "entries": 1}).to_string(),
                json!({
                    "installationId": "ID1",
                    "complete": true,
                    "dir": game_dir,
                    "namespace": "fn",
                    "itemId": "4fe75bbc5a674f4f9b356b5c90567da5",
                    "artifactId": "fortnite",
                    "launchExecutable": "Missing.exe"
                })
                .to_string(),
            ]
            .join("\n"),
        )
        .unwrap();

        std::fs::write(
            v1_dir.join("fn.item"),
            json!({
                "AppName": "Fortnite",
                "DisplayName": "Fortnite",
                "InstallLocation": game_dir,
                "LaunchExecutable": "FortniteGame/Binaries/Win64/FortniteBootstrapper.exe",
                "CatalogNamespace": "fn",
                "CatalogItemId": "4fe75bbc5a674f4f9b356b5c90567da5",
                "bIsIncompleteInstall": false,
                "bNeedsValidation": false,
                "bIsDlc": false
            })
            .to_string(),
        )
        .unwrap();

        let (games, warnings) = discover_epic_at(&[v1_dir], &[v2_dir]);
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(games.len(), 1);
        assert_eq!(games[0]["source_id"], "Fortnite");
        assert!(games[0]["executable"]
            .as_str()
            .unwrap()
            .ends_with("FortniteBootstrapper.exe"));

        let _ = std::fs::remove_dir_all(root);
    }
}
