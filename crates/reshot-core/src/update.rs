//! Update checks (ARCHITECTURE §10): what GitHub says the latest release is, whether it is
//! newer than this build, and how the installer is asked to update in place. No network and
//! no Win32 here; `reshot-platform` fetches and launches, the app shows the offer.

use serde_json::Value;

/// The latest published release: drafts and pre-releases are never returned here.
pub const LATEST_URL: &str = "https://api.github.com/repos/reteren/Reshot/releases/latest";
/// Release notes shown in the offer: the first few bullet points, never the whole text.
pub const MAX_NOTES: usize = 4;

/// A dotted numeric version, `1.4.3`; a leading `v` and a `-suffix` are ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u32, pub u32, pub u32);

impl Version {
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let s = s.strip_prefix(['v', 'V']).unwrap_or(s);
        let core = s.split(['-', '+']).next()?;
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next().map_or(Some(0), |p| p.parse().ok())?;
        let patch = parts.next().map_or(Some(0), |p| p.parse().ok())?;
        if parts.next().is_some() {
            return None;
        }
        Some(Version(major, minor, patch))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// The installer of a release, with the SHA-256 GitHub computed when it was uploaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installer {
    pub name: String,
    pub url: String,
    pub size: u64,
    pub sha256: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// The release page, for portable copies, which are updated by hand.
    pub page: String,
    pub notes: Vec<String>,
    /// None when the release has no installer, or GitHub gave no digest for it: then the
    /// update cannot be verified and only the page is offered.
    pub installer: Option<Installer>,
}

/// Reads the `releases/latest` JSON. Only `https://github.com/` addresses are accepted for
/// the page and the download, whatever the response says.
pub fn parse_release(json: &str) -> Result<Release, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("not a release: {e}"))?;
    if v["draft"].as_bool() == Some(true) || v["prerelease"].as_bool() == Some(true) {
        return Err("not a published release".into());
    }
    let tag = v["tag_name"].as_str().ok_or("the release has no tag")?;
    let version = Version::parse(tag).ok_or_else(|| format!("unreadable version {tag:?}"))?;
    let page = v["html_url"].as_str().filter(|u| u.starts_with("https://github.com/")).ok_or("the release has no page")?;
    let wanted = format!("reshot-{version}-setup.exe");
    let installer = v["assets"].as_array().into_iter().flatten().find_map(|a| {
        let name = a["name"].as_str()?;
        if !name.eq_ignore_ascii_case(&wanted) {
            return None;
        }
        let url = a["browser_download_url"].as_str().filter(|u| u.starts_with("https://github.com/"))?;
        let sha256 = parse_digest(a["digest"].as_str()?)?;
        Some(Installer { name: name.to_string(), url: url.to_string(), size: a["size"].as_u64().unwrap_or(0), sha256 })
    });
    Ok(Release { version, page: page.to_string(), notes: notes(v["body"].as_str().unwrap_or("")), installer })
}

/// `sha256:<64 hex>` as GitHub writes asset digests.
pub fn parse_digest(s: &str) -> Option<[u8; 32]> {
    let hex = s.strip_prefix("sha256:")?;
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// The bullet points of a Markdown release body, without the Markdown, at most [`MAX_NOTES`].
/// A body without bullets gives its first non-empty lines instead.
pub fn notes(body: &str) -> Vec<String> {
    let clean = |s: &str| s.replace("**", "").replace('`', "").trim().to_string();
    let lines: Vec<&str> = body.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let bullets: Vec<String> = lines
        .iter()
        .filter_map(|l| l.strip_prefix("- ").or_else(|| l.strip_prefix("* ")))
        .map(clean)
        .filter(|l| !l.is_empty())
        .take(MAX_NOTES)
        .collect();
    if !bullets.is_empty() {
        return bullets;
    }
    lines.iter().filter(|l| !l.starts_with('#')).map(|l| clean(l)).filter(|l| !l.is_empty()).take(MAX_NOTES).collect()
}

/// Whether `release` should be offered to a build of `current`.
pub fn is_newer(release: &Release, current: Version) -> bool {
    release.version > current
}

/// Command line for the Inno Setup installer to update an existing installation in place:
/// no wizard, the same folder and mode as now, Reshot closed for the copy and started again
/// afterwards (`/RELAUNCH=1`, read by `build/installer.iss`).
pub fn installer_arguments(dir: &str, all_users: bool) -> String {
    let dir = dir.trim_end_matches(['\\', '/']);
    let mode = if all_users { "/ALLUSERS" } else { "/CURRENTUSER" };
    format!("/SILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS /FORCECLOSEAPPLICATIONS {mode} /DIR=\"{dir}\" /RELAUNCH=1")
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELEASE: &str = r#"{
        "tag_name": "1.4.4", "draft": false, "prerelease": false,
        "html_url": "https://github.com/reteren/Reshot/releases/tag/1.4.4",
        "body": "**1.4.4**\r\n- Search with `Google Lens`\r\n- Fixed **something**\r\n\r\n- Three\r\n- Four\r\n- Five",
        "assets": [
            {"name": "reshot-1.4.4-win-x64-portable.zip", "size": 1, "digest": null,
             "browser_download_url": "https://github.com/reteren/Reshot/releases/download/1.4.4/reshot-1.4.4-win-x64-portable.zip"},
            {"name": "reshot-1.4.4-setup.exe", "size": 48044628,
             "digest": "sha256:c4bcb2c9e6569b8a35d2babc09fa790062e9630912ed01179254c3f53bdf1dad",
             "browser_download_url": "https://github.com/reteren/Reshot/releases/download/1.4.4/reshot-1.4.4-setup.exe"}
        ]
    }"#;

    #[test]
    fn versions_parse_and_order_numerically() {
        assert_eq!(Version::parse("1.4.3"), Some(Version(1, 4, 3)));
        assert_eq!(Version::parse("v1.10.0"), Some(Version(1, 10, 0)));
        assert_eq!(Version::parse("2.0"), Some(Version(2, 0, 0)));
        assert_eq!(Version::parse("1.5.0-beta"), Some(Version(1, 5, 0)));
        assert_eq!(Version::parse("latest"), None);
        assert_eq!(Version::parse("1.2.3.4"), None);
        assert!(Version(1, 10, 0) > Version(1, 9, 9));
        assert_eq!(Version(1, 4, 3).to_string(), "1.4.3");
    }

    #[test]
    fn a_release_gives_its_version_page_notes_and_verified_installer() {
        let r = parse_release(RELEASE).unwrap();
        assert_eq!(r.version, Version(1, 4, 4));
        assert_eq!(r.page, "https://github.com/reteren/Reshot/releases/tag/1.4.4");
        assert_eq!(r.notes, ["Search with Google Lens", "Fixed something", "Three", "Four"]);
        let i = r.installer.unwrap();
        assert_eq!(i.name, "reshot-1.4.4-setup.exe");
        assert_eq!(i.size, 48044628);
        assert_eq!(&i.sha256[..3], &[0xc4, 0xbc, 0xb2]);
        assert!(is_newer(&parse_release(RELEASE).unwrap(), Version(1, 4, 3)));
        assert!(!is_newer(&parse_release(RELEASE).unwrap(), Version(1, 4, 4)));
    }

    #[test]
    fn an_installer_without_digest_or_off_github_is_not_offered() {
        let no_digest = RELEASE.replace("\"sha256:c4bcb2c9e6569b8a35d2babc09fa790062e9630912ed01179254c3f53bdf1dad\"", "null");
        assert!(parse_release(&no_digest).unwrap().installer.is_none());
        let elsewhere = RELEASE.replace(
            "https://github.com/reteren/Reshot/releases/download/1.4.4/reshot-1.4.4-setup.exe",
            "https://example.com/reshot-1.4.4-setup.exe",
        );
        assert!(parse_release(&elsewhere).unwrap().installer.is_none());
        assert!(parse_release(&RELEASE.replace("\"draft\": false", "\"draft\": true")).is_err());
        assert!(parse_release("{}").is_err());
    }

    #[test]
    fn digests_must_be_complete_sha256() {
        assert!(parse_digest("sha256:00").is_none());
        assert!(parse_digest("md5:c4bcb2c9e6569b8a35d2babc09fa790062e9630912ed01179254c3f53bdf1dad").is_none());
        assert!(parse_digest("sha256:zzbcb2c9e6569b8a35d2babc09fa790062e9630912ed01179254c3f53bdf1dad").is_none());
    }

    #[test]
    fn notes_fall_back_to_plain_lines() {
        assert_eq!(notes("## 1.4.4\nJust one fix.\n"), ["Just one fix."]);
        assert!(notes("").is_empty());
    }

    #[test]
    fn installer_arguments_keep_the_folder_and_the_mode() {
        let a = installer_arguments("C:\\Users\\me\\AppData\\Local\\Programs\\Reshot\\", false);
        assert!(a.contains("/CURRENTUSER"));
        assert!(a.contains("/DIR=\"C:\\Users\\me\\AppData\\Local\\Programs\\Reshot\""));
        assert!(a.contains("/RELAUNCH=1") && a.contains("/SILENT") && a.contains("/FORCECLOSEAPPLICATIONS"));
        assert!(installer_arguments("C:\\Program Files\\Reshot", true).contains("/ALLUSERS"));
    }
}
