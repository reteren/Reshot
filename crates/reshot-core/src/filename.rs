//! Output file names from the user's template (SPEC §15). Supports `{date}` and `{time}`;
//! anything else is kept verbatim. Pure: no file-system access here.

use std::path::{Path, PathBuf};

pub use chrono::NaiveDateTime;

/// Local wall-clock time, which is what the file name shows.
pub fn now() -> NaiveDateTime {
    chrono::Local::now().naive_local()
}

pub const DEFAULT_TEMPLATE: &str = "Reshot_{date}_{time}";

pub fn build(template: &str, extension: &str, now: NaiveDateTime) -> String {
    let template = if template.trim().is_empty() {
        DEFAULT_TEMPLATE
    } else {
        template
    };
    let name = template
        .replace("{date}", &now.format("%Y-%m-%d").to_string())
        .replace("{time}", &now.format("%H-%M-%S").to_string());
    let ext = extension.trim_start_matches('.').to_lowercase();
    format!("{name}.{ext}")
}

/// Where a file called `name` can go in `directory` without replacing another: "name (2).png"
/// when the first is `taken`, and so on. A template without `{time}` gives the same name all day.
pub fn unused(directory: &Path, name: &str, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let path = directory.join(name);
    let (stem, extension) = name.rsplit_once('.').unwrap_or((name, ""));
    let next = |n: u32| directory.join(format!("{stem} ({n}).{extension}"));
    if taken(&path) { (2..).map(next).find(|p| !taken(p)).unwrap_or(path) } else { path }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn at() -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 7, 28)
            .unwrap()
            .and_hms_opt(9, 5, 3)
            .unwrap()
    }

    #[test]
    fn expands_placeholders() {
        assert_eq!(
            build("Reshot_{date}_{time}", ".PNG", at()),
            "Reshot_2026-07-28_09-05-03.png"
        );
    }

    #[test]
    fn a_taken_name_gets_the_next_free_number() {
        let dir = Path::new("shots");
        let taken = [dir.join("a.b.png"), dir.join("a.b (2).png")];
        let is_taken = |p: &Path| taken.iter().any(|t| t == p);
        assert_eq!(unused(dir, "a.b.png", is_taken), dir.join("a.b (3).png"));
        assert_eq!(unused(dir, "c.png", is_taken), dir.join("c.png"));
    }

    #[test]
    fn empty_template_falls_back_to_default() {
        assert_eq!(build("  ", "jpg", at()), "Reshot_2026-07-28_09-05-03.jpg");
    }
}
