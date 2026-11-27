use std::path::{Path, PathBuf};
use std::process::Command;

/// Locate an installed Chromium-based browser (Chrome, Edge, Helium, Brave, Chromium)
/// suitable for optional CDP playback or interactive OAuth token capture.
pub fn detect_chromium_browser(configured: Option<&str>) -> Option<PathBuf> {
    if let Some(p) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }

    #[cfg(windows)]
    {
        if let Some(found) = find_windows_browser() {
            return Some(found);
        }
    }

    #[cfg(target_os = "macos")]
    {
        for candidate in [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ] {
            let p = PathBuf::from(candidate);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for bin in [
            "google-chrome",
            "chromium",
            "chromium-browser",
            "microsoft-edge",
            "brave-browser",
        ] {
            if let Some(p) = find_on_path(bin) {
                return Some(p);
            }
        }
    }

    None
}

#[cfg(windows)]
fn find_windows_browser() -> Option<PathBuf> {
    // 1. Check Windows Registry App Paths (catches Helium/Chrome/Edge custom installs).
    for exe in ["chrome.exe", "msedge.exe", "brave.exe", "vivaldi.exe"] {
        for hive in ["HKCU", "HKLM"] {
            let key = format!(
                r"{hive}\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe}"
            );
            if let Ok(output) = Command::new("reg")
                .args(["query", &key, "/ve"])
                .output()
                && output.status.success()
            {
                let stdout = String::from_utf8_lossy(&output.stdout);
                if let Some(path) = parse_reg_default_path(&stdout)
                    && path.is_file()
                {
                    return Some(path);
                }
            }
        }
    }

    // 2. Fallback to standard Windows directories.
    let mut candidates = Vec::new();
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let base = Path::new(&local);
        candidates.push(base.join(r"Google\Chrome\Application\chrome.exe"));
        candidates.push(base.join(r"imput\Helium\Application\chrome.exe"));
        candidates.push(base.join(r"Microsoft\Edge\Application\msedge.exe"));
        candidates.push(base.join(r"BraveSoftware\Brave-Browser\Application\brave.exe"));
    }
    if let Ok(pf) = std::env::var("ProgramFiles") {
        let base = Path::new(&pf);
        candidates.push(base.join(r"Google\Chrome\Application\chrome.exe"));
        candidates.push(base.join(r"Microsoft\Edge\Application\msedge.exe"));
        candidates.push(base.join(r"BraveSoftware\Brave-Browser\Application\brave.exe"));
    }
    if let Ok(pf86) = std::env::var("ProgramFiles(x86)") {
        let base = Path::new(&pf86);
        candidates.push(base.join(r"Microsoft\Edge\Application\msedge.exe"));
        candidates.push(base.join(r"Google\Chrome\Application\chrome.exe"));
    }

    candidates.into_iter().find(|p| p.is_file())
}

#[cfg(windows)]
fn parse_reg_default_path(reg_output: &str) -> Option<PathBuf> {
    for line in reg_output.lines() {
        let trimmed = line.trim();
        if let Some(idx) = trimmed.find("REG_SZ") {
            let val = trimmed[idx + "REG_SZ".len()..]
                .trim()
                .trim_matches('"');
            if !val.is_empty() {
                return Some(PathBuf::from(val));
            }
        }
    }
    None
}

#[cfg(all(unix, not(target_os = "macos")))]
fn find_on_path(bin: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Find an available localhost TCP port for Chrome DevTools Protocol.
pub fn pick_free_port() -> anyhow::Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_free_port() {
        let port = pick_free_port().unwrap();
        assert!(port > 0);
    }

    #[cfg(windows)]
    #[test]
    fn parses_registry_app_path_line() {
        let out = "\r\nHKEY_CURRENT_USER\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\App Paths\\chrome.exe\r\n    (Default)    REG_SZ    C:\\Users\\1\\AppData\\Local\\imput\\Helium\\Application\\chrome.exe\r\n";
        let parsed = parse_reg_default_path(out).unwrap();
        assert_eq!(
            parsed,
            PathBuf::from(r"C:\Users\1\AppData\Local\imput\Helium\Application\chrome.exe")
        );
    }
}
